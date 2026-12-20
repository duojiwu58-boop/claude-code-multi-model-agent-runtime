//! Claude Code Messages ingress (`/v1/messages` and `/v1/messages/count_tokens`)
//! adapted to native OpenAI Responses or Chat Completions profiles.
use super::*;
use axum::http::HeaderValue;
use axum::response::sse::{Event, KeepAlive, Sse};
use futures_util::{stream, Stream, StreamExt};
use indexmap::IndexMap;
use std::collections::VecDeque;
use std::convert::Infallible;

include!("capabilities.rs");
include!("diagnostics.rs");
include!("common.rs");
include!("chat.rs");
include!("responses.rs");
include!("continuation.rs");

#[cfg(test)]
mod continuation_tests;
#[cfg(test)]
mod audit_tests;
#[cfg(test)]
mod astra_tests;

fn apply_provider_credential(
    builder: reqwest::RequestBuilder,
    profile: &ProviderProfile,
    key: &str,
) -> reqwest::RequestBuilder {
    if profile.credential_header == "authorization" {
        builder.bearer_auth(key)
    } else {
        builder.header(profile.credential_header, key)
    }
}

fn attach_diagnostic_headers(
    headers: &mut HeaderMap,
    profile: &ProviderProfile,
    replay_status: Option<&'static str>,
    replayed_items: Option<usize>,
    meta: &RequestBuildMeta,
) {
    if let Some(status) = replay_status {
        headers.insert("x-claude-bridge-reasoning", HeaderValue::from_static(status));
    }
    if let Some(items) = replayed_items {
        if let Ok(val) = HeaderValue::from_str(&items.to_string()) {
            headers.insert("x-claude-bridge-replayed-reasoning-items", val);
        }
    }
    let effort = profile.effective_openai_effort().unwrap_or("default");
    if let Ok(val) = HeaderValue::from_str(effort) {
        headers.insert("x-claude-bridge-effective-effort", val);
    }
    if let Ok(val) = HeaderValue::from_str(&profile.model) {
        headers.insert("x-claude-bridge-model", val);
    }
    if meta.budget_expanded {
        headers.insert("x-claude-bridge-budget-expanded", HeaderValue::from_static("true"));
    }
    if meta.omitted_sampling_params {
        headers.insert(
            "x-claude-bridge-omitted-params",
            HeaderValue::from_static("temperature,top_p"),
        );
    }
}

fn compute_diagnostic_flags(
    meta: &RequestBuildMeta,
    stop_reason: Option<&str>,
    usage: &OpenAiUsageMetrics,
    has_visible_text: bool,
    tool_call_count: usize,
    saw_truncated_tool: bool,
) -> Vec<&'static str> {
    let mut flags = Vec::new();
    if meta.budget_expanded {
        flags.push("budget_expanded");
    }
    if meta.budget_clamped {
        flags.push("clamped_max_output_tokens");
    }
    if meta.omitted_sampling_params {
        flags.push("omitted_sampling_params");
    }
    if saw_truncated_tool {
        flags.push("truncated_tool_arguments");
    }
    if !has_visible_text && tool_call_count == 0 {
        flags.push("empty_visible_output");
        if stop_reason == Some("max_tokens")
            && usage.reasoning_tokens.is_some_and(|tokens| tokens > 0)
        {
            flags.push("reasoning_exhausted_budget");
        }
    }
    flags
}

pub(super) async fn handle(native: &ProviderProfile, state: &AppState, req: Request) -> Response {
    let counting = canonical_messages_path(req.uri().path()) == Some("/v1/messages/count_tokens");
    let session = req
        .headers()
        .get("x-claude-bridge-session-id")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let key = match (native.credential.as_deref(), native.managed_key) {
        (Some(key), _) => Some(key),
        (None, true) => state.fallback_api_key.as_deref(),
        (None, false) => None,
    };
    let Some(key) = key else {
        return anthropic_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "api_error",
            "OpenAI provider credential is unavailable",
        );
    };

    let body = match axum::body::to_bytes(req.into_body(), MAX_MESSAGES_REQUEST_BYTES).await {
        Ok(bytes) => bytes,
        Err(_) => {
            return anthropic_error(
                StatusCode::PAYLOAD_TOO_LARGE,
                "request_too_large",
                "Cannot read Messages body within 64 MiB",
            )
        }
    };
    let mut request: Value = match serde_json::from_slice::<Value>(&body) {
        Ok(value) if value.is_object() => value,
        _ => {
            return anthropic_error(
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                "Expected a JSON object Messages request",
            )
        }
    };

    // Snapshot client's original business system prompt BEFORE bridge identity injection
    // so Responses continuation reset detection sees system removal/clearing accurately.
    let client_system = match extract_system_prompt(&request) {
        Ok(sys) => sys,
        Err(message) => {
            return anthropic_error(StatusCode::BAD_REQUEST, "invalid_request_error", &message)
        }
    };

    messages_route::apply_identity(native, &mut request);
    if counting {
        handle_count_tokens(
            native,
            key,
            &request,
            client_system,
            session.as_deref(),
            state.openai_continuations.clone(),
            state.openai_diagnostics.clone(),
        )
        .await
    } else {
        handle_create_message(
            native,
            key,
            &request,
            client_system,
            session.as_deref(),
            state.openai_continuations.clone(),
            state.openai_diagnostics.clone(),
        )
        .await
    }
}

