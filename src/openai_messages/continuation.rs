// Responses output is opaque protocol state. Never reconstruct it from Claude's
// visible messages: doing so loses reasoning, phase, ordering and raw arguments.
const REPLAY_CACHE_BYTES: usize = 64 * 1024 * 1024;
const REPLAY_ENTRY_BYTES: usize = 8 * 1024 * 1024;
const REPLAY_CACHE_ENTRIES: usize = 128;
const REPLAY_TTL: Duration = Duration::from_secs(2 * 60 * 60);

#[derive(Default)]
pub(super) struct ResponsesContinuationCache {
    entries: VecDeque<ResponsesContinuation>,
    bytes: usize,
}

#[derive(Clone)]
struct ResponsesContinuation {
    scope: String,
    visible_hash: String,
    visible_len: usize,
    input: Vec<Value>,
    base_tools: Value,
    catalog: Vec<Value>,
    base_reasoning: Option<Value>,
    effort: Option<String>,
    reasoning_context: Option<String>,
    // Track client's original business system prompt separately from bridge-injected
    // runtime identity so removing/emptying client instructions always resets cleanly.
    client_system: Option<String>,
    effective_system: Option<String>,
    identity: Option<String>,
    text_format: Option<Value>,
    system_update_count: usize,
    system_update_bytes: usize,
    created: Instant,
    bytes: usize,
}

fn replay_hash(value: &(impl serde::Serialize + ?Sized)) -> String {
    use sha2::{Digest, Sha256};
    format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(value).expect("JSON serialization"))
    )
}

impl ResponsesContinuationCache {
    fn prune(&mut self) {
        while self
            .entries
            .front()
            .is_some_and(|e| e.created.elapsed() >= REPLAY_TTL)
        {
            self.bytes -= self.entries.pop_front().unwrap().bytes;
        }
    }

    fn insert(&mut self, entry: ResponsesContinuation) -> &'static str {
        self.prune();
        if entry.bytes > REPLAY_ENTRY_BYTES {
            warn!("Responses continuation exceeds per-entry memory limit; not retained");
            return "oversized";
        }
        while self.bytes + entry.bytes > REPLAY_CACHE_BYTES
            || self.entries.len() >= REPLAY_CACHE_ENTRIES
        {
            self.bytes -= self.entries.pop_front().unwrap().bytes;
        }
        self.bytes += entry.bytes;
        self.entries.push_back(entry);
        "stored"
    }
}

struct ResponsesReplay {
    cache: Arc<RwLock<ResponsesContinuationCache>>,
    scope: String,
    explicit_session: bool,
    visible: Vec<Value>,
    wire: Value,
    catalog: Vec<Value>,
    client_system: Option<String>,
    effective_system: Option<String>,
    identity: Option<String>,
    text_format: Option<Value>,
    effort: Option<String>,
    reasoning_context: Option<String>,
    status: &'static str,
    diagnostic_miss_reason: Option<&'static str>,
    replay_reset_reason: Option<&'static str>,
    system_update_count: usize,
    system_update_bytes: usize,
    replay_entry_bytes: Option<usize>,
    build_meta: RequestBuildMeta,
    done_items: std::collections::BTreeMap<usize, Value>,
    seen_indices: std::collections::BTreeSet<usize>,
    stream_bytes: usize,
    stream_overflow: bool,
}

fn developer_item(text: &str) -> Value {
    json!({"type":"message", "role":"developer", "content":[{"type":"input_text", "text":text}]})
}

