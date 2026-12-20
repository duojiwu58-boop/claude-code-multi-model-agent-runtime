async fn admin_profiles(State(state): State<Arc<AppState>>) -> Response {
    let (profiles, active_issue, failed_profiles, disabled_profiles) = {
        let Ok(routing) = state.routing.read() else {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"error": "Cannot read provider routing state"})),
            )
                .into_response();
        };
        let profiles = routing
            .profiles
            .iter()
            .map(|profile| provider_profile_json(profile, &routing.active_file))
            .collect::<Vec<_>>();
        let active_issue = routing.active_issue.as_ref().map(ActiveProfileIssue::to_json);
        let failed_profiles = routing
            .failed_profiles
            .iter()
            .map(|f| json!({"file": f.file_name, "source": f.source.as_str(), "error": f.error}))
            .collect::<Vec<_>>();
        let disabled_profiles = routing
            .skipped_native_profiles
            .iter()
            .map(|s| json!({"file": s.file_name, "reason": s.reason.as_str(), "detail": s.detail}))
            .collect::<Vec<_>>();
        (profiles, active_issue, failed_profiles, disabled_profiles)
    };
    let config_stamp =
        match provider_config_stamp_async(state.providers_dir.clone(), state.settings_dir.clone())
            .await
        {
            Ok(stamp) => stamp,
            Err(message) => {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(json!({"error": message})),
                )
                    .into_response();
            }
        };
    Json(json!({
        "profiles": profiles,
        "active_profile_issue": active_issue,
        "failed_profiles": failed_profiles,
        "disabled_profiles": disabled_profiles,
        "config_stamp": config_stamp,
        "settings_stamp": config_stamp
    }))
    .into_response()
}

async fn admin_shutdown(State(state): State<Arc<AppState>>) -> Response {
    if state.shutdown_tx.send(true).is_err() {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": "Graceful shutdown channel is unavailable"})),
        )
            .into_response();
    }
    Json(json!({"status": "shutting_down"})).into_response()
}

fn provider_profile_json(p: &ProviderProfile, active_file: &str) -> Value {
    let capabilities = if p.protocol == Protocol::OpenAi {
        p.openai_capabilities()
            .to_json(p.creation_path == "responses", p.context_window)
    } else {
        Value::Null
    };
    let identity_override_mode = match p.runtime_identity_override {
        None => "inherit",
        Some(true) => "force_on",
        Some(false) => "force_off",
    };
    let identity_override_source = if p.runtime_identity_override.is_some() {
        "runtime_override"
    } else {
        "profile"
    };
    json!({
        "file": p.file_name,
        "source": p.source.as_str(),
        "name": p.display_name,
        "model": p.model,
        "base_url": redact_url_credentials(p.base_url.as_str()),
        "proxy": p.proxy_url.as_deref().map(redact_url_credentials),
        "protocol": p.protocol.as_str(),
        "transport": p.transport_name(),
        "reasoning_effort": p.selected_reasoning_effort(),
        "reasoning_effort_choices": p.reasoning_effort_choices(),
        "reasoning_effort_locked": gemini_messages::thinking_locked(p),
        "identity": p.identity,
        "identity_override": p.identity.is_some(),
        "identity_override_default": p.default_identity.is_some(),
        "identity_override_runtime": p.runtime_identity_override,
        "identity_override_mode": identity_override_mode,
        "identity_override_source": identity_override_source,
        "context_window": p.effective_context_window(),
        "capabilities": capabilities,
        "active": !active_file.is_empty() && p.file_name == active_file
    })
}

async fn health(State(state): State<Arc<AppState>>) -> Json<Value> {
    let profile = active_provider_profile(&state);
    let issue = active_provider_issue(&state);
    // Keep unauthenticated /health minimal; expose only safe static issue code (never paths or secrets).
    Json(json!({
        "status": "ok",
        "routing_ready": profile.is_some(),
        "routing_issue_code": issue.as_ref().map(|i| i.code),
        "model": profile.as_ref().map(|p| &p.model),
        "active_profile": profile.as_ref().map(|p| provider_profile_json(p, &p.file_name))
    }))
}

async fn admin_status(State(state): State<Arc<AppState>>) -> Json<Value> {
    let (profile, active_issue, failed_profiles, disabled_profiles) = {
        let routing = state.routing.read().unwrap_or_else(|e| e.into_inner());
        let profile = if routing.active_file.is_empty() {
            None
        } else {
            match find_profile_by_name(&routing.profiles, &routing.active_file) {
                ProfileNameMatch::Exact(p) | ProfileNameMatch::CaseInsensitiveUnique(p) => {
                    Some(p.clone())
                }
                ProfileNameMatch::Ambiguous | ProfileNameMatch::NotFound => None,
            }
        };
        let active_issue = routing.active_issue.as_ref().map(ActiveProfileIssue::to_json);
        let failed_profiles = routing
            .failed_profiles
            .iter()
            .map(|f| json!({"file": f.file_name, "source": f.source.as_str(), "error": f.error}))
            .collect::<Vec<_>>();
        let disabled_profiles = routing
            .skipped_native_profiles
            .iter()
            .map(|s| json!({"file": s.file_name, "reason": s.reason.as_str(), "detail": s.detail}))
            .collect::<Vec<_>>();
        (profile, active_issue, failed_profiles, disabled_profiles)
    };
    let stamp =
        provider_config_stamp_async(state.providers_dir.clone(), state.settings_dir.clone())
            .await
            .ok();
    Json(json!({
        "status": "ok",
        "routing_ready": profile.is_some(),
        "active_profile": profile.as_ref().map(|p| provider_profile_json(p, &p.file_name)),
        "active_profile_issue": active_issue,
        "failed_profiles": failed_profiles,
        "disabled_profiles": disabled_profiles,
        "gemini_thinking_level": profile.as_ref().and_then(gemini_messages::selected_level),
        "gemini_thinking_choices": profile.as_ref().map(gemini_messages::thinking_choices).unwrap_or(&[]),
        "gemini_thinking_locked": profile.as_ref().is_some_and(gemini_messages::thinking_locked),
        "providers_dir": state.providers_dir,
        "settings_dir": state.settings_dir,
        "config_stamp": stamp,
        "settings_stamp": stamp
    }))
}