async fn handle_count_tokens(
    profile: &ProviderProfile,
    key: &str,
    request: &Value,
    client_system: Option<String>,
    session: Option<&str>,
    cache: Arc<RwLock<ResponsesContinuationCache>>,
    diagnostics: Arc<RwLock<OpenAiDiagnosticsStore>>,
) -> Response {
    let started = Instant::now();
    let is_responses = profile.creation_path == "responses";
    let effective_effort = profile.effective_openai_effort().unwrap_or("default").to_owned();
    if !is_responses {
        // Validate the request with the exact Chat mapping rules so unsupported
        // content is surfaced rather than silently miscounted.
        if let Err(message) = build_chat_request(profile, request, false) {
            return anthropic_error(StatusCode::BAD_REQUEST, "invalid_request_error", &message);
        }
        let estimated = estimate_anthropic_input_tokens(request);
        diagnostics
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .record(OpenAiDiagnosticRecord {
                timestamp_epoch_ms: now_epoch_ms(),
                profile_file: profile.file_name.clone(),
                configured_model: profile.model.clone(),
                response_model: None,
                effective_effort,
                transport: profile.transport_name(),
                endpoint_kind: "count_tokens",
                streaming: false,
                usage: OpenAiUsageMetrics {
                    input_tokens: Some(estimated as u64),
                    ..Default::default()
                },
                total_ms: started.elapsed().as_millis() as u64,
                first_event_ms: None,
                first_text_ms: None,
                continuation_status: "n/a",
                cache_hit: false,
                cache_miss_reason: None,
                returned_reasoning_items: 0,
                replayed_reasoning_items: 0,
                replay_store_outcome: None,
                token_count_source: Some("estimated-fallback"),
                stop_reason: None,
                truncation_reason: None,
                diagnostic_flags: vec!["token_count_fallback"],
                tool_call_count: 0,
                structured_output: false,
                budget_expanded: false,
                upstream_status: None,
                error_category: None,
            });
        return anthropic_token_count_response(estimated, "estimated-fallback");
    }

    let replay = match ResponsesReplay::prepare_with_client_system(
        profile,
        key,
        request,
        client_system,
        session,
        cache,
        false,
    ) {
        Ok(replay) => replay,
        Err(message) => {
            return anthropic_error(StatusCode::BAD_REQUEST, "invalid_request_error", &message)
        }
    };
    let wire = replay.count_wire();
    let count_url = match forward_url(profile, &Uri::from_static("/v1/responses/input_tokens")) {
        Ok(url) => url,
        Err(message) => {
            return anthropic_error(StatusCode::BAD_REQUEST, "invalid_request_error", message)
        }
    };

    let native_count = async {
        let response = apply_provider_credential(profile.client.post(count_url), profile, key)
            .json(&wire)
            .send()
            .await
            .ok()?
            .error_for_status()
            .ok()?;
        let bytes = read_response_bytes_limited_with_timeout(
            response,
            MAX_UPSTREAM_RESPONSE_BYTES,
            COUNT_TOKENS_TIMEOUT,
        )
        .await
        .ok()?;
        let value: Value = serde_json::from_slice(&bytes).ok()?;
        usize::try_from(value.get("input_tokens")?.as_u64()?).ok()
    };

    let (tokens, source, flags) = match tokio::time::timeout(COUNT_TOKENS_TIMEOUT, native_count).await
    {
        Ok(Some(tokens)) => (tokens, "openai-native", Vec::new()),
        _ => (
            estimate_anthropic_input_tokens(request),
            "estimated-fallback",
            vec!["token_count_fallback"],
        ),
    };
    diagnostics
        .write()
        .unwrap_or_else(|e| e.into_inner())
        .record(OpenAiDiagnosticRecord {
            timestamp_epoch_ms: now_epoch_ms(),
            profile_file: profile.file_name.clone(),
            configured_model: profile.model.clone(),
            response_model: None,
            effective_effort,
            transport: profile.transport_name(),
            endpoint_kind: "count_tokens",
            streaming: false,
            usage: OpenAiUsageMetrics {
                input_tokens: Some(tokens as u64),
                ..Default::default()
            },
            total_ms: started.elapsed().as_millis() as u64,
            first_event_ms: None,
            first_text_ms: None,
            continuation_status: replay.status,
            cache_hit: replay.status == "replayed",
            cache_miss_reason: replay.diagnostic_miss_reason,
            returned_reasoning_items: 0,
            replayed_reasoning_items: replay.replayed_reasoning_items(),
            replay_store_outcome: None,
            token_count_source: Some(source),
            stop_reason: None,
            truncation_reason: None,
            diagnostic_flags: flags,
            tool_call_count: 0,
            structured_output: replay.build_meta.structured_output,
            budget_expanded: false,
            upstream_status: None,
            error_category: None,
        });
    anthropic_token_count_response(tokens, source)
}

