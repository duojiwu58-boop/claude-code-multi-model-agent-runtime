async fn admin_profiles(State(state): State<Arc<AppState>>) -> Response {
    let profiles = {
        let Ok(routing) = state.routing.read() else {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"error": "Cannot read provider routing state"})),
            )
                .into_response();
        };
        routing
            .profiles
            .iter()
            .map(|profile| provider_profile_json(profile, &routing.active_file))
            .collect::<Vec<_>>()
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
    json!({
        "file": p.file_name,
        "name": p.display_name,
        "model": p.model,
        "base_url": redact_url_credentials(p.base_url.as_str()),
        "proxy": p.proxy_url.as_deref().map(redact_url_credentials),
        "protocol": p.protocol.as_str(),
        "transport": p.transport_name(),
        "reasoning_effort": if p.protocol == Protocol::OpenAi {
            Some(p.reasoning_effort.as_deref().unwrap_or("default").to_owned())
        } else { gemini_messages::effective_level(p) },
        "reasoning_effort_choices": if p.protocol == Protocol::OpenAi {
            &["default","low","medium","high","xhigh"][..]
        } else { gemini_messages::thinking_choices(p) },
        "reasoning_effort_locked": gemini_messages::thinking_locked(p),
        "active": p.file_name == active_file
    })
}

async fn health(State(state): State<Arc<AppState>>) -> Json<Value> {
    let profile = active_provider_profile(&state);
    Json(
        json!({"status":"ok","model":profile.as_ref().map(|p|&p.model),"active_profile":profile.as_ref().map(|p|provider_profile_json(p,&p.file_name))}),
    )
}

async fn admin_status(State(state): State<Arc<AppState>>) -> Json<Value> {
    let profile = active_provider_profile(&state);
    let stamp =
        provider_config_stamp_async(state.providers_dir.clone(), state.settings_dir.clone())
            .await
            .ok();
    Json(
        json!({"status":"ok","active_profile":profile.as_ref().map(|p|provider_profile_json(p,&p.file_name)),
        "gemini_thinking_level":profile.as_ref().and_then(gemini_messages::effective_level),
        "gemini_thinking_choices":profile.as_ref().map(gemini_messages::thinking_choices).unwrap_or(&[]),
        "gemini_thinking_locked":profile.as_ref().is_some_and(gemini_messages::thinking_locked),
        "providers_dir":state.providers_dir,"settings_dir":state.settings_dir,"config_stamp":stamp,"settings_stamp":stamp}),
    )
}

async fn persist_selection(state: &AppState, file: &str) -> Result<(), String> {
    let path = state.bridge_state_path.clone();
    let file = file.to_owned();
    tokio::task::spawn_blocking(move || {
        let mut data = read_state_object(&path);
        data.insert("active_profile".into(), json!(file));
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
    let profile = state
        .routing
        .read()
        .unwrap_or_else(|p| p.into_inner())
        .profiles
        .iter()
        .find(|p| p.file_name == file)
        .cloned();
    let Some(profile) = profile else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({"error":"Unknown native profile"})),
        )
            .into_response();
    };
    if let Err(e) = persist_selection(&state, file).await {
        return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"error":e}))).into_response();
    }
    state
        .routing
        .write()
        .unwrap_or_else(|p| p.into_inner())
        .active_file = file.into();
    Json(json!({"status":"ok","active_profile":provider_profile_json(&profile,file)}))
        .into_response()
}