async fn persist_selection(
    state: &AppState,
    file: &str,
    source: ProfileSource,
    allow_recover_corrupt: bool,
) -> Result<(), String> {
    let path = state.bridge_state_path.clone();
    let file = file.to_owned();
    let listen = state.listen.to_string();
    tokio::task::spawn_blocking(move || {
        let mut data = match read_state_checked(&path) {
            BridgeStateRead::Missing => Map::new(),
            BridgeStateRead::Loaded(map) => map,
            BridgeStateRead::Invalid(reason) => {
                if !allow_recover_corrupt {
                    return Err(format!(
                        "Refusing to overwrite invalid bridge state file: {reason}"
                    ));
                }
                warn!(
                    path = %path.display(),
                    reason = %reason,
                    "Recovering bridge state file after explicit user active-profile selection"
                );
                let mut fresh = Map::new();
                fresh.insert("listen".into(), json!(listen));
                fresh
            }
        };
        data.insert("active_profile".into(), json!(file));
        data.insert("active_profile_source".into(), json!(source.as_str()));
        write_state_atomically(&path, &Value::Object(data).to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

async fn admin_set_active_profile(
    State(state): State<Arc<AppState>>,
    Json(request): Json<Value>,
) -> Response {
    let Some(file) = request["file"].as_str() else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error":"Missing file"})),
        )
            .into_response();
    };
    let _transition = state.admin_state_lock.lock().await;
    let profile = {
        let routing = state.routing.read().unwrap_or_else(|p| p.into_inner());
        match find_profile_by_name(&routing.profiles, file) {
            ProfileNameMatch::Exact(p) | ProfileNameMatch::CaseInsensitiveUnique(p) => Some(p.clone()),
            ProfileNameMatch::Ambiguous => {
                return (
                    StatusCode::CONFLICT,
                    Json(json!({"error": "Ambiguous profile filename match"})),
                )
                    .into_response();
            }
            ProfileNameMatch::NotFound => None,
        }
    };
    let Some(profile) = profile else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({"error":"Unknown native profile"})),
        )
            .into_response();
    };
    let canonical_file = profile.file_name.clone();
    if let Err(e) = persist_selection(&state, &canonical_file, profile.source, true).await {
        return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"error":e}))).into_response();
    }
    {
        let mut routing = state.routing.write().unwrap_or_else(|p| p.into_inner());
        routing.active_file = canonical_file.clone();
        routing.active_issue = None;
    }
    Json(json!({"status":"ok","active_profile":provider_profile_json(&profile,&canonical_file)}))
        .into_response()
}

fn split_profile_reload_error(error: &str) -> (Option<String>, String) {
    let safe = sanitize_profile_error_message(error);
    if let Some(rest) = safe.strip_prefix("Profile '") {
        if let Some((file, detail)) = rest.split_once("': ") {
            return (Some(file.to_owned()), detail.to_owned());
        }
    }
    (None, safe)
}

async fn admin_reload_profiles(State(state): State<Arc<AppState>>) -> Response {
    let _transition = state.admin_state_lock.lock().await;
    let loader = state.clone();
    let (loaded, restore) = match tokio::task::spawn_blocking(move || {
        let proxy = load_persisted_gemini_proxy(&loader.bridge_state_path)
            .unwrap_or_else(|| loader.gemini_proxy.clone());
        let mut loaded = load_profiles_report(
            &loader.providers_dir,
            &loader.settings_dir,
            loader.listen,
            proxy.as_deref(),
            false,
        )?;
        let restore = restore_profile_settings_full(
            &mut loaded.profiles,
            &loaded.failures,
            &loaded.skipped_native,
            &loader.bridge_state_path,
        );
        Ok::<_, String>((loaded, restore))
    })
    .await
    {
        Ok(Ok(result)) => result,
        Ok(Err(e)) => {
            let safe_error = sanitize_profile_error_message(&e);
            let (failed_file, reason) = split_profile_reload_error(&safe_error);
            let current = active_provider_profile(&state);
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({
                    "error": safe_error,
                    "failed_file": failed_file,
                    "reason": reason,
                    "current_active_profile": current.as_ref().map(|p| &p.file_name),
                    "current_active_model": current.as_ref().map(|p| &p.model),
                    "remediation": "Fix the invalid configuration file or set \"enabled\": false, then reload again. Existing active routing remains unchanged."
                })),
            )
                .into_response();
        }
        Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    };
    if restore.should_persist_initial_selection && !restore.active_file.is_empty() {
        let source = restore.active_source.unwrap_or(ProfileSource::Native);
        if let Err(e) = persist_selection(&state, &restore.active_file, source, false).await {
            return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"error":e}))).into_response();
        }
    }
    let count = loaded.profiles.len();
    let active_issue_json = restore.active_issue.as_ref().map(ActiveProfileIssue::to_json);
    *state.routing.write().unwrap_or_else(|p| p.into_inner()) = ProviderRoutingState {
        profiles: loaded.profiles,
        active_file: restore.active_file,
        active_issue: restore.active_issue,
        failed_profiles: loaded.failures,
        skipped_native_profiles: loaded.skipped_native,
    };
    Json(json!({
        "status": "ok",
        "profile_count": count,
        "active_profile_issue": active_issue_json
    }))
    .into_response()
}