#[allow(clippy::too_many_arguments)]
async fn handle_create_message(
    profile: &ProviderProfile,
    key: &str,
    request: &Value,
    client_system: Option<String>,
    session: Option<&str>,
    cache: Arc<RwLock<ResponsesContinuationCache>>,
    diagnostics: Arc<RwLock<OpenAiDiagnosticsStore>>,
) -> Response {
    let started = Instant::now();
    let stream = request
        .get("stream")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let is_responses = profile.creation_path == "responses";
    let effective_effort = profile.effective_openai_effort().unwrap_or("default").to_owned();
    let timeout = openai_response_timeout(profile);

    // Select the single configured upstream endpoint strictly from profile.creation_path.
    // Never retry or fall back to the other OpenAI endpoint after a generation failure.
    let mut replay = None;
    let (target_uri, wire, build_meta) = if is_responses {
        match ResponsesReplay::prepare_with_client_system(
            profile,
            key,
            request,
            client_system,
            session,
            cache,
            stream,
        ) {
            Ok(prepared) => {
                let wire = prepared.wire.clone();
                let meta = prepared.build_meta.clone();
                replay = Some(prepared);
                (Uri::from_static("/v1/responses"), wire, meta)
            }
            Err(message) => {
                diagnostics
                    .write()
                    .unwrap_or_else(|e| e.into_inner())
                    .record(OpenAiDiagnosticRecord {
                        timestamp_epoch_ms: now_epoch_ms(),
                        profile_file: profile.file_name.clone(),
                        configured_model: profile.model.clone(),
                        response_model: None,
                        effective_effort,
                        transport: profile.transport_name(),
                        endpoint_kind: "messages",
                        streaming: stream,
                        usage: OpenAiUsageMetrics::default(),
                        total_ms: started.elapsed().as_millis() as u64,
                        first_event_ms: None,
                        first_text_ms: None,
                        continuation_status: "n/a",
                        cache_hit: false,
                        cache_miss_reason: None,
                        returned_reasoning_items: 0,
                        replayed_reasoning_items: 0,
                        replay_store_outcome: None,
                        token_count_source: None,
                        stop_reason: None,
                        truncation_reason: None,
                        diagnostic_flags: Vec::new(),
                        tool_call_count: 0,
                        structured_output: false,
                        budget_expanded: false,
                        upstream_status: None,
                        error_category: Some("invalid_request"),
                    });
                return anthropic_error(StatusCode::BAD_REQUEST, "invalid_request_error", &message);
            }
        }
    } else {
        match build_chat_request_with_meta(profile, request, stream) {
            Ok((body, meta)) => (Uri::from_static("/v1/chat/completions"), body, meta),
            Err(message) => {
                diagnostics
                    .write()
                    .unwrap_or_else(|e| e.into_inner())
                    .record(OpenAiDiagnosticRecord {
                        timestamp_epoch_ms: now_epoch_ms(),
                        profile_file: profile.file_name.clone(),
                        configured_model: profile.model.clone(),
                        response_model: None,
                        effective_effort,
                        transport: profile.transport_name(),
                        endpoint_kind: "messages",
                        streaming: stream,
                        usage: OpenAiUsageMetrics::default(),
                        total_ms: started.elapsed().as_millis() as u64,
                        first_event_ms: None,
                        first_text_ms: None,
                        continuation_status: "n/a",
                        cache_hit: false,
                        cache_miss_reason: None,
                        returned_reasoning_items: 0,
                        replayed_reasoning_items: 0,
                        replay_store_outcome: None,
                        token_count_source: None,
                        stop_reason: None,
                        truncation_reason: None,
                        diagnostic_flags: Vec::new(),
                        tool_call_count: 0,
                        structured_output: false,
                        budget_expanded: false,
                        upstream_status: None,
                        error_category: Some("invalid_request"),
                    });
                return anthropic_error(StatusCode::BAD_REQUEST, "invalid_request_error", &message);
            }
        }
    };

    let continuation_status = replay.as_ref().map(|r| r.status).unwrap_or("n/a");
    let cache_miss_reason = replay.as_ref().and_then(|r| r.diagnostic_miss_reason);
    let replayed_items = replay
        .as_ref()
        .map_or(0, ResponsesReplay::replayed_reasoning_items);

    let url = match forward_url(profile, &target_uri) {
        Ok(url) => url,
        Err(message) => {
            return anthropic_error(StatusCode::BAD_REQUEST, "invalid_request_error", message)
        }
    };

    let send = apply_provider_credential(profile.client.post(url), profile, key)
        .json(&wire)
        .send();
    let upstream = match tokio::time::timeout(timeout, send).await {
        Ok(Ok(resp)) => resp,
        Err(_) => {
            diagnostics
                .write()
                .unwrap_or_else(|e| e.into_inner())
                .record(OpenAiDiagnosticRecord {
                    timestamp_epoch_ms: now_epoch_ms(),
                    profile_file: profile.file_name.clone(),
                    configured_model: profile.model.clone(),
                    response_model: None,
                    effective_effort,
                    transport: profile.transport_name(),
                    endpoint_kind: "messages",
                    streaming: stream,
                    usage: OpenAiUsageMetrics::default(),
                    total_ms: started.elapsed().as_millis() as u64,
                    first_event_ms: None,
                    first_text_ms: None,
                    continuation_status,
                    cache_hit: continuation_status == "replayed",
                    cache_miss_reason,
                    returned_reasoning_items: 0,
                    replayed_reasoning_items: replayed_items,
                    replay_store_outcome: None,
                    token_count_source: None,
                    stop_reason: None,
                    truncation_reason: None,
                    diagnostic_flags: Vec::new(),
                    tool_call_count: 0,
                    structured_output: build_meta.structured_output,
                    budget_expanded: build_meta.budget_expanded,
                    upstream_status: None,
                    error_category: Some("timeout"),
                });
            return anthropic_error(
                StatusCode::GATEWAY_TIMEOUT,
                "api_error",
                "OpenAI response headers timed out",
            );
        }
        Ok(Err(err)) => {
            let status = if err.is_timeout() {
                StatusCode::GATEWAY_TIMEOUT
            } else {
                StatusCode::BAD_GATEWAY
            };
            let cat = if err.is_timeout() { "timeout" } else { "transport" };
            diagnostics
                .write()
                .unwrap_or_else(|e| e.into_inner())
                .record(OpenAiDiagnosticRecord {
                    timestamp_epoch_ms: now_epoch_ms(),
                    profile_file: profile.file_name.clone(),
                    configured_model: profile.model.clone(),
                    response_model: None,
                    effective_effort,
                    transport: profile.transport_name(),
                    endpoint_kind: "messages",
                    streaming: stream,
                    usage: OpenAiUsageMetrics::default(),
                    total_ms: started.elapsed().as_millis() as u64,
                    first_event_ms: None,
                    first_text_ms: None,
                    continuation_status,
                    cache_hit: continuation_status == "replayed",
                    cache_miss_reason,
                    returned_reasoning_items: 0,
                    replayed_reasoning_items: replayed_items,
                    replay_store_outcome: None,
                    token_count_source: None,
                    stop_reason: None,
                    truncation_reason: None,
                    diagnostic_flags: Vec::new(),
                    tool_call_count: 0,
                    structured_output: build_meta.structured_output,
                    budget_expanded: build_meta.budget_expanded,
                    upstream_status: None,
                    error_category: Some(cat),
                });
            return anthropic_error(status, "api_error", "Cannot reach OpenAI upstream");
        }
    };

    let headers_ms = started.elapsed().as_millis() as u64;
    let status = upstream.status();
    if !status.is_success() {
        let retry_after = upstream.headers().get("retry-after").cloned();
        let bytes = read_response_bytes_limited_with_timeout(
            upstream,
            MAX_UPSTREAM_RESPONSE_BYTES,
            timeout,
        )
        .await
        .unwrap_or_default();
        let message = serde_json::from_slice::<Value>(&bytes)
            .ok()
            .map(|v| safe_error_message(&v))
            .unwrap_or_else(|| {
                let text = String::from_utf8_lossy(&bytes);
                let trimmed = text.trim();
                if trimmed.is_empty() {
                    format!("Upstream OpenAI returned HTTP {}", status.as_u16())
                } else {
                    sanitize_error_text(trimmed)
                }
            });
        let (mapped_status, error_type) = map_upstream_error_status(status, &message);
        let category = classify_error_category(status, &message);
        diagnostics
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .record(OpenAiDiagnosticRecord {
                timestamp_epoch_ms: now_epoch_ms(),
                profile_file: profile.file_name.clone(),
                configured_model: profile.model.clone(),
                response_model: None,
                effective_effort,
                transport: profile.transport_name(),
                endpoint_kind: "messages",
                streaming: stream,
                usage: OpenAiUsageMetrics::default(),
                total_ms: started.elapsed().as_millis() as u64,
                first_event_ms: Some(headers_ms),
                first_text_ms: None,
                continuation_status,
                cache_hit: continuation_status == "replayed",
                cache_miss_reason,
                returned_reasoning_items: 0,
                replayed_reasoning_items: replayed_items,
                replay_store_outcome: None,
                token_count_source: None,
                stop_reason: None,
                truncation_reason: None,
                diagnostic_flags: if category == "context_length_exceeded" {
                    vec!["context_length_exceeded"]
                } else {
                    Vec::new()
                },
                tool_call_count: 0,
                structured_output: build_meta.structured_output,
                budget_expanded: build_meta.budget_expanded,
                upstream_status: Some(status.as_u16()),
                error_category: Some(category),
            });
        return anthropic_error_with_retry_after(
            mapped_status,
            error_type,
            &message,
            retry_after.as_ref(),
        );
    }

    if !stream {
        let bytes = match read_response_bytes_limited_with_timeout(
            upstream,
            MAX_UPSTREAM_RESPONSE_BYTES,
            timeout,
        )
        .await
        {
            Ok(bytes) => bytes,
            Err(message) => return anthropic_error(StatusCode::BAD_GATEWAY, "api_error", &message),
        };
        let value: Value = match serde_json::from_slice(&bytes) {
            Ok(value) => value,
            Err(err) => {
                diagnostics
                    .write()
                    .unwrap_or_else(|e| e.into_inner())
                    .record(OpenAiDiagnosticRecord {
                        timestamp_epoch_ms: now_epoch_ms(),
                        profile_file: profile.file_name.clone(),
                        configured_model: profile.model.clone(),
                        response_model: None,
                        effective_effort,
                        transport: profile.transport_name(),
                        endpoint_kind: "messages",
                        streaming: false,
                        usage: OpenAiUsageMetrics::default(),
                        total_ms: started.elapsed().as_millis() as u64,
                        first_event_ms: Some(headers_ms),
                        first_text_ms: None,
                        continuation_status,
                        cache_hit: continuation_status == "replayed",
                        cache_miss_reason,
                        returned_reasoning_items: 0,
                        replayed_reasoning_items: replayed_items,
                        replay_store_outcome: None,
                        token_count_source: None,
                        stop_reason: None,
                        truncation_reason: None,
                        diagnostic_flags: Vec::new(),
                        tool_call_count: 0,
                        structured_output: build_meta.structured_output,
                        budget_expanded: build_meta.budget_expanded,
                        upstream_status: Some(status.as_u16()),
                        error_category: Some("malformed_response"),
                    });
                return anthropic_error(
                    StatusCode::BAD_GATEWAY,
                    "api_error",
                    &format!("Invalid JSON in upstream OpenAI response: {err}"),
                );
            }
        };
        let translated = if is_responses {
            translate_responses_response_detailed(&profile.model, &value)
        } else {
            translate_chat_response_detailed(&profile.model, &value)
        };
        return match translated {
            Ok(detail) => {
                let store_outcome = replay
                    .as_ref()
                    .map(|r| r.remember(&value, &detail.message));
                let stop_reason = detail.message["stop_reason"].as_str().map(str::to_owned);
                let flags = compute_diagnostic_flags(
                    &build_meta,
                    stop_reason.as_deref(),
                    &detail.usage_metrics,
                    detail.has_visible_text,
                    detail.tool_call_count,
                    detail.saw_truncated_tool,
                );
                let total_ms = started.elapsed().as_millis() as u64;
                diagnostics
                    .write()
                    .unwrap_or_else(|e| e.into_inner())
                    .record(OpenAiDiagnosticRecord {
                        timestamp_epoch_ms: now_epoch_ms(),
                        profile_file: profile.file_name.clone(),
                        configured_model: profile.model.clone(),
                        response_model: detail.response_model,
                        effective_effort,
                        transport: profile.transport_name(),
                        endpoint_kind: "messages",
                        streaming: false,
                        usage: detail.usage_metrics,
                        total_ms,
                        first_event_ms: Some(headers_ms),
                        first_text_ms: detail.has_visible_text.then_some(total_ms),
                        continuation_status,
                        cache_hit: continuation_status == "replayed",
                        cache_miss_reason,
                        returned_reasoning_items: detail.returned_reasoning_items,
                        replayed_reasoning_items: replayed_items,
                        replay_store_outcome: store_outcome,
                        token_count_source: None,
                        stop_reason,
                        truncation_reason: detail.truncation_reason,
                        diagnostic_flags: flags,
                        tool_call_count: detail.tool_call_count,
                        structured_output: build_meta.structured_output,
                        budget_expanded: build_meta.budget_expanded,
                        upstream_status: Some(status.as_u16()),
                        error_category: None,
                    });
                let mut response = Json(detail.message).into_response();
                attach_diagnostic_headers(
                    response.headers_mut(),
                    profile,
                    replay.as_ref().map(|r| r.status),
                    replay.as_ref().map(ResponsesReplay::replayed_reasoning_items),
                    &build_meta,
                );
                response
            }
            Err(message) => {
                diagnostics
                    .write()
                    .unwrap_or_else(|e| e.into_inner())
                    .record(OpenAiDiagnosticRecord {
                        timestamp_epoch_ms: now_epoch_ms(),
                        profile_file: profile.file_name.clone(),
                        configured_model: profile.model.clone(),
                        response_model: None,
                        effective_effort,
                        transport: profile.transport_name(),
                        endpoint_kind: "messages",
                        streaming: false,
                        usage: OpenAiUsageMetrics::default(),
                        total_ms: started.elapsed().as_millis() as u64,
                        first_event_ms: Some(headers_ms),
                        first_text_ms: None,
                        continuation_status,
                        cache_hit: continuation_status == "replayed",
                        cache_miss_reason,
                        returned_reasoning_items: 0,
                        replayed_reasoning_items: replayed_items,
                        replay_store_outcome: None,
                        token_count_source: None,
                        stop_reason: None,
                        truncation_reason: None,
                        diagnostic_flags: Vec::new(),
                        tool_call_count: 0,
                        structured_output: build_meta.structured_output,
                        budget_expanded: build_meta.budget_expanded,
                        upstream_status: Some(status.as_u16()),
                        error_category: Some("malformed_response"),
                    });
                anthropic_error(StatusCode::BAD_GATEWAY, "api_error", &message)
            }
        };
    }

    let diag_ctx = StreamDiagnosticContext {
        store: diagnostics,
        started,
        profile_file: profile.file_name.clone(),
        configured_model: profile.model.clone(),
        effective_effort,
        transport: profile.transport_name(),
        continuation_status,
        cache_miss_reason,
        replayed_reasoning_items: replayed_items,
        build_meta: build_meta.clone(),
        upstream_status: status.as_u16(),
        recorded: false,
    };

    if is_responses {
        let mut translator = ResponsesStreamTranslator::new(profile.model.clone());
        translator.started_at = started;
        translator.replay = replay;
        let initial = match translator.start_events() {
            Ok(events) => events,
            Err(message) => {
                return anthropic_error(StatusCode::INTERNAL_SERVER_ERROR, "api_error", &message)
            }
        };
        let mut response = Sse::new(build_anthropic_sse_stream(
            upstream,
            timeout,
            initial,
            StreamTranslator::Responses(Box::new(translator)),
            diag_ctx,
        ))
        .keep_alive(KeepAlive::default())
        .into_response();
        attach_diagnostic_headers(
            response.headers_mut(),
            profile,
            Some(continuation_status),
            Some(replayed_items),
            &build_meta,
        );
        response
    } else {
        let mut translator = ChatStreamTranslator::new(profile.model.clone());
        translator.started_at = started;
        let initial = match translator.start_events() {
            Ok(events) => events,
            Err(message) => {
                return anthropic_error(StatusCode::INTERNAL_SERVER_ERROR, "api_error", &message)
            }
        };
        let mut response = Sse::new(build_anthropic_sse_stream(
            upstream,
            timeout,
            initial,
            StreamTranslator::Chat(Box::new(translator)),
            diag_ctx,
        ))
        .keep_alive(KeepAlive::default())
        .into_response();
        attach_diagnostic_headers(response.headers_mut(), profile, None, None, &build_meta);
        response
    }
}