fn claude_session_id(request: &Value) -> Option<String> {
    let user = request.pointer("/metadata/user_id")?.as_str()?;
    // Claude Code has used both a JSON envelope and the legacy composite ID.
    // A bare user ID identifies a person, not a conversation.
    let session = serde_json::from_str::<Value>(user)
        .ok()
        .and_then(|v| {
            v.get("session_id")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .or_else(|| {
            user.rsplit_once("_session_")
                .map(|(_, session)| session.to_owned())
        });
    session.filter(|s| !s.trim().is_empty())
}

impl ResponsesReplay {
    fn replayed_reasoning_items(&self) -> usize {
        self.wire["input"].as_array().map_or(0, |items| {
            items.iter().filter(|item| item["type"] == "reasoning").count()
        })
    }

    #[cfg_attr(not(test), allow(dead_code))]
    fn prepare(
        profile: &ProviderProfile,
        key: &str,
        request: &Value,
        session_header: Option<&str>,
        cache: Arc<RwLock<ResponsesContinuationCache>>,
        stream: bool,
    ) -> Result<Self, String> {
        let client_system = extract_system_prompt(request)?;
        Self::prepare_with_client_system(
            profile,
            key,
            request,
            client_system,
            session_header,
            cache,
            stream,
        )
    }

    fn prepare_with_client_system(
        profile: &ProviderProfile,
        key: &str,
        request: &Value,
        client_system: Option<String>,
        session_header: Option<&str>,
        cache: Arc<RwLock<ResponsesContinuationCache>>,
        stream: bool,
    ) -> Result<Self, String> {
        let (mut wire, mut build_meta) =
            build_responses_request_with_meta(profile, request, stream, false)?;
        let effective_system = extract_system_prompt(request)?;
        let mut visible = wire["input"].as_array().unwrap().clone();
        if effective_system.is_some() {
            visible.remove(0);
        }
        let user = request
            .pointer("/metadata/user_id")
            .filter(|v| !v.is_null());
        let session_header = session_header.filter(|s| !s.trim().is_empty());
        let claude_session = claude_session_id(request);
        let explicit_session = session_header.is_some() || claude_session.is_some();
        // Hash credentials; never keep the API key or user/session identifier in
        // cache entries or diagnostics. Endpoint/model/key changes cannot reuse state.
        let scope = replay_hash(&json!([
            profile.file_name,
            profile.base_url.as_str(),
            profile.endpoint.as_ref().map(Url::as_str),
            profile.model,
            profile.credential_header,
            key,
            session_header,
            claude_session,
            user
        ]));
        let mut catalog = wire["tools"].as_array().cloned().unwrap_or_default();
        let text_format = wire.pointer("/text/format").cloned();
        let effective_effort = profile.effective_openai_effort().map(str::to_owned);
        let reasoning_context = profile
            .openai_options
            .as_deref()
            .and_then(|opts| opts.reasoning_context.clone())
            .filter(|_| profile.openai_capabilities().supports_reasoning_context);

        let mut status = if explicit_session {
            "fresh"
        } else {
            "no-session"
        };
        let mut diagnostic_miss_reason = if explicit_session {
            None
        } else {
            Some("no-session")
        };

        // Avoid holding any cache lock while computing SHA-256 over large visible histories.
        let (matched, needs_prune) = if explicit_session {
            let candidate_lengths: Vec<usize> = {
                let state = cache.read().unwrap_or_else(|p| p.into_inner());
                let mut lengths: Vec<usize> = state
                    .entries
                    .iter()
                    .filter(|entry| entry.scope == scope && entry.visible_len < visible.len())
                    .map(|entry| entry.visible_len)
                    .collect();
                lengths.sort_unstable();
                lengths.dedup();
                lengths
            };

            let mut prefix_hashes = std::collections::HashMap::with_capacity(candidate_lengths.len());
            for len in candidate_lengths {
                prefix_hashes.insert(len, replay_hash(&visible[..len]));
            }

            let state = cache.read().unwrap_or_else(|p| p.into_inner());
            let mut any_expired_in_cache = false;
            let mut matched_expired_prefix = false;
            let mut candidates: Vec<&ResponsesContinuation> = Vec::new();
            for entry in &state.entries {
                let expired = entry.created.elapsed() >= REPLAY_TTL;
                if expired {
                    any_expired_in_cache = true;
                }
                if entry.scope == scope
                    && entry.visible_len < visible.len()
                    && prefix_hashes.get(&entry.visible_len) == Some(&entry.visible_hash)
                {
                    if expired {
                        matched_expired_prefix = true;
                    } else {
                        candidates.push(entry);
                    }
                }
            }
            candidates.sort_by_key(|e| std::cmp::Reverse(e.visible_len));
            let picked = if let Some(first) = candidates.first() {
                // Identical visible responses from independent branches can have
                // different hidden state. Never guess which branch the client meant.
                if candidates.iter().skip(1).any(|e| {
                    e.visible_len == first.visible_len
                        && (e.input != first.input
                            || e.base_tools != first.base_tools
                            || e.base_reasoning != first.base_reasoning
                            || e.catalog != first.catalog
                            || e.effort != first.effort
                            || e.reasoning_context != first.reasoning_context
                            || e.client_system != first.client_system
                            || e.effective_system != first.effective_system
                            || e.identity != first.identity
                            || e.text_format != first.text_format)
                }) {
                    status = "ambiguous-history";
                    diagnostic_miss_reason = Some("ambiguous-history");
                    None
                } else {
                    Some((*first).clone())
                }
            } else {
                if matched_expired_prefix {
                    // Keep wire header status backward-compatible ("history-miss") while
                    // recording the exact "expired" cause in diagnostics.
                    status = "history-miss";
                    diagnostic_miss_reason = Some("expired");
                } else if visible
                    .iter()
                    .any(|v| v["role"] == "assistant" || v["type"] == "function_call")
                {
                    status = "history-miss";
                    diagnostic_miss_reason = Some("history-miss");
                }
                None
            };
            (picked, any_expired_in_cache)
        } else {
            (None, false)
        };

        if needs_prune {
            cache.write().unwrap_or_else(|p| p.into_inner()).prune();
        }

        let mut replay_reset_reason = None;
        let mut system_update_count = 0usize;
        let mut system_update_bytes = 0usize;
        let mut replay_entry_bytes = None;

        if let Some(entry) = matched {
            let mut candidate_wire = wire.clone();
            match Self::continue_wire(
                profile,
                &entry,
                &mut candidate_wire,
                &visible,
                &client_system,
                &effective_system,
                &text_format,
                &effective_effort,
                &reasoning_context,
                &catalog,
            ) {
                Ok((merged_catalog, next_sys_count, next_sys_bytes)) => {
                    wire = candidate_wire;
                    catalog = merged_catalog;
                    status = "replayed";
                    diagnostic_miss_reason = None;
                    system_update_count = next_sys_count;
                    system_update_bytes = next_sys_bytes;
                    replay_entry_bytes = Some(entry.bytes);
                }
                Err(reason) => {
                    // A deliberate new segment is safer than sending incompatible
                    // opaque items or unbounded duplicated system prompts.
                    status = reason;
                    diagnostic_miss_reason = Some(reason);
                    replay_reset_reason = Some(reason);
                    replay_entry_bytes = Some(entry.bytes);
                    warn!(
                        reason,
                        "Responses continuation reset; replaying visible history"
                    );
                }
            }
        }

        // Re-evaluate estimated input tokens and output budget on the FINAL assembled wire
        // (which now includes any replayed history, encrypted reasoning, dynamic developer
        // updates, configuration_update, additional_tools, and base tool catalog).
        let caps = profile.openai_capabilities();
        let final_est_input = estimate_wire_input_tokens(&wire);
        build_meta.estimated_input_tokens = Some(final_est_input);
        build_meta.long_context_warning = caps
            .long_context_threshold
            .is_some_and(|threshold| final_est_input > threshold);
        if let Some(requested_limit) = build_meta.requested_max_tokens {
            let decision = resolve_output_budget(
                requested_limit,
                profile,
                &caps,
                profile.effective_openai_effort(),
                final_est_input,
            )?;
            build_meta.apply_budget_decision(decision, final_est_input);
            wire.as_object_mut().unwrap().insert(
                "max_output_tokens".into(),
                json!(decision.effective_max_output),
            );
        }

        Ok(Self {
            cache,
            scope,
            explicit_session,
            visible,
            wire,
            catalog,
            client_system,
            effective_system,
            identity: profile.identity.clone(),
            text_format,
            effort: effective_effort,
            reasoning_context,
            status,
            diagnostic_miss_reason,
            replay_reset_reason,
            system_update_count,
            system_update_bytes,
            replay_entry_bytes,
            build_meta,
            done_items: Default::default(),
            seen_indices: Default::default(),
            stream_bytes: 0,
            stream_overflow: false,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn continue_wire(
        profile: &ProviderProfile,
        entry: &ResponsesContinuation,
        wire: &mut Value,
        visible: &[Value],
        client_system: &Option<String>,
        effective_system: &Option<String>,
        text_format: &Option<Value>,
        effective_effort: &Option<String>,
        reasoning_context: &Option<String>,
        wanted_tools: &[Value],
    ) -> Result<(Vec<Value>, usize, usize), &'static str> {
        let caps = profile.openai_capabilities();
        if entry.identity != profile.identity {
            return Err("reset-identity-changed");
        }
        if entry.text_format != *text_format {
            return Err("reset-output-format");
        }
        if entry.reasoning_context != *reasoning_context {
            return Err("reset-reasoning-setting");
        }
        let effort_changed = entry.effort != *effective_effort;
        let additions: Vec<_> = wanted_tools
            .iter()
            .filter(|tool| !entry.catalog.iter().any(|old| old["name"] == tool["name"]))
            .cloned()
            .collect();
        if wanted_tools.iter().any(|tool| {
            entry
                .catalog
                .iter()
                .any(|old| old["name"] == tool["name"] && old != tool)
        }) {
            return Err("reset-tool-definition");
        }
        if effort_changed && (effective_effort.is_none() || !caps.supports_append_updates) {
            return Err("reset-reasoning-setting");
        }
        if !additions.is_empty() && !caps.supports_additional_tools {
            return Err("reset-tools-unsupported");
        }
        // Check client's original business system prompt (before bridge identity injection):
        // removing or emptying it MUST reset rather than pretending a developer append removes it.
        if entry.client_system != *client_system && client_system.is_none() {
            return Err("reset-system-removed");
        }
        if entry.effective_system != *effective_system && effective_system.is_none() {
            return Err("reset-system-removed");
        }

        let mut input = entry.input.clone();
        let mut next_sys_count = entry.system_update_count;
        let mut next_sys_bytes = entry.system_update_bytes;
        let system_changed =
            entry.client_system != *client_system || entry.effective_system != *effective_system;
        if system_changed {
            if let Some(sys) = effective_system.as_deref() {
                let replacement_text = format!(
                    "The following replaces the earlier application developer instructions for subsequent turns:\n\n{sys}"
                );
                let added_bytes = replacement_text.len();
                let max_bytes = profile
                    .openai_options
                    .as_deref()
                    .map(|o| o.system_update_max_bytes)
                    .unwrap_or(DEFAULT_SYSTEM_UPDATE_MAX_BYTES);
                let max_count = profile
                    .openai_options
                    .as_deref()
                    .map(|o| o.system_update_max_count)
                    .unwrap_or(DEFAULT_SYSTEM_UPDATE_MAX_COUNT);
                let candidate_count = entry.system_update_count.saturating_add(1);
                let candidate_bytes = entry.system_update_bytes.saturating_add(added_bytes);
                let cache_pressure =
                    entry.bytes.saturating_add(added_bytes) > (REPLAY_ENTRY_BYTES * 3 / 4);
                // Cumulative dynamic system protection: allow normal updates without thrashing,
                // but cleanly open a fresh continuation segment once cumulative appended system
                // volume, update count, or cache entry pressure exceeds thresholds.
                if candidate_bytes > max_bytes || candidate_count > max_count || cache_pressure {
                    return Err("reset-system-bloat");
                }
                next_sys_count = candidate_count;
                next_sys_bytes = candidate_bytes;
                input.push(developer_item(&replacement_text));
            }
        }
        if effort_changed {
            input.push(json!({"type":"configuration_update", "reasoning":{"effort":effective_effort}}));
        }
        if !additions.is_empty() {
            input.push(json!({"type":"additional_tools", "role":"developer", "tools":additions}));
        }
        input.extend_from_slice(&visible[entry.visible_len..]);
        let mut catalog = entry.catalog.clone();
        catalog.extend(additions);
        let body = wire.as_object_mut().unwrap();
        body.insert("input".into(), json!(input));
        if entry.base_tools.is_null() {
            body.remove("tools");
        } else {
            body.insert("tools".into(), entry.base_tools.clone());
        }
        if let Some(reasoning) = &entry.base_reasoning {
            body.insert("reasoning".into(), reasoning.clone());
        } else {
            body.remove("reasoning");
        }
        if wanted_tools.len() < catalog.len() {
            let choice = body.get("tool_choice").cloned().unwrap_or(json!("auto"));
            if wanted_tools.is_empty() {
                body.insert("tool_choice".into(), json!("none"));
            } else if choice == "auto" || choice == "required" {
                if !caps.supports_allowed_tools {
                    return Err("reset-tools-unsupported");
                }
                body.insert(
                    "tool_choice".into(),
                    json!({
                        "type": "allowed_tools",
                        "mode": choice,
                        "tools": wanted_tools
                            .iter()
                            .map(|t| json!({"type": "function", "name": t["name"]}))
                            .collect::<Vec<_>>()
                    }),
                );
            }
        }
        // If dynamic system appends pushed the replayed wire over the model's effective
        // max input limit, start a clean segment with the latest system and visible history.
        if system_changed {
            let effective_cw = profile.context_window.or(caps.context_window);
            let effective_max_in = match (caps.max_input_tokens, effective_cw) {
                (Some(mi), Some(cw)) => Some(mi.min(cw)),
                (Some(mi), None) => Some(mi),
                (None, Some(cw)) => Some(cw),
                (None, None) => None,
            };
            if let Some(max_in) = effective_max_in {
                if estimate_wire_input_tokens(wire) >= max_in {
                    return Err("reset-system-context-pressure");
                }
            }
        }
        Ok((catalog, next_sys_count, next_sys_bytes))
    }

    fn count_wire(&self) -> Value {
        let mut wire = self.wire.clone();
        for key in [
            "stream",
            "store",
            "include",
            "reasoning",
            "max_output_tokens",
            "temperature",
            "top_p",
        ] {
            wire.as_object_mut().unwrap().remove(key);
        }
        wire
    }

    fn remember(&self, response: &Value, message: &Value) -> &'static str {
        let returned_reasoning = response["output"].as_array().map_or(0, |items| {
            items.iter().filter(|item| item["type"] == "reasoning").count()
        });

        if !self.explicit_session {
            return "no-session";
        }
        if response["status"] != "completed" {
            return "incomplete";
        }
        if response
            .get("input_transformations")
            .is_some_and(|v| match v {
                Value::Array(items) => !items.is_empty(),
                Value::Null => false,
                _ => true,
            })
        {
            warn!("Responses upstream transformed input; continuation not retained");
            return "upstream-transformed";
        }
        let Some(output) = response["output"].as_array() else {
            return "unreplayable";
        };
        if output.is_empty() {
            return "unreplayable";
        }
        if output.iter().any(|item| {
            item["type"] == "reasoning"
                && !item["encrypted_content"]
                    .as_str()
                    .is_some_and(|s| !s.is_empty())
        }) {
            return "unencrypted";
        }
        // Guarantee strict 1-to-1 consistency between cached upstream output function_calls
        // and the tool_use blocks actually emitted to the client. Dropped tools (e.g. mixed
        // refusal) or missing upstream call_ids MUST NOT enter continuation state.
        let output_tools: Vec<(Option<&str>, Option<&str>)> = output
            .iter()
            .filter(|item| item.get("type").and_then(Value::as_str) == Some("function_call"))
            .map(|item| {
                let call_id = item
                    .get("call_id")
                    .or_else(|| item.get("id"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                let name = item
                    .get("name")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                (call_id, name)
            })
            .collect();
        let emitted_tools: Vec<(Option<&str>, Option<&str>)> = message["content"]
            .as_array()
            .map(|arr| {
                arr.iter()
                    .filter(|b| b.get("type").and_then(Value::as_str) == Some("tool_use"))
                    .map(|b| {
                        (
                            b.get("id").and_then(Value::as_str),
                            b.get("name").and_then(Value::as_str),
                        )
                    })
                    .collect()
            })
            .unwrap_or_default();
        if output_tools.len() != emitted_tools.len()
            || output_tools
                .iter()
                .zip(emitted_tools.iter())
                .any(|((o_id, o_name), (e_id, e_name))| {
                    o_id.is_none() || o_id != e_id || o_name != e_name
                })
        {
            return "unreplayable";
        }
        let mut visible = self.visible.clone();
        if translate_assistant_message_for_responses(&message["content"], &mut visible).is_err() {
            return "unreplayable";
        }
        let mut input = self.wire["input"].as_array().unwrap().clone();
        input.extend(output.iter().cloned());
        let base_tools = self.wire["tools"].clone();
        let bytes = serde_json::to_vec(&(
            &input,
            &base_tools,
            &self.catalog,
            &self.effective_system,
            &self.text_format,
        ))
        .unwrap()
        .len();
        let entry = ResponsesContinuation {
            scope: self.scope.clone(),
            visible_hash: replay_hash(&visible),
            visible_len: visible.len(),
            input,
            base_tools,
            catalog: self.catalog.clone(),
            base_reasoning: self.wire.get("reasoning").cloned(),
            effort: self.effort.clone(),
            reasoning_context: self.reasoning_context.clone(),
            client_system: self.client_system.clone(),
            effective_system: self.effective_system.clone(),
            identity: self.identity.clone(),
            text_format: self.text_format.clone(),
            system_update_count: self.system_update_count,
            system_update_bytes: self.system_update_bytes,
            created: Instant::now(),
            bytes,
        };
        let outcome = self
            .cache
            .write()
            .unwrap_or_else(|p| p.into_inner())
            .insert(entry);
        info!(
            response_id = response["id"].as_str().unwrap_or("unknown"),
            reasoning_items = returned_reasoning,
            replayed_reasoning_items = self.replayed_reasoning_items(),
            store_outcome = outcome,
            "Responses continuation completed"
        );
        outcome
    }

    fn observe_stream(
        &mut self,
        event: &Value,
        event_type: &str,
        model: &str,
        emitted_tools: &[(String, String)],
    ) -> Option<&'static str> {
        if self.stream_overflow {
            if event_type == "response.completed" {
                return Some("oversized");
            }
            return None;
        }
        if let Some(index) = event["output_index"]
            .as_u64()
            .and_then(|n| usize::try_from(n).ok())
        {
            if self.seen_indices.len() >= 4096 && !self.seen_indices.contains(&index) {
                self.stream_overflow = true;
                self.done_items.clear();
                self.seen_indices.clear();
                return None;
            }
            self.seen_indices.insert(index);
            if event_type == "response.output_item.done" {
                if let Some(item) = event.get("item") {
                    self.stream_bytes = self.stream_bytes.saturating_add(item.to_string().len());
                    if self.stream_bytes > REPLAY_ENTRY_BYTES {
                        self.stream_overflow = true;
                        self.done_items.clear();
                        return None;
                    }
                    self.done_items.insert(index, item.clone());
                }
            }
        }
        if event_type == "response.completed" {
            let mut response = event.get("response").cloned().unwrap_or(json!({}));
            if (response.get("output").is_none()
                || response
                    .get("output")
                    .and_then(Value::as_array)
                    .is_some_and(Vec::is_empty))
                && !self.done_items.is_empty()
                && self.seen_indices.iter().eq(self.done_items.keys())
                && self.done_items.keys().copied().eq(0..self.done_items.len())
            {
                response["output"] = json!(self.done_items.values().collect::<Vec<_>>());
            }
            response["status"] = json!("completed");
            if let Ok(message) = translate_responses_response(model, &response) {
                let translated_tools: Vec<(String, String)> = message["content"]
                    .as_array()
                    .map(|arr| {
                        arr.iter()
                            .filter(|b| b.get("type").and_then(Value::as_str) == Some("tool_use"))
                            .map(|b| {
                                (
                                    b.get("id").and_then(Value::as_str).unwrap_or_default().to_owned(),
                                    b.get("name").and_then(Value::as_str).unwrap_or_default().to_owned(),
                                )
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                if translated_tools != emitted_tools {
                    return Some("unreplayable");
                }
                return Some(self.remember(&response, &message));
            }
            return Some("unreplayable");
        } else if event_type == "response.incomplete" {
            return Some("incomplete");
        }
        None
    }
}