async fn admin_set_identity_override(
    State(state): State<Arc<AppState>>,
    Json(request): Json<Value>,
) -> Response {
    let Some(file) = request["file"].as_str() else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "Missing file"})),
        )
            .into_response();
    };
    let enabled = if let Some(mode) = request.get("mode").and_then(Value::as_str) {
        match mode.trim().to_ascii_lowercase().as_str() {
            "inherit" | "default" => None,
            "force_on" | "on" | "true" => Some(true),
            "force_off" | "off" | "false" => Some(false),
            _ => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({"error": "Field 'mode' must be 'inherit', 'force_on', or 'force_off'"})),
                )
                    .into_response();
            }
        }
    } else {
        match request.get("enabled") {
            Some(Value::Bool(v)) => Some(*v),
            Some(Value::Null) => None,
            _ => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({"error": "Field 'enabled' must be a boolean or null (or provide 'mode': 'inherit'|'force_on'|'force_off')"})),
                )
                    .into_response();
            }
        }
    };
    let _transition = state.admin_state_lock.lock().await;
    let key = {
        let routing = state.routing.read().unwrap_or_else(|e| e.into_inner());
        match find_profile_by_name(&routing.profiles, file) {
            ProfileNameMatch::Exact(profile) | ProfileNameMatch::CaseInsensitiveUnique(profile) => {
                profile.file_name.clone()
            }
            ProfileNameMatch::Ambiguous => {
                return (
                    StatusCode::CONFLICT,
                    Json(json!({"error": "Ambiguous profile filename match"})),
                )
                    .into_response();
            }
            ProfileNameMatch::NotFound => {
                return (
                    StatusCode::NOT_FOUND,
                    Json(json!({"error": "Unknown native profile"})),
                )
                    .into_response();
            }
        }
    };
    let path = state.bridge_state_path.clone();
    let persist_key = key.clone();
    let saved = tokio::task::spawn_blocking(move || {
        let mut data = match read_state_checked(&path) {
            BridgeStateRead::Missing => Map::new(),
            BridgeStateRead::Loaded(map) => map,
            BridgeStateRead::Invalid(reason) => {
                return Err(format!(
                    "Cannot update identity override while bridge state file is invalid: {reason}"
                ));
            }
        };
        let overrides = data
            .entry("identity_overrides")
            .or_insert_with(|| json!({}))
            .as_object_mut()
            .ok_or("Invalid persisted identity_overrides")?;
        remove_state_map_case_variants(overrides, &persist_key);
        if let Some(flag) = enabled {
            overrides.insert(persist_key, json!(flag));
        } else {
            overrides.remove(&persist_key);
        }
        write_state_atomically(&path, &Value::Object(data).to_string())
    })
    .await
    .map_err(|e| e.to_string())
    .and_then(|result| result);
    if let Err(message) = saved {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": message})),
        )
            .into_response();
    }
    let mut routing = state.routing.write().unwrap_or_else(|e| e.into_inner());
    let active_file = routing.active_file.clone();
    let Some(profile) = find_profile_mut_by_name(&mut routing.profiles, &key) else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({"error": "Unknown native profile"})),
        )
            .into_response();
    };
    profile.apply_runtime_identity_override(enabled);
    Json(provider_profile_json(profile, &active_file)).into_response()
}

async fn admin_openai_diagnostics(State(state): State<Arc<AppState>>) -> Json<Value> {
    let snapshot = state
        .openai_diagnostics
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .snapshot_json();
    Json(snapshot)
}

async fn admin_set_reasoning_effort(
    State(state): State<Arc<AppState>>,
    Json(request): Json<Value>,
) -> Response {
    let Some(file) = request["file"].as_str() else {
        return (StatusCode::BAD_REQUEST, Json(json!({"error":"Missing file"}))).into_response();
    };
    set_profile_effort(&state, Some(file), &request["effort"]).await
}

async fn admin_set_gemini_thinking_level(
    State(state): State<Arc<AppState>>, Json(request): Json<Value>,
) -> Response {
    set_profile_effort(&state, None, &request["level"]).await
}