struct StreamDiagnosticContext {
    store: Arc<RwLock<OpenAiDiagnosticsStore>>,
    started: Instant,
    profile_file: String,
    configured_model: String,
    effective_effort: String,
    transport: &'static str,
    continuation_status: &'static str,
    cache_miss_reason: Option<&'static str>,
    replayed_reasoning_items: usize,
    build_meta: RequestBuildMeta,
    upstream_status: u16,
    recorded: bool,
}

impl StreamDiagnosticContext {
    fn flush(&mut self, translator: &StreamTranslator, error_category: Option<&'static str>) {
        if self.recorded {
            return;
        }
        self.recorded = true;
        let (
            response_model,
            usage,
            first_event_ms,
            first_text_ms,
            returned_reasoning_items,
            store_outcome,
            stop_reason,
            truncation_reason,
            tool_call_count,
            has_visible_text,
            saw_truncated_tool,
        ) = match translator {
            StreamTranslator::Responses(t) => (
                t.response_model.clone(),
                OpenAiUsageMetrics::from_responses_usage(t.usage.as_ref()),
                t.first_event_ms,
                t.first_text_ms,
                t.returned_reasoning_items,
                t.store_outcome,
                t.final_stop_reason.clone(),
                t.truncation_reason,
                t.tool_call_count,
                t.emitted_visible_text,
                t.saw_truncated_tool,
            ),
            StreamTranslator::Chat(t) => (
                t.response_model.clone(),
                OpenAiUsageMetrics::from_chat_usage(t.usage.as_ref()),
                t.first_event_ms,
                t.first_text_ms,
                0,
                None,
                t.final_stop_reason.clone(),
                t.truncation_reason,
                t.tool_call_count,
                t.emitted_visible_text,
                t.saw_truncated_tool,
            ),
        };
        let flags = compute_diagnostic_flags(
            &self.build_meta,
            stop_reason.as_deref(),
            &usage,
            has_visible_text,
            tool_call_count,
            saw_truncated_tool,
        );
        self.store
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .record(OpenAiDiagnosticRecord {
                timestamp_epoch_ms: now_epoch_ms(),
                profile_file: self.profile_file.clone(),
                configured_model: self.configured_model.clone(),
                response_model,
                effective_effort: self.effective_effort.clone(),
                transport: self.transport,
                endpoint_kind: "messages",
                streaming: true,
                usage,
                total_ms: self.started.elapsed().as_millis() as u64,
                first_event_ms,
                first_text_ms,
                continuation_status: self.continuation_status,
                cache_hit: self.continuation_status == "replayed",
                cache_miss_reason: self.cache_miss_reason,
                returned_reasoning_items,
                replayed_reasoning_items: self.replayed_reasoning_items,
                replay_store_outcome: store_outcome,
                token_count_source: None,
                stop_reason,
                truncation_reason,
                diagnostic_flags: flags,
                tool_call_count,
                structured_output: self.build_meta.structured_output,
                budget_expanded: self.build_meta.budget_expanded,
                upstream_status: Some(self.upstream_status),
                error_category,
            });
    }
}