async fn admin_reload_profiles(State(state): State<Arc<AppState>>) -> Response {
    let _transition = state.admin_state_lock.lock().await;
    let loader = state.clone();
    let (profiles, active_file) = match tokio::task::spawn_blocking(move || {
        let proxy = load_persisted_gemini_proxy(&loader.bridge_state_path)
            .unwrap_or_else(|| loader.gemini_proxy.clone());
        let mut profiles = load_profiles(
            &loader.providers_dir,
            &loader.settings_dir,
            loader.listen,
            proxy.as_deref(),
        )?;
        let active_file = restore_profile_settings(&mut profiles, &loader.bridge_state_path);
        Ok::<_, String>((profiles, active_file))
    })
    .await
    {
        Ok(Ok(profiles)) => profiles,
        Ok(Err(e)) => return (StatusCode::BAD_REQUEST, Json(json!({"error":e}))).into_response(),
        Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    };
    if let Err(e) = persist_selection(&state, &active_file).await {
        return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"error":e}))).into_response();
    }
    let count = profiles.len();
    *state.routing.write().unwrap_or_else(|p| p.into_inner()) = ProviderRoutingState {
        profiles,
        active_file,
    };
    Json(json!({"status":"ok","profile_count":count})).into_response()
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
    let effort = match value.as_str() {
        Some("default") => None,
        Some(value) if OPENAI_EFFORTS.contains(&value) => Some(value.to_owned()),
        _ => return (StatusCode::BAD_REQUEST, Json(json!({"error":"Invalid reasoning effort"}))).into_response(),
    };
    let _transition = state.admin_state_lock.lock().await;
    let (index, gemini, key) = {
        let routing = state.routing.read().unwrap_or_else(|e| e.into_inner());
        let selected_file = file.unwrap_or(&routing.active_file);
        let Some((i, p)) = routing.profiles.iter().enumerate().find(|(_, p)| p.file_name == selected_file) else {
            return (StatusCode::NOT_FOUND, Json(json!({"error":"Unknown native profile"}))).into_response();
        };
        if p.protocol == Protocol::Gemini && gemini_messages::thinking_locked(p) {
            return (StatusCode::BAD_REQUEST, Json(json!({"error":"Gemini thinking level is locked by the profile"}))).into_response();
        }
        if !(file.is_some() && p.protocol == Protocol::OpenAi)
            && !effort.as_deref().is_some_and(|level| gemini_messages::thinking_choices(p).contains(&level)) {
            return (StatusCode::BAD_REQUEST, Json(json!({"error":"Thinking level is unsupported by this profile"}))).into_response();
        }
        (i, p.protocol == Protocol::Gemini, p.file_name.clone())
    };
    let path = state.bridge_state_path.clone();
    let selected = effort.clone();
    let saved = tokio::task::spawn_blocking(move || {
        let mut data = read_state_object(&path);
        if gemini {
            data.insert("gemini_thinking_level".into(), json!(selected));
        } else {
            let efforts = data.entry("openai_reasoning_efforts").or_insert_with(|| json!({}))
                .as_object_mut().ok_or("Invalid persisted reasoning efforts")?;
            if let Some(value) = selected {
                efforts.insert(key, json!(value));
            } else {
                efforts.remove(&key);
            }
        }
        write_state_atomically(&path, &Value::Object(data).to_string())
    }).await.map_err(|e| e.to_string()).and_then(|result| result);
    if let Err(message) = saved {
        return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"error":message}))).into_response();
    }
    let mut routing = state.routing.write().unwrap_or_else(|e| e.into_inner());
    if gemini {
        for profile in routing.profiles.iter_mut().filter(|p| !gemini_messages::thinking_choices(p).is_empty()) {
            profile.reasoning_effort.clone_from(&effort);
        }
        if file.is_none() {
            return Json(json!({"status":"ok","gemini_thinking_level":effort})).into_response();
        }
    } else {
        routing.profiles[index].reasoning_effort = effort;
    }
    Json(provider_profile_json(&routing.profiles[index], &routing.active_file)).into_response()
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

async fn admin_profile_test(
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
    let profile = state
        .routing
        .read()
        .unwrap_or_else(|p| p.into_inner())
        .profiles
        .iter()
        .find(|p| p.file_name == file)
        .cloned();
    let Some(profile) = profile else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({"error":"Unknown native profile"})),
        )
            .into_response();
    };
    let generate_path = format!(
        "/v1beta/models/{}:generateContent",
        profile.model.trim_start_matches("models/")
    );
    let (path, mut input) = match profile.protocol {
        Protocol::Anthropic => (
            "/v1/messages",
            json!({"model":profile.model,"max_tokens":16,"messages":[{"role":"user","content":"Reply OK"}]}),
        ),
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
    let probe = async {
        let response = forward_native(&profile, &state, req).await;
        let status = response.status();
        let body = match axum::body::to_bytes(response.into_body(), 1024 * 1024).await {
            Ok(bytes) => bytes,
            Err(err) => {
                return (
                    status,
                    Err(("response", format!("Cannot read probe response: {err}"))),
                );
            }
        };
        let outcome = validate_probe_response(path, status, &body);
        (status, outcome)
    };
    let (status, outcome) = tokio::time::timeout(Duration::from_secs(60), probe)
        .await
        .unwrap_or_else(|_| {
            (
                StatusCode::GATEWAY_TIMEOUT,
                Err(("timeout", "Profile probe timed out after 60000 ms".into())),
            )
        });
    let transport = profile.transport_name();
    match outcome {
        Ok(preview) => Json(json!({
            "status": "ok",
            "file": file,
            "model": profile.model,
            "protocol": profile.protocol.as_str(),
            "transport": transport,
            "probe_endpoint": path,
            "upstream_status": status.as_u16(),
            "latency_ms": start.elapsed().as_millis(),
            "reply_preview": preview,
            "error": Value::Null
        }))
        .into_response(),
        Err((stage, message)) => Json(json!({
            "status": "error",
            "file": file,
            "model": profile.model,
            "protocol": profile.protocol.as_str(),
            "transport": transport,
            "probe_endpoint": path,
            "upstream_status": status.as_u16(),
            "latency_ms": start.elapsed().as_millis(),
            "error": {
                "stage": stage,
                "message": message
            }
        }))
        .into_response(),
    }
}