async fn set_profile_effort(state: &AppState, file: Option<&str>, value: &Value) -> Response {
    let Some(requested) = value.as_str() else {
        return (StatusCode::BAD_REQUEST, Json(json!({"error":"Invalid reasoning effort"}))).into_response();
    };
    let _transition = state.admin_state_lock.lock().await;
    let (protocol, key, has_default_effort) = {
        let routing = state.routing.read().unwrap_or_else(|e| e.into_inner());
        let selected_file = file.unwrap_or(&routing.active_file);
        let p = match find_profile_by_name(&routing.profiles, selected_file) {
            ProfileNameMatch::Exact(p) | ProfileNameMatch::CaseInsensitiveUnique(p) => p,
            ProfileNameMatch::Ambiguous => {
                return (StatusCode::CONFLICT, Json(json!({"error":"Ambiguous profile filename match"}))).into_response();
            }
            ProfileNameMatch::NotFound => {
                return (StatusCode::NOT_FOUND, Json(json!({"error":"Unknown native profile"}))).into_response();
            }
        };
        if p.protocol == Protocol::Gemini && gemini_messages::thinking_locked(p) {
            return (StatusCode::BAD_REQUEST, Json(json!({"error":"Gemini thinking level is locked by the profile"}))).into_response();
        }
        if file.is_none() && p.protocol != Protocol::Gemini {
            return (StatusCode::BAD_REQUEST, Json(json!({"error":"Thinking level is unsupported by this profile"}))).into_response();
        }
        let choices = p.reasoning_effort_choices();
        if !choices.contains(&requested) {
            let message = if choices.is_empty() {
                "Thinking level is unsupported by this profile"
            } else {
                "Invalid reasoning effort"
            };
            return (StatusCode::BAD_REQUEST, Json(json!({"error":message}))).into_response();
        }
        (p.protocol, p.file_name.clone(), p.default_reasoning_effort.is_some())
    };
    let effort = match (protocol, requested) {
        (Protocol::Anthropic | Protocol::OpenAi, "default") if has_default_effort => {
            Some("default".to_owned())
        }
        (_, "default") => None,
        (_, value) => Some(value.to_owned()),
    };
    let path = state.bridge_state_path.clone();
    let selected = effort.clone();
    let persist_key = key.clone();
    let saved = tokio::task::spawn_blocking(move || {
        let mut data = match read_state_checked(&path) {
            BridgeStateRead::Missing => Map::new(),
            BridgeStateRead::Loaded(map) => map,
            BridgeStateRead::Invalid(reason) => {
                return Err(format!(
                    "Cannot update reasoning effort while bridge state file is invalid: {reason}"
                ));
            }
        };
        match protocol {
            Protocol::Gemini => {
                data.insert("gemini_thinking_level".into(), json!(selected));
            }
            Protocol::OpenAi | Protocol::Anthropic => {
                let field = if protocol == Protocol::OpenAi {
                    "openai_reasoning_efforts"
                } else {
                    "anthropic_reasoning_efforts"
                };
                let efforts = data
                    .entry(field)
                    .or_insert_with(|| json!({}))
                    .as_object_mut()
                    .ok_or("Invalid persisted reasoning efforts")?;
                remove_state_map_case_variants(efforts, &persist_key);
                if let Some(value) = selected {
                    efforts.insert(persist_key, json!(value));
                } else {
                    efforts.remove(&persist_key);
                }
            }
        }
        write_state_atomically(&path, &Value::Object(data).to_string())
    }).await.map_err(|e| e.to_string()).and_then(|result| result);
    if let Err(message) = saved {
        return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"error":message}))).into_response();
    }
    let mut routing = state.routing.write().unwrap_or_else(|e| e.into_inner());
    let active_file = routing.active_file.clone();
    if protocol == Protocol::Gemini {
        for profile in routing.profiles.iter_mut().filter(|p| !gemini_messages::thinking_choices(p).is_empty()) {
            profile.reasoning_effort.clone_from(&effort);
        }
        if file.is_none() {
            return Json(json!({"status":"ok","gemini_thinking_level":effort})).into_response();
        }
        let Some(profile) = routing.profiles.iter().find(|p| p.file_name == key) else {
            return (StatusCode::NOT_FOUND, Json(json!({"error":"Unknown native profile"}))).into_response();
        };
        return Json(provider_profile_json(profile, &active_file)).into_response();
    }
    let Some(profile) = routing.profiles.iter_mut().find(|p| p.file_name == key) else {
        return (StatusCode::NOT_FOUND, Json(json!({"error":"Unknown native profile"}))).into_response();
    };
    profile.reasoning_effort = effort;
    Json(provider_profile_json(profile, &active_file)).into_response()
}

fn extract_probe_error_detail(body: &[u8]) -> Option<String> {
    if let Ok(value) = serde_json::from_slice::<Value>(body) {
        if let Some(msg) = value
            .pointer("/error/message")
            .and_then(Value::as_str)
            .or_else(|| value.get("error").and_then(Value::as_str))
            .or_else(|| value.pointer("/detail/message").and_then(Value::as_str))
            .or_else(|| value.get("detail").and_then(Value::as_str))
            .or_else(|| value.get("message").and_then(Value::as_str))
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return Some(msg.chars().take(240).collect());
        }
    }
    let text = String::from_utf8_lossy(body);
    let trimmed = text.trim();
    (!trimmed.is_empty()).then(|| trimmed.chars().take(240).collect())
}

fn extract_non_empty_text_parts(parts: &[Value]) -> Option<String> {
    let collected: Vec<&str> = parts
        .iter()
        .filter_map(|part| {
            let kind = part.get("type").and_then(Value::as_str);
            if matches!(kind, None | Some("text") | Some("output_text")) {
                part.get("text")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            } else {
                None
            }
        })
        .collect();
    (!collected.is_empty()).then(|| collected.join("\n"))
}

fn truncate_preview(text: &str) -> String {
    text.trim().chars().take(120).collect()
}