enum StreamTranslator {
    Chat(Box<ChatStreamTranslator>),
    Responses(Box<ResponsesStreamTranslator>),
}

impl StreamTranslator {
    fn finished(&self) -> bool {
        match self {
            Self::Chat(t) => t.finished,
            Self::Responses(t) => t.finished,
        }
    }

    fn process_frame(&mut self, frame: &SseFrame) -> Result<Vec<Event>, String> {
        match self {
            Self::Chat(t) => t.process_frame(frame),
            Self::Responses(t) => t.process_frame(frame),
        }
    }

    fn finish_eof(&mut self) -> Result<Vec<Event>, String> {
        match self {
            Self::Chat(t) => t.finish_eof(),
            Self::Responses(t) => t.finish_eof(),
        }
    }
}

struct OpenAiSseDriver<S> {
    upstream: S,
    decoder: SseFrameDecoder,
    translator: StreamTranslator,
    queue: VecDeque<Event>,
    done: bool,
    diag: StreamDiagnosticContext,
}

impl<S> Drop for OpenAiSseDriver<S> {
    fn drop(&mut self) {
        if !self.diag.recorded {
            let category = if self.translator.finished() {
                None
            } else {
                Some("cancelled")
            };
            self.diag.flush(&self.translator, category);
        }
    }
}

