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
    system: Option<String>,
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

    fn insert(&mut self, entry: ResponsesContinuation) {
        self.prune();
        if entry.bytes > REPLAY_ENTRY_BYTES {
            warn!("Responses continuation exceeds per-entry memory limit; not retained");
            return;
        }
        while self.bytes + entry.bytes > REPLAY_CACHE_BYTES
            || self.entries.len() >= REPLAY_CACHE_ENTRIES
        {
            self.bytes -= self.entries.pop_front().unwrap().bytes;
        }
        self.bytes += entry.bytes;
        self.entries.push_back(entry);
    }
}

struct ResponsesReplay {
    cache: Arc<RwLock<ResponsesContinuationCache>>,
    scope: String,
    explicit_session: bool,
    visible: Vec<Value>,
    wire: Value,
    catalog: Vec<Value>,
    system: Option<String>,
    effort: Option<String>,
    status: &'static str,
    done_items: std::collections::BTreeMap<usize, Value>,
    seen_indices: std::collections::BTreeSet<usize>,
    stream_bytes: usize,
    stream_overflow: bool,
}

// Only known GPT-6 models get the new item types; compatible third-party models
// and older OpenAI models can still replay unchanged histories.
fn supports_append_updates(model: &str) -> bool {
    model.strip_prefix("gpt-6").is_some_and(|suffix| {
        suffix.is_empty() || suffix.starts_with('.') || suffix.starts_with('-')
    })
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

    fn prepare(
        profile: &ProviderProfile,
        key: &str,
        request: &Value,
        session_header: Option<&str>,
        cache: Arc<RwLock<ResponsesContinuationCache>>,
        stream: bool,
    ) -> Result<Self, String> {
        let mut wire = build_responses_request(profile, request, stream, false)?;
        let system = extract_system_prompt(request)?;
        let mut visible = wire["input"].as_array().unwrap().clone();
        if system.is_some() {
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
        let mut status = if explicit_session {
            "fresh"
        } else {
            "no-session"
        };
        let matched = {
            let mut state = cache.write().unwrap_or_else(|p| p.into_inner());
            state.prune();
            let mut candidates: Vec<_> = state
                .entries
                .iter()
                .filter(|entry| {
                    entry.scope == scope
                        && explicit_session
                        && entry.visible_len < visible.len()
                        && replay_hash(&visible[..entry.visible_len]) == entry.visible_hash
                })
                .collect();
            candidates.sort_by_key(|e| std::cmp::Reverse(e.visible_len));
            if let Some(first) = candidates.first() {
                // Identical visible responses from independent branches can have
                // different hidden state. Never guess which branch the client meant.
                if candidates.iter().skip(1).any(|e| {
                    e.visible_len == first.visible_len
                        && (e.input != first.input
                            || e.base_tools != first.base_tools
                            || e.base_reasoning != first.base_reasoning
                            || e.catalog != first.catalog
                            || e.effort != first.effort
                            || e.system != first.system)
                }) {
                    status = "ambiguous-history";
                    None
                } else {
                    Some((*first).clone())
                }
            } else {
                if explicit_session
                    && visible
                        .iter()
                        .any(|v| v["role"] == "assistant" || v["type"] == "function_call")
                {
                    status = "history-miss";
                }
                None
            }
        };
        if let Some(entry) = matched {
            match Self::continue_wire(profile, &entry, &mut wire, &visible, &system, &catalog) {
                Ok(merged_catalog) => {
                    catalog = merged_catalog;
                    status = "replayed";
                }
                Err(reason) => {
                    // A deliberate new segment is safer than sending incompatible
                    // opaque items and relying on the upstream to silently drop them.
                    status = reason;
                    warn!(
                        reason,
                        "Responses continuation reset; replaying visible history"
                    );
                }
            }
        }
        Ok(Self {
            cache,
            scope,
            explicit_session,
            visible,
            wire,
            catalog,
            system,
            effort: profile.reasoning_effort.clone(),
            status,
            done_items: Default::default(),
            seen_indices: Default::default(),
            stream_bytes: 0,
            stream_overflow: false,
        })
    }

    fn continue_wire(
        profile: &ProviderProfile,
        entry: &ResponsesContinuation,
        wire: &mut Value,
        visible: &[Value],
        system: &Option<String>,
        wanted_tools: &[Value],
    ) -> Result<Vec<Value>, &'static str> {
        let effort_changed = entry.effort != profile.reasoning_effort;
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
        if effort_changed
            && (profile.reasoning_effort.is_none() || !supports_append_updates(&profile.model))
        {
            return Err("reset-reasoning-setting");
        }
        if !additions.is_empty() && !supports_append_updates(&profile.model) {
            return Err("reset-tools-unsupported");
        }
        if entry.system != *system && system.is_none() {
            return Err("reset-system-removed");
        }
        let mut input = entry.input.clone();
        if entry.system != *system {
            input.push(developer_item(&format!(
                "The following replaces the earlier application developer instructions for subsequent turns:\n\n{}",
                system.as_deref().unwrap()
            )));
        }
        if effort_changed {
            input.push(json!({"type":"configuration_update", "reasoning":{"effort":profile.reasoning_effort}}));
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
                body.insert("tool_choice".into(), json!({"type":"allowed_tools", "mode":choice,
                    "tools":wanted_tools.iter().map(|t| json!({"type":"function", "name":t["name"]})).collect::<Vec<_>>()}));
            }
        }
        Ok(catalog)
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

    fn remember(&self, response: &Value, message: &Value) {
        if !self.explicit_session {
            return;
        }
        if response["status"] != "completed" {
            return;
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
            return;
        }
        let Some(output) = response["output"].as_array() else {
            return;
        };
        if output.is_empty()
            || output.iter().any(|item| {
                item["type"] == "reasoning"
                    && !item["encrypted_content"]
                        .as_str()
                        .is_some_and(|s| !s.is_empty())
            })
        {
            return;
        }
        let mut visible = self.visible.clone();
        if translate_assistant_message_for_responses(&message["content"], &mut visible).is_err() {
            return;
        }
        let mut input = self.wire["input"].as_array().unwrap().clone();
        input.extend(output.iter().cloned());
        let base_tools = self.wire["tools"].clone();
        let bytes = serde_json::to_vec(&(&input, &base_tools, &self.catalog, &self.system))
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
            system: self.system.clone(),
            created: Instant::now(),
            bytes,
        };
        info!(
            response_id = response["id"].as_str().unwrap_or("unknown"),
            reasoning_items = output.iter().filter(|item| item["type"] == "reasoning").count(),
            replayed_reasoning_items = self.replayed_reasoning_items(),
            "Responses continuation completed"
        );
        self.cache
            .write()
            .unwrap_or_else(|p| p.into_inner())
            .insert(entry);
    }

    fn observe_stream(&mut self, event: &Value, event_type: &str, model: &str) {
        if self.stream_overflow {
            return;
        }
        if let Some(index) = event["output_index"]
            .as_u64()
            .and_then(|n| usize::try_from(n).ok())
        {
            if self.seen_indices.len() >= 4096 && !self.seen_indices.contains(&index) {
                self.stream_overflow = true;
                self.done_items.clear();
                self.seen_indices.clear();
                return;
            }
            self.seen_indices.insert(index);
            if event_type == "response.output_item.done" {
                if let Some(item) = event.get("item") {
                    self.stream_bytes = self.stream_bytes.saturating_add(item.to_string().len());
                    if self.stream_bytes > REPLAY_ENTRY_BYTES {
                        self.stream_overflow = true;
                        self.done_items.clear();
                        return;
                    }
                    self.done_items.insert(index, item.clone());
                }
            }
        }
        if event_type == "response.completed" {
            let mut response = event.get("response").cloned().unwrap_or(json!({}));
            if (response.get("output").is_none()
                || response.get("output").and_then(Value::as_array).is_some_and(Vec::is_empty))
                && !self.done_items.is_empty()
                && self.seen_indices.iter().eq(self.done_items.keys())
                && self.done_items.keys().copied().eq(0..self.done_items.len())
            {
                response["output"] = json!(self.done_items.values().collect::<Vec<_>>());
            }
            response["status"] = json!("completed");
            if let Ok(message) = translate_responses_response(model, &response) {
                self.remember(&response, &message);
            }
        }
    }
}