/// Validates a non-streaming `"Reply OK"` probe response for the configured native creation path.
///
/// Note on Chat Completions: a streaming SSE response may legitimately emit a final usage-only
/// chunk with `choices: []` when `stream_options.include_usage` is enabled, but this probe sends
/// a non-streaming text request and requires at least one choice containing consumable assistant
/// text output.
fn validate_probe_response(
    path: &str,
    status: StatusCode,
    body: &[u8],
) -> Result<String, (&'static str, String)> {
    if !status.is_success() {
        let stage = if matches!(status, StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN) {
            "auth"
        } else {
            "upstream"
        };
        let detail = extract_probe_error_detail(body);
        let message = match detail {
            Some(detail) => format!("HTTP {} from {path}: {detail}", status.as_u16()),
            None => format!("HTTP {} from {path}", status.as_u16()),
        };
        return Err((stage, message));
    }

    let value: Value = serde_json::from_slice(body)
        .map_err(|_| ("response", format!("Endpoint {path} returned invalid JSON")))?;
    if !value.is_object() {
        return Err((
            "response",
            format!("Endpoint {path} returned a non-object JSON payload"),
        ));
    }

    match path {
        "/v1/chat/completions" => {
            if let Some(err) = value.get("error").filter(|v| !v.is_null()) {
                let msg = err
                    .get("message")
                    .and_then(Value::as_str)
                    .or_else(|| err.as_str())
                    .unwrap_or("unknown error");
                return Err(("response", format!("Chat Completions returned error: {msg}")));
            }
            let Some(choices) = value.get("choices").and_then(Value::as_array) else {
                return Err((
                    "response",
                    "Chat Completions response is missing choices array".into(),
                ));
            };
            if choices.is_empty() {
                return Err((
                    "response",
                    "Chat Completions returned empty choices for non-streaming text probe".into(),
                ));
            }
            let mut refusal_detail = None;
            let mut content_filtered = false;
            for choice in choices {
                let message = choice.get("message");
                if message.and_then(|m| m.get("role")).and_then(Value::as_str) != Some("assistant") {
                    continue;
                }
                if let Some(content) = message.and_then(|m| m.get("content")) {
                    match content {
                        Value::String(text) if !text.trim().is_empty() => {
                            return Ok(truncate_preview(text));
                        }
                        Value::Array(parts) => {
                            if let Some(text) = extract_non_empty_text_parts(parts) {
                                return Ok(truncate_preview(&text));
                            }
                        }
                        _ => {}
                    }
                }
                if refusal_detail.is_none() {
                    refusal_detail = message
                        .and_then(|m| m.get("refusal"))
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned);
                }
                if choice.get("finish_reason").and_then(Value::as_str) == Some("content_filter") {
                    content_filtered = true;
                }
            }
            if let Some(refusal) = refusal_detail {
                return Err((
                    "response",
                    format!("Chat Completions returned refusal without assistant text: {refusal}"),
                ));
            }
            if content_filtered {
                return Err((
                    "response",
                    "Chat Completions output was blocked by content_filter".into(),
                ));
            }
            Err((
                "response",
                "Chat Completions returned no consumable assistant text output".into(),
            ))
        }
        "/v1/responses" => {
            if value.get("object").and_then(Value::as_str) != Some("response") {
                return Err((
                    "response",
                    "Responses endpoint did not return object=\"response\"".into(),
                ));
            }
            let resp_status = value.get("status").and_then(Value::as_str);
            if resp_status == Some("failed") || value.get("error").is_some_and(|v| !v.is_null()) {
                let msg = value
                    .pointer("/error/message")
                    .and_then(Value::as_str)
                    .or_else(|| value.get("error").and_then(Value::as_str))
                    .unwrap_or("upstream marked response as failed");
                return Err(("response", format!("Responses probe failed: {msg}")));
            }
            if resp_status == Some("incomplete") {
                let reason = value
                    .pointer("/incomplete_details/reason")
                    .and_then(Value::as_str)
                    .unwrap_or("unspecified reason");
                return Err((
                    "response",
                    format!("Responses probe returned incomplete ({reason})"),
                ));
            }
            if let Some(st) = resp_status.filter(|s| *s != "completed") {
                return Err((
                    "response",
                    format!("Responses probe did not complete (status={st})"),
                ));
            }
            if let Some(text) = value
                .get("output_text")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                return Ok(truncate_preview(text));
            }
            let Some(output) = value.get("output").and_then(Value::as_array) else {
                return Err((
                    "response",
                    "Responses payload is missing output array".into(),
                ));
            };
            let mut refusal_detail = None;
            for item in output {
                if item.get("type").and_then(Value::as_str) != Some("message") {
                    continue;
                }
                if let Some(role) = item.get("role").and_then(Value::as_str) {
                    if role != "assistant" {
                        continue;
                    }
                }
                if let Some(parts) = item.get("content").and_then(Value::as_array) {
                    if let Some(text) = extract_non_empty_text_parts(parts) {
                        return Ok(truncate_preview(&text));
                    }
                    if refusal_detail.is_none() {
                        refusal_detail = parts
                            .iter()
                            .filter(|p| p.get("type").and_then(Value::as_str) == Some("refusal"))
                            .filter_map(|p| {
                                p.get("refusal")
                                    .or_else(|| p.get("text"))
                                    .and_then(Value::as_str)
                            })
                            .map(str::trim)
                            .find(|s| !s.is_empty())
                            .map(str::to_owned);
                    }
                }
            }
            if let Some(refusal) = refusal_detail {
                return Err((
                    "response",
                    format!("Responses probe returned refusal without assistant text: {refusal}"),
                ));
            }
            Err((
                "response",
                "Responses probe returned empty assistant output".into(),
            ))
        }
        "/v1/messages" => {
            if value.get("type").and_then(Value::as_str) != Some("message") {
                return Err((
                    "response",
                    "Profile probe received an invalid Anthropic message response".into(),
                ));
            }
            let Some(content) = value.get("content").and_then(Value::as_array) else {
                return Err((
                    "response",
                    "Anthropic Messages response is missing content array".into(),
                ));
            };
            if let Some(text) = extract_non_empty_text_parts(content) {
                return Ok(truncate_preview(&text));
            }
            Err((
                "response",
                "Anthropic Messages probe returned empty assistant text output".into(),
            ))
        }
        p if p.ends_with(":generateContent") => {
            let Some(candidates) = value.get("candidates").and_then(Value::as_array) else {
                return Err((
                    "response",
                    "Gemini generateContent response is missing candidates array".into(),
                ));
            };
            for candidate in candidates {
                if let Some(parts) = candidate.pointer("/content/parts").and_then(Value::as_array) {
                    if let Some(text) = extract_non_empty_text_parts(parts) {
                        return Ok(truncate_preview(&text));
                    }
                }
            }
            if let Some(reason) = value
                .pointer("/promptFeedback/blockReason")
                .and_then(Value::as_str)
            {
                return Err((
                    "response",
                    format!("Gemini generateContent probe blocked ({reason})"),
                ));
            }
            Err((
                "response",
                "Gemini generateContent probe returned empty assistant output".into(),
            ))
        }
        _ => {
            if value.get("error").is_some_and(|v| !v.is_null()) {
                let msg = value
                    .pointer("/error/message")
                    .and_then(Value::as_str)
                    .or_else(|| value.get("error").and_then(Value::as_str))
                    .unwrap_or("upstream error");
                return Err(("response", format!("Gemini Interactions probe failed: {msg}")));
            }
            if !value.get("id").is_some_and(Value::is_string) {
                return Err((
                    "response",
                    "Gemini Interactions probe response is missing interaction id".into(),
                ));
            }
            if let Some(st) = value.get("status").and_then(Value::as_str) {
                if matches!(st, "failed" | "incomplete" | "cancelled") {
                    return Err((
                        "response",
                        format!("Gemini Interactions probe ended with status={st}"),
                    ));
                }
            }
            if let Some(outputs) = value.get("outputs").and_then(Value::as_array) {
                if let Some(text) = extract_non_empty_text_parts(outputs) {
                    return Ok(truncate_preview(&text));
                }
            }
            if let Some(steps) = value.get("steps").and_then(Value::as_array) {
                for step in steps {
                    if step.get("type").and_then(Value::as_str) == Some("model_output") {
                        if let Some(parts) = step.get("content").and_then(Value::as_array) {
                            if let Some(text) = extract_non_empty_text_parts(parts) {
                                return Ok(truncate_preview(&text));
                            }
                        }
                    }
                }
            }
            Err((
                "response",
                "Gemini Interactions probe returned empty assistant output".into(),
            ))
        }
    }
}