fn build_anthropic_sse_stream(
    upstream: reqwest::Response,
    idle_timeout: Duration,
    initial_events: Vec<Event>,
    translator: StreamTranslator,
    diag: StreamDiagnosticContext,
) -> impl Stream<Item = Result<Event, Infallible>> + Send + 'static {
    let driver = OpenAiSseDriver {
        upstream: Box::pin(upstream_with_idle_timeout(
            upstream.bytes_stream(),
            idle_timeout,
        )),
        decoder: SseFrameDecoder::default(),
        translator,
        queue: initial_events.into_iter().collect(),
        done: false,
        diag,
    };

    stream::unfold(driver, |mut driver| async move {
        loop {
            if let Some(event) = driver.queue.pop_front() {
                return Some((Ok(event), driver));
            }
            if driver.done {
                return None;
            }
            match driver.upstream.next().await {
                Some(Ok(bytes)) => match driver.decoder.push_bytes(&bytes) {
                    Ok(frames) => {
                        for frame in frames {
                            match driver.translator.process_frame(&frame) {
                                Ok(events) => {
                                    driver.queue.extend(events);
                                    if driver.translator.finished() {
                                        driver.diag.flush(&driver.translator, None);
                                        driver.done = true;
                                        break;
                                    }
                                }
                                Err(message) => {
                                    driver.diag.flush(&driver.translator, Some("stream_error"));
                                    driver
                                        .queue
                                        .push_back(anthropic_stream_error_event("api_error", &message));
                                    driver.done = true;
                                    break;
                                }
                            }
                        }
                    }
                    Err(message) => {
                        driver.diag.flush(&driver.translator, Some("malformed_response"));
                        driver
                            .queue
                            .push_back(anthropic_stream_error_event("api_error", &message));
                        driver.done = true;
                    }
                },
                Some(Err(err)) => {
                    let cat = if err.kind() == std::io::ErrorKind::TimedOut {
                        "timeout"
                    } else {
                        "transport"
                    };
                    driver.diag.flush(&driver.translator, Some(cat));
                    driver.queue.push_back(anthropic_stream_error_event(
                        "api_error",
                        &format!("Upstream stream transport failed: {err}"),
                    ));
                    driver.done = true;
                }
                None => {
                    driver.done = true;
                    match driver.decoder.finish() {
                        Ok(frames) => {
                            let mut failed = false;
                            for frame in frames {
                                match driver.translator.process_frame(&frame) {
                                    Ok(events) => driver.queue.extend(events),
                                    Err(message) => {
                                        driver.diag.flush(&driver.translator, Some("stream_error"));
                                        driver.queue.push_back(anthropic_stream_error_event(
                                            "api_error",
                                            &message,
                                        ));
                                        failed = true;
                                        break;
                                    }
                                }
                            }
                            if !failed {
                                match driver.translator.finish_eof() {
                                    Ok(events) => {
                                        driver.queue.extend(events);
                                        driver.diag.flush(&driver.translator, None);
                                    }
                                    Err(message) => {
                                        driver.diag.flush(&driver.translator, Some("premature_eof"));
                                        driver.queue.push_back(anthropic_stream_error_event(
                                            "api_error",
                                            &message,
                                        ));
                                    }
                                }
                            }
                        }
                        Err(message) => {
                            driver.diag.flush(&driver.translator, Some("malformed_response"));
                            driver
                                .queue
                                .push_back(anthropic_stream_error_event("api_error", &message));
                        }
                    }
                }
            }
        }
    })
}