fn is_model_snapshot_or_version_suffix(suffix: &str) -> bool {
    if suffix.is_empty() {
        return false;
    }
    if matches!(suffix, "latest" | "preview" | "exp" | "stable") {
        return true;
    }
    // Strip optional trailing `-preview` / `-exp` qualifier for dated snapshots.
    let core = suffix
        .strip_suffix("-preview")
        .or_else(|| suffix.strip_suffix("-exp"))
        .unwrap_or(suffix);
    // Dated snapshots: YYYY-MM-DD
    if core.len() == 10 {
        let b = core.as_bytes();
        if b[4] == b'-'
            && b[7] == b'-'
            && b[0..4].iter().all(u8::is_ascii_digit)
            && b[5..7].iter().all(u8::is_ascii_digit)
            && b[8..10].iter().all(u8::is_ascii_digit)
        {
            return true;
        }
    }
    // Compact dates / numbered revisions: YYYYMMDD, MMDD (e.g. 0613, 0125), 001..999
    if matches!(core.len(), 3 | 4 | 8) && core.bytes().all(|b| b.is_ascii_digit()) {
        return true;
    }
    // Preview with date: preview-YYYY-MM-DD / preview-MMDD / exp-MMDD
    if let Some(rest) = core
        .strip_prefix("preview-")
        .or_else(|| core.strip_prefix("exp-"))
    {
        return is_model_snapshot_or_version_suffix(rest);
    }
    // Explicit version tags: v1, v2, v1.0, v2.1 (never tier names like mini/nano/lite/turbo)
    if let Some(ver) = core.strip_prefix('v') {
        if !ver.is_empty()
            && ver.bytes().all(|b| b.is_ascii_digit() || b == b'.')
            && ver.bytes().any(|b| b.is_ascii_digit())
            && !ver.starts_with('.')
            && !ver.ends_with('.')
        {
            return true;
        }
    }
    false
}

fn classify_model_match(configured: &str, returned: Option<&str>) -> &'static str {
    let Some(returned) = returned.map(str::trim).filter(|s| !s.is_empty()) else {
        return "unreported";
    };
    let cfg = configured.trim().to_ascii_lowercase();
    let ret = returned.to_ascii_lowercase();
    if cfg == ret {
        return "exact";
    }
    // Strip optional gateway/provider namespace prefixes (e.g. "openai/gpt-6.3-astra",
    // "models/gemini-4-neon") before comparing canonical model identifiers.
    let cfg_tail = cfg.rsplit_once('/').map_or(cfg.as_str(), |(_, tail)| tail);
    let ret_tail = ret.rsplit_once('/').map_or(ret.as_str(), |(_, tail)| tail);
    if cfg_tail == ret_tail {
        return "snapshot_or_alias";
    }
    // Only recognize dated snapshots, revision numbers, or explicit version tags as
    // snapshot_or_alias — NEVER classify distinct model tiers (e.g. gpt-4o -> gpt-4o-mini
    // or gpt-6.3-astra -> gpt-6.3-astra-mini) as snapshots.
    if let Some(rest) = ret_tail.strip_prefix(cfg_tail) {
        if let Some(suffix) = rest
            .strip_prefix('-')
            .or_else(|| rest.strip_prefix(':'))
            .or_else(|| rest.strip_prefix('@'))
        {
            if is_model_snapshot_or_version_suffix(suffix) {
                return "snapshot_or_alias";
            }
        }
    }
    if let Some(rest) = cfg_tail.strip_prefix(ret_tail) {
        if let Some(suffix) = rest
            .strip_prefix('-')
            .or_else(|| rest.strip_prefix(':'))
            .or_else(|| rest.strip_prefix('@'))
        {
            if is_model_snapshot_or_version_suffix(suffix) {
                return "snapshot_or_alias";
            }
        }
    }
    "unexpected_substitution"
}

fn extract_probe_metadata(path: &str, body: &[u8]) -> (Option<String>, Value) {
    let Ok(value) = serde_json::from_slice::<Value>(body) else {
        return (None, Value::Null);
    };
    let response_model = value
        .get("model")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let usage = match path {
        "/v1/responses" => {
            let m = openai_messages::OpenAiUsageMetrics::from_responses_usage(value.get("usage"));
            json!({
                "input_tokens": m.input_tokens,
                "output_tokens": m.output_tokens,
                "cached_tokens": m.cached_tokens,
                "reasoning_tokens": m.reasoning_tokens
            })
        }
        "/v1/chat/completions" => {
            let m = openai_messages::OpenAiUsageMetrics::from_chat_usage(value.get("usage"));
            json!({
                "input_tokens": m.input_tokens,
                "output_tokens": m.output_tokens,
                "cached_tokens": m.cached_tokens,
                "reasoning_tokens": m.reasoning_tokens
            })
        }
        _ => value.get("usage").cloned().unwrap_or(Value::Null),
    };
    (response_model, usage)
}