/// Runs a synthetic, isolated deep compatibility check across the full Claude Messages
/// -> OpenAI adapter pipeline (JSON, SSE, token counting, Structured Outputs, tool use
/// + multi-turn continuation) without modifying the active profile or production cache.
pub(super) async fn run_deep_compatibility_probe(
    profile: &ProviderProfile,
    state: &AppState,
) -> Value {
    let started = Instant::now();
    let key = match (profile.credential.as_deref(), profile.managed_key) {
        (Some(key), _) => Some(key),
        (None, true) => state.fallback_api_key.as_deref(),
        (None, false) => None,
    };
    let Some(key) = key else {
        return json!({
            "status": "error",
            "mode": "deep",
            "file": profile.file_name,
            "model": profile.model,
            "transport": profile.transport_name(),
            "error": {
                "stage": "auth",
                "message": "OpenAI provider credential is unavailable"
            }
        });
    };

    let isolated_cache: Arc<RwLock<ResponsesContinuationCache>> = Default::default();
    let isolated_diag: Arc<RwLock<OpenAiDiagnosticsStore>> = Default::default();
    let probe_session = format!("deep-probe-{}", Uuid::new_v4().simple());
    let caps = profile.openai_capabilities();
    let is_responses = profile.creation_path == "responses";
    let mut checks = Vec::new();
    let mut passed = 0usize;
    let mut failed = 0usize;
    let mut skipped = 0usize;

    let mut record_check = |name: &str, ok: Option<bool>, detail: Value, elapsed_ms: u128| {
        let status = match ok {
            Some(true) => {
                passed += 1;
                "passed"
            }
            Some(false) => {
                failed += 1;
                "failed"
            }
            None => {
                skipped += 1;
                "skipped"
            }
        };
        checks.push(json!({
            "check": name,
            "status": status,
            "latency_ms": elapsed_ms,
            "detail": detail
        }));
    };

    // 1. Non-streaming Claude Messages JSON translation
    let c1_start = Instant::now();
    let json_req = json!({
        "model": "claude-probe",
        "max_tokens": 64,
        "messages": [{"role": "user", "content": "Reply with the single word READY."}]
    });
    let r1 = handle_create_message(
        profile,
        key,
        &json_req,
        None,
        None,
        isolated_cache.clone(),
        isolated_diag.clone(),
    )
    .await;
    let r1_status = r1.status();
    let r1_bytes = axum::body::to_bytes(r1.into_body(), 1024 * 1024)
        .await
        .unwrap_or_default();
    let r1_val = serde_json::from_slice::<Value>(&r1_bytes).ok();
    let r1_text = r1_val
        .as_ref()
        .and_then(|v| v["content"].as_array())
        .and_then(|arr| {
            arr.iter()
                .find_map(|b| (b["type"] == "text").then(|| b["text"].as_str()).flatten())
        })
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let r1_model = r1_val
        .as_ref()
        .and_then(|v| v["model"].as_str())
        .map(str::to_owned);
    let r1_ok = r1_status == StatusCode::OK
        && r1_val.as_ref().is_some_and(|v| v["type"] == "message")
        && r1_text.is_some();
    record_check(
        "messages_json",
        Some(r1_ok),
        json!({
            "http_status": r1_status.as_u16(),
            "response_model": r1_model,
            "model_match": classify_model_match(&profile.model, r1_model.as_deref()),
            "has_text": r1_text.is_some(),
            "stop_reason": r1_val.as_ref().and_then(|v| v.get("stop_reason"))
        }),
        c1_start.elapsed().as_millis(),
    );

    // 2. Streaming Claude Messages SSE
    let c2_start = Instant::now();
    let sse_req = json!({
        "model": "claude-probe",
        "max_tokens": 64,
        "stream": true,
        "messages": [{"role": "user", "content": "Reply with the single word STREAM_OK."}]
    });
    let r2 = handle_create_message(
        profile,
        key,
        &sse_req,
        None,
        None,
        isolated_cache.clone(),
        isolated_diag.clone(),
    )
    .await;
    let r2_status = r2.status();
    let r2_bytes = axum::body::to_bytes(r2.into_body(), 1024 * 1024)
        .await
        .unwrap_or_default();
    let r2_body = String::from_utf8_lossy(&r2_bytes);
    let saw_start = r2_body.contains("event: message_start");
    let saw_delta = r2_body.contains("text_delta");
    let saw_stop = r2_body.contains("event: message_stop");
    let saw_err = r2_body.contains("event: error");
    let r2_ok = r2_status == StatusCode::OK && saw_start && saw_delta && saw_stop && !saw_err;
    record_check(
        "messages_sse",
        Some(r2_ok),
        json!({
            "http_status": r2_status.as_u16(),
            "message_start": saw_start,
            "text_delta": saw_delta,
            "message_stop": saw_stop,
            "stream_error": saw_err
        }),
        c2_start.elapsed().as_millis(),
    );

    // 3. Token counting
    let c3_start = Instant::now();
    let r3 = handle_count_tokens(
        profile,
        key,
        &json_req,
        None,
        None,
        isolated_cache.clone(),
        isolated_diag.clone(),
    )
    .await;
    let r3_status = r3.status();
    let r3_source = r3
        .headers()
        .get("x-claude-bridge-token-count")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let r3_bytes = axum::body::to_bytes(r3.into_body(), 256 * 1024)
        .await
        .unwrap_or_default();
    let r3_tokens = serde_json::from_slice::<Value>(&r3_bytes)
        .ok()
        .and_then(|v| v["input_tokens"].as_u64());
    let r3_ok = r3_status == StatusCode::OK && r3_tokens.is_some_and(|n| n > 0);
    record_check(
        "token_count",
        Some(r3_ok),
        json!({
            "http_status": r3_status.as_u16(),
            "source": r3_source,
            "input_tokens": r3_tokens
        }),
        c3_start.elapsed().as_millis(),
    );

    // 4. Structured Outputs
    let c4_start = Instant::now();
    if !caps.supports_structured_outputs {
        record_check(
            "structured_outputs",
            None,
            json!({"reason": "Model capabilities mark Structured Outputs unsupported"}),
            0,
        );
    } else {
        let so_req = json!({
            "model": "claude-probe",
            "max_tokens": 128,
            "output_config": {
                "format": {
                    "type": "json_schema",
                    "name": "probe_status",
                    "strict": true,
                    "schema": {
                        "type": "object",
                        "properties": {
                            "ok": {"type": "boolean"}
                        },
                        "required": ["ok"],
                        "additionalProperties": false
                    }
                }
            },
            "messages": [{"role": "user", "content": "Return JSON with ok set to true."}]
        });
        let r4 = handle_create_message(
            profile,
            key,
            &so_req,
            None,
            None,
            isolated_cache.clone(),
            isolated_diag.clone(),
        )
        .await;
        let r4_status = r4.status();
        let r4_bytes = axum::body::to_bytes(r4.into_body(), 1024 * 1024)
            .await
            .unwrap_or_default();
        let r4_val = serde_json::from_slice::<Value>(&r4_bytes).ok();
        let parsed_json = r4_val
            .as_ref()
            .and_then(|v| v["content"].as_array())
            .and_then(|arr| {
                arr.iter()
                    .find_map(|b| (b["type"] == "text").then(|| b["text"].as_str()).flatten())
            })
            .and_then(|txt| serde_json::from_str::<Value>(txt.trim()).ok());
        let valid_schema = parsed_json
            .as_ref()
            .and_then(Value::as_object)
            .is_some_and(|obj| obj.len() == 1 && obj.get("ok").and_then(Value::as_bool).is_some());
        let r4_ok = r4_status == StatusCode::OK && valid_schema;
        record_check(
            "structured_outputs",
            Some(r4_ok),
            json!({
                "http_status": r4_status.as_u16(),
                "valid_schema_output": valid_schema
            }),
            c4_start.elapsed().as_millis(),
        );
    }

    // 5. Tool call + Tool result continuation (+ encrypted reasoning replay for Responses)
    let c5_start = Instant::now();
    let probe_tools = json!([{
        "name": "echo_probe",
        "description": "Synthetic non-destructive probe tool that echoes a value.",
        "input_schema": {
            "type": "object",
            "properties": {"value": {"type": "string"}},
            "required": ["value"],
            "additionalProperties": false
        }
    }]);
    let t1_req = json!({
        "model": "claude-probe",
        "max_tokens": 256,
        "tools": probe_tools,
        "tool_choice": {"type": "tool", "name": "echo_probe"},
        "messages": [{"role": "user", "content": "Call echo_probe with value 'ping'."}]
    });
    let t1_res = handle_create_message(
        profile,
        key,
        &t1_req,
        None,
        Some(&probe_session),
        isolated_cache.clone(),
        isolated_diag.clone(),
    )
    .await;
    let t1_status = t1_res.status();
    let t1_bytes = axum::body::to_bytes(t1_res.into_body(), 1024 * 1024)
        .await
        .unwrap_or_default();
    let t1_val = serde_json::from_slice::<Value>(&t1_bytes).ok();
    let tool_use = t1_val
        .as_ref()
        .and_then(|v| v["content"].as_array())
        .and_then(|arr| arr.iter().find(|b| b["type"] == "tool_use"))
        .cloned();

    if let (StatusCode::OK, Some(t1_msg), Some(call)) = (t1_status, t1_val, tool_use) {
        let call_id = call["id"].as_str().unwrap_or("probe_call");
        let t2_req = json!({
            "model": "claude-probe",
            "max_tokens": 128,
            "tools": probe_tools,
            "messages": [
                {"role": "user", "content": "Call echo_probe with value 'ping'."},
                {"role": "assistant", "content": t1_msg["content"]},
                {"role": "user", "content": [{"type": "tool_result", "tool_use_id": call_id, "content": "pong"}]}
            ]
        });
        let t2_res = handle_create_message(
            profile,
            key,
            &t2_req,
            None,
            Some(&probe_session),
            isolated_cache.clone(),
            isolated_diag.clone(),
        )
        .await;
        let t2_status = t2_res.status();
        let replay_hdr = t2_res
            .headers()
            .get("x-claude-bridge-reasoning")
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        let replayed_count = t2_res
            .headers()
            .get("x-claude-bridge-replayed-reasoning-items")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.parse::<usize>().ok())
            .unwrap_or(0);
        let t2_bytes = axum::body::to_bytes(t2_res.into_body(), 1024 * 1024)
            .await
            .unwrap_or_default();
        let t2_val = serde_json::from_slice::<Value>(&t2_bytes).ok();
        let t2_has_text = t2_val
            .as_ref()
            .and_then(|v| v["content"].as_array())
            .is_some_and(|arr| {
                arr.iter().any(|b| {
                    b["type"] == "text"
                        && b["text"].as_str().is_some_and(|s| !s.trim().is_empty())
                })
            });
        let t2_ok = t2_status == StatusCode::OK
            && t2_has_text
            && (!is_responses || replay_hdr.as_deref() == Some("replayed"));
        record_check(
            "tool_and_continuation",
            Some(t2_ok),
            json!({
                "turn1_status": t1_status.as_u16(),
                "turn2_status": t2_status.as_u16(),
                "turn2_has_text": t2_has_text,
                "continuation_status": replay_hdr,
                "replayed_reasoning_items": replayed_count
            }),
            c5_start.elapsed().as_millis(),
        );
    } else {
        record_check(
            "tool_and_continuation",
            Some(false),
            json!({
                "turn1_status": t1_status.as_u16(),
                "received_tool_use": false
            }),
            c5_start.elapsed().as_millis(),
        );
    }

    let overall_ok = failed == 0 && passed > 0;
    json!({
        "status": if overall_ok { "ok" } else { "error" },
        "mode": "deep",
        "file": profile.file_name,
        "model": profile.model,
        "effective_reasoning_effort": profile.selected_reasoning_effort(),
        "protocol": profile.protocol.as_str(),
        "transport": profile.transport_name(),
        "latency_ms": started.elapsed().as_millis(),
        "summary": {
            "passed": passed,
            "failed": failed,
            "skipped": skipped
        },
        "checks": checks,
        "error": if overall_ok {
            Value::Null
        } else {
            json!({
                "stage": "protocol",
                "message": format!("Deep compatibility probe finished with {failed} failed check(s)")
            })
        }
    })
}