async fn admin_profile_test(
    State(state): State<Arc<AppState>>,
    Json(request): Json<Value>,
) -> Response {
    if request.get("mode").and_then(Value::as_str) == Some("deep") {
        return admin_profile_deep_test(State(state), Json(request)).await;
    }
    let Some(file) = request["file"].as_str() else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error":"Missing file"})),
        )
            .into_response();
    };
    let profile = {
        let routing = state.routing.read().unwrap_or_else(|p| p.into_inner());
        match find_profile_by_name(&routing.profiles, file) {
            ProfileNameMatch::Exact(p) | ProfileNameMatch::CaseInsensitiveUnique(p) => Some(p.clone()),
            ProfileNameMatch::Ambiguous => {
                return (
                    StatusCode::CONFLICT,
                    Json(json!({"error": "Ambiguous profile filename match"})),
                )
                    .into_response();
            }
            ProfileNameMatch::NotFound => None,
        }
    };
    let Some(profile) = profile else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({"error":"Unknown native profile"})),
        )
            .into_response();
    };
    let canonical_file = profile.file_name.clone();
    let generate_path = format!(
        "/v1beta/models/{}:generateContent",
        profile.model.trim_start_matches("models/")
    );
    let (path, mut input) = match profile.protocol {
        Protocol::Anthropic => {
            let max_tokens = if profile.is_deepseek_anthropic()
                && profile.effective_deepseek_effort() != Some("none")
            {
                4096
            } else {
                16
            };
            (
                "/v1/messages",
                json!({"model":profile.model,"max_tokens":max_tokens,"messages":[{"role":"user","content":"Reply OK"}]}),
            )
        }
        Protocol::OpenAi if profile.creation_path == "responses" => (
            "/v1/responses",
            json!({"model":profile.model,"input":"Reply OK","store":false}),
        ),
        Protocol::OpenAi => (
            "/v1/chat/completions",
            json!({"model":profile.model,"messages":[{"role":"user","content":"Reply OK"}]}),
        ),
        Protocol::Gemini if profile.creation_path == "generateContent" => (
            generate_path.as_str(),
            json!({"contents":[{"parts":[{"text":"Reply OK"}]}]}),
        ),
        Protocol::Gemini => (
            "/v1beta/interactions",
            json!({"model":profile.model,"input":"Reply OK","store":false}),
        ),
    };
    if let Some(body) = input.as_object_mut() {
        profile.apply_reasoning_effort(body);
    }
    let start = Instant::now();
    let Ok(req) = Request::post(path)
        .header("content-type", "application/json")
        .body(Body::from(input.to_string()))
    else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error":"Invalid model path"})),
        )
            .into_response();
    };
    let probe_timeout = if profile.protocol == Protocol::OpenAi
        && matches!(profile.effective_openai_effort(), Some("xhigh" | "max"))
    {
        Duration::from_secs(90)
    } else {
        Duration::from_secs(60)
    };
    let probe = async {
        let response = forward_native(&profile, &state, req).await;
        let headers_ms = start.elapsed().as_millis();
        let status = response.status();
        let body = match axum::body::to_bytes(response.into_body(), 1024 * 1024).await {
            Ok(bytes) => bytes,
            Err(err) => {
                return (
                    status,
                    headers_ms,
                    None,
                    Value::Null,
                    Err(("response", format!("Cannot read probe response: {err}"))),
                );
            }
        };
        let (response_model, usage) = extract_probe_metadata(path, &body);
        let outcome = validate_probe_response(path, status, &body);
        (status, headers_ms, response_model, usage, outcome)
    };
    let (status, headers_ms, response_model, usage, outcome) =
        tokio::time::timeout(probe_timeout, probe)
            .await
            .unwrap_or_else(|_| {
                (
                    StatusCode::GATEWAY_TIMEOUT,
                    probe_timeout.as_millis(),
                    None,
                    Value::Null,
                    Err((
                        "timeout",
                        format!("Profile probe timed out after {} ms", probe_timeout.as_millis()),
                    )),
                )
            });
    let total_ms = start.elapsed().as_millis();
    let transport = profile.transport_name();
    let model_match = classify_model_match(&profile.model, response_model.as_deref());
    let network = json!({
        "proxy_mode": if profile.proxy_url.is_some() { "proxy" } else { "direct" },
        "proxy_url": profile.proxy_url.as_deref().map(redact_url_credentials),
        "response_headers_ms": headers_ms,
        "total_ms": total_ms
    });
    match outcome {
        Ok(preview) => Json(json!({
            "status": "ok",
            "mode": "basic",
            "file": canonical_file,
            "model": profile.model,
            "response_model": response_model,
            "model_match": model_match,
            "effective_reasoning_effort": profile.selected_reasoning_effort(),
            "protocol": profile.protocol.as_str(),
            "transport": transport,
            "probe_endpoint": path,
            "upstream_status": status.as_u16(),
            "latency_ms": total_ms,
            "network": network,
            "usage": usage,
            "reply_preview": preview,
            "error": Value::Null
        }))
        .into_response(),
        Err((stage, message)) => Json(json!({
            "status": "error",
            "mode": "basic",
            "file": canonical_file,
            "model": profile.model,
            "response_model": response_model,
            "model_match": model_match,
            "effective_reasoning_effort": profile.selected_reasoning_effort(),
            "protocol": profile.protocol.as_str(),
            "transport": transport,
            "probe_endpoint": path,
            "upstream_status": status.as_u16(),
            "latency_ms": total_ms,
            "network": network,
            "usage": usage,
            "error": {
                "stage": stage,
                "message": message
            }
        }))
        .into_response(),
    }
}

struct DeepProbeGuard {
    state: Arc<AppState>,
    key: String,
}

impl Drop for DeepProbeGuard {
    fn drop(&mut self) {
        self.state
            .deep_probe_in_flight
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.key);
    }
}

async fn admin_profile_deep_test(
    State(state): State<Arc<AppState>>,
    Json(request): Json<Value>,
) -> Response {
    let Some(file) = request["file"].as_str() else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "Missing file"})),
        )
            .into_response();
    };
    if request.get("confirm_billable") != Some(&Value::Bool(true)) {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "status": "error",
                "mode": "deep",
                "error": {
                    "stage": "request",
                    "message": "Deep compatibility test sends multiple synthetic upstream API requests and may incur API charges. Re-submit with confirm_billable: true to proceed."
                }
            })),
        )
            .into_response();
    }
    let profile = {
        let routing = state.routing.read().unwrap_or_else(|p| p.into_inner());
        match find_profile_by_name(&routing.profiles, file) {
            ProfileNameMatch::Exact(p) | ProfileNameMatch::CaseInsensitiveUnique(p) => Some(p.clone()),
            ProfileNameMatch::Ambiguous => {
                return (
                    StatusCode::CONFLICT,
                    Json(json!({"error": "Ambiguous profile filename match"})),
                )
                    .into_response();
            }
            ProfileNameMatch::NotFound => None,
        }
    };
    let Some(profile) = profile else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({"error": "Unknown native profile"})),
        )
            .into_response();
    };
    if profile.protocol != Protocol::OpenAi {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "status": "error",
                "mode": "deep",
                "error": {
                    "stage": "protocol",
                    "message": "Deep OpenAI compatibility test is only supported for OpenAI profiles"
                }
            })),
        )
            .into_response();
    }
    let guard_key = profile.file_name.to_ascii_lowercase();
    {
        let mut active = state
            .deep_probe_in_flight
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if !active.insert(guard_key.clone()) {
            return (
                StatusCode::CONFLICT,
                Json(json!({
                    "status": "error",
                    "mode": "deep",
                    "file": profile.file_name,
                    "error": {
                        "stage": "request",
                        "message": "A deep compatibility test is already running for this profile; wait for it to finish before starting another."
                    }
                })),
            )
                .into_response();
        }
    }
    let _guard = DeepProbeGuard {
        state: state.clone(),
        key: guard_key,
    };
    let report = openai_messages::run_deep_compatibility_probe(&profile, &state).await;
    Json(report).into_response()
}
