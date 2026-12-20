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
#[cfg(test)]
mod phase2_tests;
#[cfg(test)]
mod phase3_tests;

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
    if meta.budget_skipped_small_request {
        flags.push("budget_expansion_skipped_small_request");
    }
    if meta.budget_clamped {
        flags.push("clamped_max_output_tokens");
    }
    if meta.budget_cancelled_for_context {
        flags.push("budget_expansion_cancelled_for_context");
    }
    if meta.input_near_or_over_limit {
        flags.push("estimated_input_exceeds_max_input");
    }
    if meta.long_context_warning {
        flags.push("long_context_warning");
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
    handle_count_tokens_detailed(
        profile,
        key,
        request,
        client_system,
        session,
        cache,
        diagnostics,
        COUNT_TOKENS_TIMEOUT,
    )
    .await
    .0
}

#[allow(clippy::too_many_arguments)]
async fn handle_count_tokens_detailed(
    profile: &ProviderProfile,
    key: &str,
    request: &Value,
    client_system: Option<String>,
    session: Option<&str>,
    cache: Arc<RwLock<ResponsesContinuationCache>>,
    diagnostics: Arc<RwLock<OpenAiDiagnosticsStore>>,
    timeout: Duration,
) -> (Response, Option<String>) {
    handle_count_tokens_with_deadline(
        profile,
        key,
        request,
        client_system,
        session,
        cache,
        diagnostics,
        timeout,
        None,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn handle_count_tokens_with_deadline(
    profile: &ProviderProfile,
    key: &str,
    request: &Value,
    client_system: Option<String>,
    session: Option<&str>,
    cache: Arc<RwLock<ResponsesContinuationCache>>,
    diagnostics: Arc<RwLock<OpenAiDiagnosticsStore>>,
    timeout: Duration,
    hard_deadline: Option<tokio::time::Instant>,
) -> (Response, Option<String>) {
    let started = Instant::now();
    let is_responses = profile.creation_path == "responses";
    let effective_effort = profile.effective_openai_effort().unwrap_or("default").to_owned();
    if !is_responses {
        // Validate the request with the exact Chat mapping rules so unsupported
        // content is surfaced rather than silently miscounted.
        if let Err(message) = build_chat_request(profile, request, false) {
            return (
                anthropic_error(StatusCode::BAD_REQUEST, "invalid_request_error", &message),
                Some("invalid_request".to_string()),
            );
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
                replay_reset_reason: None,
                system_update_count: 0,
                system_update_bytes: 0,
                replay_input_estimated_tokens: Some(estimated as u64),
                replay_entry_bytes: None,
                long_context_warning: false,
                returned_reasoning_items: 0,
                replayed_reasoning_items: 0,
                replay_store_outcome: None,
                token_count_source: Some("estimated-fallback"),
                stop_reason: None,
                truncation_reason: None,
                diagnostic_flags: vec!["token_count_fallback"],
                tool_call_count: 0,
                structured_output: false,
                requested_max_tokens: None,
                effective_max_output_tokens: None,
                budget_expanded: false,
                budget_skipped_small_request: false,
                budget_clamped: false,
                budget_cancelled_for_context: false,
                upstream_status: None,
                error_category: None,
            });
        return (
            anthropic_token_count_response(estimated, "estimated-fallback"),
            Some("chat_no_native_endpoint".to_string()),
        );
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
            return (
                anthropic_error(StatusCode::BAD_REQUEST, "invalid_request_error", &message),
                Some("invalid_request".to_string()),
            )
        }
    };
    let wire = replay.count_wire();
    let count_url = match forward_url(profile, &Uri::from_static("/v1/responses/input_tokens")) {
        Ok(url) => url,
        Err(message) => {
            return (
                anthropic_error(StatusCode::BAD_REQUEST, "invalid_request_error", message),
                Some("invalid_url".to_string()),
            )
        }
    };

    let count_deadline = match hard_deadline {
        Some(dl) => (tokio::time::Instant::now() + timeout).min(dl),
        None => tokio::time::Instant::now() + timeout,
    };

    let native_count = async {
        let response = apply_provider_credential(profile.client.post(count_url), profile, key)
            .json(&wire)
            .send()
            .await
            .map_err(|err| {
                if err.is_timeout() {
                    "timeout".to_string()
                } else {
                    "transport_error".to_string()
                }
            })?;
        let status = response.status();
        if !status.is_success() {
            return Err(format!("upstream_http_{}", status.as_u16()));
        }
        let bytes = read_response_bytes_limited_with_deadline(
            response,
            MAX_UPSTREAM_RESPONSE_BYTES,
            timeout,
            Some(count_deadline),
        )
        .await
        .map_err(|err| match err {
            ReadResponseError::Timeout(_) => "timeout".to_string(),
            _ => "read_error".to_string(),
        })?;
        let value: Value =
            serde_json::from_slice(&bytes).map_err(|_| "invalid_json".to_string())?;
        let tokens = value
            .get("input_tokens")
            .and_then(Value::as_u64)
            .and_then(|n| usize::try_from(n).ok())
            .ok_or_else(|| "missing_input_tokens".to_string())?;
        Ok::<usize, String>(tokens)
    };

    let (tokens, source, flags, fallback_reason) =
        match tokio::time::timeout_at(count_deadline, native_count).await {
            Ok(Ok(tokens)) => (tokens, "openai-native", Vec::new(), None),
            Ok(Err(reason)) => (
                estimate_anthropic_input_tokens(request),
                "estimated-fallback",
                vec!["token_count_fallback"],
                Some(reason),
            ),
            Err(_) => (
                estimate_anthropic_input_tokens(request),
                "estimated-fallback",
                vec!["token_count_fallback"],
                Some("timeout".to_string()),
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
            replay_reset_reason: replay.replay_reset_reason,
            system_update_count: replay.system_update_count,
            system_update_bytes: replay.system_update_bytes,
            replay_input_estimated_tokens: replay.build_meta.estimated_input_tokens,
            replay_entry_bytes: replay.replay_entry_bytes,
            long_context_warning: replay.build_meta.long_context_warning,
            returned_reasoning_items: 0,
            replayed_reasoning_items: replay.replayed_reasoning_items(),
            replay_store_outcome: None,
            token_count_source: Some(source),
            stop_reason: None,
            truncation_reason: None,
            diagnostic_flags: flags,
            tool_call_count: 0,
            structured_output: replay.build_meta.structured_output,
            requested_max_tokens: replay.build_meta.requested_max_tokens,
            effective_max_output_tokens: replay.build_meta.effective_max_output_tokens,
            budget_expanded: false,
            budget_skipped_small_request: false,
            budget_clamped: false,
            budget_cancelled_for_context: false,
            upstream_status: None,
            error_category: None,
        });
    (anthropic_token_count_response(tokens, source), fallback_reason)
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
    handle_create_message_with_deadline(
        profile,
        key,
        request,
        client_system,
        session,
        cache,
        diagnostics,
        openai_response_timeout(profile),
        None,
    )
    .await
}

#[cfg_attr(not(test), allow(dead_code))]
#[allow(clippy::too_many_arguments)]
async fn handle_create_message_with_timeout(
    profile: &ProviderProfile,
    key: &str,
    request: &Value,
    client_system: Option<String>,
    session: Option<&str>,
    cache: Arc<RwLock<ResponsesContinuationCache>>,
    diagnostics: Arc<RwLock<OpenAiDiagnosticsStore>>,
    timeout: Duration,
) -> Response {
    let deadline = tokio::time::Instant::now() + timeout;
    handle_create_message_with_deadline(
        profile,
        key,
        request,
        client_system,
        session,
        cache,
        diagnostics,
        timeout,
        Some(deadline),
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn handle_create_message_with_deadline(
    profile: &ProviderProfile,
    key: &str,
    request: &Value,
    client_system: Option<String>,
    session: Option<&str>,
    cache: Arc<RwLock<ResponsesContinuationCache>>,
    diagnostics: Arc<RwLock<OpenAiDiagnosticsStore>>,
    timeout: Duration,
    hard_deadline: Option<tokio::time::Instant>,
) -> Response {
    let started = Instant::now();
    let stream = request
        .get("stream")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let is_responses = profile.creation_path == "responses";
    let effective_effort = profile.effective_openai_effort().unwrap_or("default").to_owned();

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
                        replay_reset_reason: None,
                        system_update_count: 0,
                        system_update_bytes: 0,
                        replay_input_estimated_tokens: None,
                        replay_entry_bytes: None,
                        long_context_warning: false,
                        returned_reasoning_items: 0,
                        replayed_reasoning_items: 0,
                        replay_store_outcome: None,
                        token_count_source: None,
                        stop_reason: None,
                        truncation_reason: None,
                        diagnostic_flags: Vec::new(),
                        tool_call_count: 0,
                        structured_output: false,
                        requested_max_tokens: None,
                        effective_max_output_tokens: None,
                        budget_expanded: false,
                        budget_skipped_small_request: false,
                        budget_clamped: false,
                        budget_cancelled_for_context: false,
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
                        replay_reset_reason: None,
                        system_update_count: 0,
                        system_update_bytes: 0,
                        replay_input_estimated_tokens: None,
                        replay_entry_bytes: None,
                        long_context_warning: false,
                        returned_reasoning_items: 0,
                        replayed_reasoning_items: 0,
                        replay_store_outcome: None,
                        token_count_source: None,
                        stop_reason: None,
                        truncation_reason: None,
                        diagnostic_flags: Vec::new(),
                        tool_call_count: 0,
                        structured_output: false,
                        requested_max_tokens: None,
                        effective_max_output_tokens: None,
                        budget_expanded: false,
                        budget_skipped_small_request: false,
                        budget_clamped: false,
                        budget_cancelled_for_context: false,
                        upstream_status: None,
                        error_category: Some("invalid_request"),
                    });
                return anthropic_error(StatusCode::BAD_REQUEST, "invalid_request_error", &message);
            }
        }
    };

    let continuation_status = replay.as_ref().map(|r| r.status).unwrap_or("n/a");
    let cache_miss_reason = replay.as_ref().and_then(|r| r.diagnostic_miss_reason);
    let replay_reset_reason = replay.as_ref().and_then(|r| r.replay_reset_reason);
    let system_update_count = replay.as_ref().map_or(0, |r| r.system_update_count);
    let system_update_bytes = replay.as_ref().map_or(0, |r| r.system_update_bytes);
    let replay_entry_bytes = replay.as_ref().and_then(|r| r.replay_entry_bytes);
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
    let header_deadline = match hard_deadline {
        Some(dl) => (tokio::time::Instant::now() + timeout).min(dl),
        None => tokio::time::Instant::now() + timeout,
    };
    let upstream = match tokio::time::timeout_at(header_deadline, send).await {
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
                    replay_reset_reason,
                    system_update_count,
                    system_update_bytes,
                    replay_input_estimated_tokens: build_meta.estimated_input_tokens,
                    replay_entry_bytes,
                    long_context_warning: build_meta.long_context_warning,
                    returned_reasoning_items: 0,
                    replayed_reasoning_items: replayed_items,
                    replay_store_outcome: None,
                    token_count_source: None,
                    stop_reason: None,
                    truncation_reason: None,
                    diagnostic_flags: Vec::new(),
                    tool_call_count: 0,
                    structured_output: build_meta.structured_output,
                    requested_max_tokens: build_meta.requested_max_tokens,
                    effective_max_output_tokens: build_meta.effective_max_output_tokens,
                    budget_expanded: build_meta.budget_expanded,
                    budget_skipped_small_request: build_meta.budget_skipped_small_request,
                    budget_clamped: build_meta.budget_clamped,
                    budget_cancelled_for_context: build_meta.budget_cancelled_for_context,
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
                    replay_reset_reason,
                    system_update_count,
                    system_update_bytes,
                    replay_input_estimated_tokens: build_meta.estimated_input_tokens,
                    replay_entry_bytes,
                    long_context_warning: build_meta.long_context_warning,
                    returned_reasoning_items: 0,
                    replayed_reasoning_items: replayed_items,
                    replay_store_outcome: None,
                    token_count_source: None,
                    stop_reason: None,
                    truncation_reason: None,
                    diagnostic_flags: Vec::new(),
                    tool_call_count: 0,
                    structured_output: build_meta.structured_output,
                    requested_max_tokens: build_meta.requested_max_tokens,
                    effective_max_output_tokens: build_meta.effective_max_output_tokens,
                    budget_expanded: build_meta.budget_expanded,
                    budget_skipped_small_request: build_meta.budget_skipped_small_request,
                    budget_clamped: build_meta.budget_clamped,
                    budget_cancelled_for_context: build_meta.budget_cancelled_for_context,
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
        let bytes = read_response_bytes_limited_with_deadline(
            upstream,
            MAX_UPSTREAM_RESPONSE_BYTES,
            timeout,
            hard_deadline,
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
                replay_reset_reason,
                system_update_count,
                system_update_bytes,
                replay_input_estimated_tokens: build_meta.estimated_input_tokens,
                replay_entry_bytes,
                long_context_warning: build_meta.long_context_warning,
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
                requested_max_tokens: build_meta.requested_max_tokens,
                effective_max_output_tokens: build_meta.effective_max_output_tokens,
                budget_expanded: build_meta.budget_expanded,
                budget_skipped_small_request: build_meta.budget_skipped_small_request,
                budget_clamped: build_meta.budget_clamped,
                budget_cancelled_for_context: build_meta.budget_cancelled_for_context,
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
        let bytes = match read_response_bytes_limited_with_deadline(
            upstream,
            MAX_UPSTREAM_RESPONSE_BYTES,
            timeout,
            hard_deadline,
        )
        .await
        {
            Ok(bytes) => bytes,
            Err(err) => {
                let (http_status, category) = match &err {
                    ReadResponseError::Timeout(_) => (StatusCode::GATEWAY_TIMEOUT, "timeout"),
                    ReadResponseError::BodyTooLarge(_) => {
                        (StatusCode::BAD_GATEWAY, "malformed_response")
                    }
                    ReadResponseError::Transport(_) => (StatusCode::BAD_GATEWAY, "transport"),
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
                        endpoint_kind: "messages",
                        streaming: false,
                        usage: OpenAiUsageMetrics::default(),
                        total_ms: started.elapsed().as_millis() as u64,
                        first_event_ms: Some(headers_ms),
                        first_text_ms: None,
                        continuation_status,
                        cache_hit: continuation_status == "replayed",
                        cache_miss_reason,
                        replay_reset_reason,
                        system_update_count,
                        system_update_bytes,
                        replay_input_estimated_tokens: build_meta.estimated_input_tokens,
                        replay_entry_bytes,
                        long_context_warning: build_meta.long_context_warning,
                        returned_reasoning_items: 0,
                        replayed_reasoning_items: replayed_items,
                        replay_store_outcome: None,
                        token_count_source: None,
                        stop_reason: None,
                        truncation_reason: None,
                        diagnostic_flags: Vec::new(),
                        tool_call_count: 0,
                        structured_output: build_meta.structured_output,
                        requested_max_tokens: build_meta.requested_max_tokens,
                        effective_max_output_tokens: build_meta.effective_max_output_tokens,
                        budget_expanded: build_meta.budget_expanded,
                        budget_skipped_small_request: build_meta.budget_skipped_small_request,
                        budget_clamped: build_meta.budget_clamped,
                        budget_cancelled_for_context: build_meta.budget_cancelled_for_context,
                        upstream_status: Some(status.as_u16()),
                        error_category: Some(category),
                    });
                return anthropic_error(http_status, "api_error", err.message());
            }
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
                        replay_reset_reason,
                        system_update_count,
                        system_update_bytes,
                        replay_input_estimated_tokens: build_meta.estimated_input_tokens,
                        replay_entry_bytes,
                        long_context_warning: build_meta.long_context_warning,
                        returned_reasoning_items: 0,
                        replayed_reasoning_items: replayed_items,
                        replay_store_outcome: None,
                        token_count_source: None,
                        stop_reason: None,
                        truncation_reason: None,
                        diagnostic_flags: Vec::new(),
                        tool_call_count: 0,
                        structured_output: build_meta.structured_output,
                        requested_max_tokens: build_meta.requested_max_tokens,
                        effective_max_output_tokens: build_meta.effective_max_output_tokens,
                        budget_expanded: build_meta.budget_expanded,
                        budget_skipped_small_request: build_meta.budget_skipped_small_request,
                        budget_clamped: build_meta.budget_clamped,
                        budget_cancelled_for_context: build_meta.budget_cancelled_for_context,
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
                        replay_reset_reason,
                        system_update_count,
                        system_update_bytes,
                        replay_input_estimated_tokens: build_meta.estimated_input_tokens,
                        replay_entry_bytes,
                        long_context_warning: build_meta.long_context_warning,
                        returned_reasoning_items: detail.returned_reasoning_items,
                        replayed_reasoning_items: replayed_items,
                        replay_store_outcome: store_outcome,
                        token_count_source: None,
                        stop_reason,
                        truncation_reason: detail.truncation_reason,
                        diagnostic_flags: flags,
                        tool_call_count: detail.tool_call_count,
                        structured_output: build_meta.structured_output,
                        requested_max_tokens: build_meta.requested_max_tokens,
                        effective_max_output_tokens: build_meta.effective_max_output_tokens,
                        budget_expanded: build_meta.budget_expanded,
                        budget_skipped_small_request: build_meta.budget_skipped_small_request,
                        budget_clamped: build_meta.budget_clamped,
                        budget_cancelled_for_context: build_meta.budget_cancelled_for_context,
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
                        replay_reset_reason,
                        system_update_count,
                        system_update_bytes,
                        replay_input_estimated_tokens: build_meta.estimated_input_tokens,
                        replay_entry_bytes,
                        long_context_warning: build_meta.long_context_warning,
                        returned_reasoning_items: 0,
                        replayed_reasoning_items: replayed_items,
                        replay_store_outcome: None,
                        token_count_source: None,
                        stop_reason: None,
                        truncation_reason: None,
                        diagnostic_flags: Vec::new(),
                        tool_call_count: 0,
                        structured_output: build_meta.structured_output,
                        requested_max_tokens: build_meta.requested_max_tokens,
                        effective_max_output_tokens: build_meta.effective_max_output_tokens,
                        budget_expanded: build_meta.budget_expanded,
                        budget_skipped_small_request: build_meta.budget_skipped_small_request,
                        budget_clamped: build_meta.budget_clamped,
                        budget_cancelled_for_context: build_meta.budget_cancelled_for_context,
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
        replay_reset_reason,
        system_update_count,
        system_update_bytes,
        replay_entry_bytes,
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
        let mut response = Sse::new(build_anthropic_sse_stream_with_deadline(
            upstream,
            timeout,
            hard_deadline,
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
        let mut response = Sse::new(build_anthropic_sse_stream_with_deadline(
            upstream,
            timeout,
            hard_deadline,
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
    replay_reset_reason: Option<&'static str>,
    system_update_count: usize,
    system_update_bytes: usize,
    replay_entry_bytes: Option<usize>,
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
                replay_reset_reason: self.replay_reset_reason,
                system_update_count: self.system_update_count,
                system_update_bytes: self.system_update_bytes,
                replay_input_estimated_tokens: self.build_meta.estimated_input_tokens,
                replay_entry_bytes: self.replay_entry_bytes,
                long_context_warning: self.build_meta.long_context_warning,
                returned_reasoning_items,
                replayed_reasoning_items: self.replayed_reasoning_items,
                replay_store_outcome: store_outcome,
                token_count_source: None,
                stop_reason,
                truncation_reason,
                diagnostic_flags: flags,
                tool_call_count,
                structured_output: self.build_meta.structured_output,
                requested_max_tokens: self.build_meta.requested_max_tokens,
                effective_max_output_tokens: self.build_meta.effective_max_output_tokens,
                budget_expanded: self.build_meta.budget_expanded,
                budget_skipped_small_request: self.build_meta.budget_skipped_small_request,
                budget_clamped: self.build_meta.budget_clamped,
                budget_cancelled_for_context: self.build_meta.budget_cancelled_for_context,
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

    fn process_frame_lazy(&mut self, frame: &SseFrame) -> Result<Vec<Event>, String> {
        match self {
            Self::Chat(t) => t.process_frame_lazy(frame),
            Self::Responses(t) => t.process_frame_lazy(frame),
        }
    }

    fn finish_eof_lazy(&mut self) -> Result<Vec<Event>, String> {
        match self {
            Self::Chat(t) => t.finish_eof_lazy(),
            Self::Responses(t) => t.finish_eof(),
        }
    }

    fn next_pending_event(&mut self) -> Result<Option<Event>, String> {
        match self {
            Self::Chat(t) => t.next_pending_event(),
            Self::Responses(t) => t.next_pending_event(),
        }
    }

    fn has_pending_events(&self) -> bool {
        match self {
            Self::Chat(t) => t.has_pending_events(),
            Self::Responses(t) => t.has_pending_events(),
        }
    }
}

struct OpenAiSseDriver<S> {
    upstream: S,
    idle_timeout: Duration,
    idle_deadline: std::pin::Pin<Box<tokio::time::Sleep>>,
    hard_deadline_sleep: Option<std::pin::Pin<Box<tokio::time::Sleep>>>,
    ping_interval: Duration,
    last_downstream_emit: Instant,
    decoder: SseFrameDecoder,
    translator: StreamTranslator,
    queue: VecDeque<Event>,
    done: bool,
    errored: bool,
    downstream_completed: bool,
    diag: StreamDiagnosticContext,
}

impl<S> Drop for OpenAiSseDriver<S> {
    fn drop(&mut self) {
        if !self.diag.recorded {
            let category = if self.downstream_completed {
                None
            } else {
                Some("cancelled")
            };
            self.diag.flush(&self.translator, category);
        }
    }
}

fn build_anthropic_sse_stream_with_deadline(
    upstream: reqwest::Response,
    idle_timeout: Duration,
    hard_deadline: Option<tokio::time::Instant>,
    initial_events: Vec<Event>,
    translator: StreamTranslator,
    diag: StreamDiagnosticContext,
) -> impl Stream<Item = Result<Event, Infallible>> + Send + 'static {
    build_anthropic_sse_stream_from_bytes_with_deadline(
        upstream.bytes_stream(),
        idle_timeout,
        hard_deadline,
        SSE_PING_INTERVAL,
        initial_events,
        translator,
        diag,
    )
}

#[cfg_attr(not(test), allow(dead_code))]
fn build_anthropic_sse_stream_from_bytes<S, E>(
    upstream_bytes: S,
    idle_timeout: Duration,
    ping_interval: Duration,
    initial_events: Vec<Event>,
    translator: StreamTranslator,
    diag: StreamDiagnosticContext,
) -> impl Stream<Item = Result<Event, Infallible>> + Send + 'static
where
    S: Stream<Item = Result<axum::body::Bytes, E>> + Send + 'static,
    E: std::fmt::Display + Send + 'static,
{
    build_anthropic_sse_stream_from_bytes_with_deadline(
        upstream_bytes,
        idle_timeout,
        None,
        ping_interval,
        initial_events,
        translator,
        diag,
    )
}

fn build_anthropic_sse_stream_from_bytes_with_deadline<S, E>(
    upstream_bytes: S,
    idle_timeout: Duration,
    hard_deadline: Option<tokio::time::Instant>,
    ping_interval: Duration,
    initial_events: Vec<Event>,
    translator: StreamTranslator,
    diag: StreamDiagnosticContext,
) -> impl Stream<Item = Result<Event, Infallible>> + Send + 'static
where
    S: Stream<Item = Result<axum::body::Bytes, E>> + Send + 'static,
    E: std::fmt::Display + Send + 'static,
{
    let now = tokio::time::Instant::now();
    let driver = OpenAiSseDriver {
        upstream: Box::pin(upstream_bytes),
        idle_timeout,
        idle_deadline: Box::pin(tokio::time::sleep_until(now + idle_timeout)),
        hard_deadline_sleep: hard_deadline.map(|dl| Box::pin(tokio::time::sleep_until(dl))),
        ping_interval,
        last_downstream_emit: Instant::now(),
        decoder: SseFrameDecoder::default(),
        translator,
        queue: initial_events.into_iter().collect(),
        done: false,
        errored: false,
        downstream_completed: false,
        diag,
    };

    stream::unfold(driver, |mut driver| async move {
        loop {
            if let Some(event) = driver.queue.pop_front() {
                driver.last_downstream_emit = Instant::now();
                if driver.done
                    && !driver.errored
                    && driver.queue.is_empty()
                    && !driver.translator.has_pending_events()
                {
                    driver.downstream_completed = true;
                    driver.diag.flush(&driver.translator, None);
                }
                return Some((Ok(event), driver));
            }
            match driver.translator.next_pending_event() {
                Ok(Some(event)) => {
                    driver.last_downstream_emit = Instant::now();
                    if driver.done
                        && !driver.errored
                        && driver.queue.is_empty()
                        && !driver.translator.has_pending_events()
                    {
                        driver.downstream_completed = true;
                        driver.diag.flush(&driver.translator, None);
                    }
                    return Some((Ok(event), driver));
                }
                Ok(None) => {}
                Err(message) => {
                    driver.errored = true;
                    driver.decoder.clear();
                    driver.diag.flush(&driver.translator, Some("stream_error"));
                    driver.done = true;
                    driver.last_downstream_emit = Instant::now();
                    return Some((Ok(anthropic_stream_error_event("api_error", &message)), driver));
                }
            }
            if driver.done {
                if !driver.errored && !driver.diag.recorded {
                    driver.downstream_completed = true;
                    driver.diag.flush(&driver.translator, None);
                }
                return None;
            }
            // Emit periodic Anthropic ping during long silent buffering (e.g. reasoning or
            // large tool argument deltas) WITHOUT resetting `idle_deadline` or `hard_deadline_sleep`.
            if !driver.ping_interval.is_zero()
                && driver.last_downstream_emit.elapsed() >= driver.ping_interval
            {
                driver.last_downstream_emit = Instant::now();
                return Some((Ok(anthropic_ping_event()), driver));
            }
            let ping_wait = if driver.ping_interval.is_zero() {
                Duration::from_secs(24 * 60 * 60)
            } else {
                driver
                    .ping_interval
                    .saturating_sub(driver.last_downstream_emit.elapsed())
            };
            let ping_sleep = tokio::time::sleep(ping_wait);
            tokio::pin!(ping_sleep);

            enum Step<B, E> {
                HardDeadlineTimedOut,
                IdleTimedOut,
                Upstream(Option<Result<B, E>>),
                PingDue,
            }

            let step = tokio::select! {
                biased;
                _ = async {
                    if let Some(sleep) = driver.hard_deadline_sleep.as_mut() {
                        sleep.await;
                    } else {
                        std::future::pending::<()>().await;
                    }
                } => Step::HardDeadlineTimedOut,
                _ = &mut driver.idle_deadline => Step::IdleTimedOut,
                item = driver.upstream.next() => Step::Upstream(item),
                _ = &mut ping_sleep, if !driver.ping_interval.is_zero() => Step::PingDue,
            };

            match step {
                Step::HardDeadlineTimedOut => {
                    driver.errored = true;
                    driver.decoder.clear();
                    driver.diag.flush(&driver.translator, Some("timeout"));
                    driver.queue.push_back(anthropic_stream_error_event(
                        "api_error",
                        "Upstream stream exceeded overall deadline",
                    ));
                    driver.done = true;
                }
                Step::IdleTimedOut => {
                    driver.errored = true;
                    driver.decoder.clear();
                    driver.diag.flush(&driver.translator, Some("timeout"));
                    driver.queue.push_back(anthropic_stream_error_event(
                        "api_error",
                        "Upstream stream transport failed: Upstream stream idle timeout",
                    ));
                    driver.done = true;
                }
                Step::PingDue => {
                    driver.last_downstream_emit = Instant::now();
                    return Some((Ok(anthropic_ping_event()), driver));
                }
                Step::Upstream(Some(Ok(bytes))) => {
                    // Only actual upstream bytes reset the upstream idle timeout
                    // (and NEVER reset `hard_deadline_sleep`).
                    driver
                        .idle_deadline
                        .as_mut()
                        .reset(tokio::time::Instant::now() + driver.idle_timeout);
                    match driver.decoder.push_bytes(&bytes) {
                        Ok(frames) => {
                            for frame in frames {
                                match driver.translator.process_frame_lazy(&frame) {
                                    Ok(events) => {
                                        driver.queue.extend(events);
                                        if driver.translator.finished() {
                                            driver.done = true;
                                            break;
                                        }
                                    }
                                    Err(message) => {
                                        driver.errored = true;
                                        driver.decoder.clear();
                                        driver
                                            .diag
                                            .flush(&driver.translator, Some("stream_error"));
                                        driver.queue.push_back(anthropic_stream_error_event(
                                            "api_error",
                                            &message,
                                        ));
                                        driver.done = true;
                                        break;
                                    }
                                }
                            }
                        }
                        Err(message) => {
                            driver.errored = true;
                            driver.decoder.clear();
                            driver
                                .diag
                                .flush(&driver.translator, Some("malformed_response"));
                            driver
                                .queue
                                .push_back(anthropic_stream_error_event("api_error", &message));
                            driver.done = true;
                        }
                    }
                }
                Step::Upstream(Some(Err(err))) => {
                    driver.errored = true;
                    driver.decoder.clear();
                    driver.diag.flush(&driver.translator, Some("transport"));
                    driver.queue.push_back(anthropic_stream_error_event(
                        "api_error",
                        &format!("Upstream stream transport failed: {err}"),
                    ));
                    driver.done = true;
                }
                Step::Upstream(None) => {
                    driver.done = true;
                    match driver.decoder.finish() {
                        Ok(frames) => {
                            let mut failed = false;
                            for frame in frames {
                                match driver.translator.process_frame_lazy(&frame) {
                                    Ok(events) => {
                                        driver.queue.extend(events);
                                        if driver.translator.finished() {
                                            break;
                                        }
                                    }
                                    Err(message) => {
                                        driver.errored = true;
                                        driver
                                            .diag
                                            .flush(&driver.translator, Some("stream_error"));
                                        driver.queue.push_back(anthropic_stream_error_event(
                                            "api_error",
                                            &message,
                                        ));
                                        failed = true;
                                        break;
                                    }
                                }
                            }
                            if !failed && !driver.translator.finished() {
                                match driver.translator.finish_eof_lazy() {
                                    Ok(events) => {
                                        driver.queue.extend(events);
                                    }
                                    Err(message) => {
                                        driver.errored = true;
                                        driver
                                            .diag
                                            .flush(&driver.translator, Some("premature_eof"));
                                        driver.queue.push_back(anthropic_stream_error_event(
                                            "api_error",
                                            &message,
                                        ));
                                    }
                                }
                            }
                        }
                        Err(message) => {
                            driver.errored = true;
                            driver
                                .diag
                                .flush(&driver.translator, Some("malformed_response"));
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

const DEEP_PROBE_BASE_CHECK_TIMEOUT: Duration = Duration::from_secs(45);
const DEEP_PROBE_HIGH_EFFORT_CHECK_TIMEOUT: Duration = Duration::from_secs(90);
const DEEP_PROBE_TOTAL_TIMEOUT_STANDARD: Duration = Duration::from_secs(150);
const DEEP_PROBE_TOTAL_TIMEOUT_DEEP_EFFORT: Duration = Duration::from_secs(240);

#[derive(Clone, Copy, Debug)]
pub(super) struct DeepProbeTimeouts {
    pub(super) base_check: Duration,
    pub(super) high_effort_check: Duration,
    pub(super) count_tokens: Duration,
    pub(super) total_standard: Duration,
    pub(super) total_deep_effort: Duration,
}

impl Default for DeepProbeTimeouts {
    fn default() -> Self {
        Self {
            base_check: DEEP_PROBE_BASE_CHECK_TIMEOUT,
            high_effort_check: DEEP_PROBE_HIGH_EFFORT_CHECK_TIMEOUT,
            count_tokens: COUNT_TOKENS_TIMEOUT,
            total_standard: DEEP_PROBE_TOTAL_TIMEOUT_STANDARD,
            total_deep_effort: DEEP_PROBE_TOTAL_TIMEOUT_DEEP_EFFORT,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ProbeCheckStatus {
    Passed,
    Degraded,
    Failed,
    Timeout,
    Skipped,
    Unverified,
}

impl ProbeCheckStatus {
    fn as_str(self) -> &'static str {
        match self {
            Self::Passed => "passed",
            Self::Degraded => "degraded",
            Self::Failed => "failed",
            Self::Timeout => "timeout",
            Self::Skipped => "skipped",
            Self::Unverified => "unverified",
        }
    }
}

fn generate_probe_challenge(prefix: &str) -> String {
    let raw = Uuid::new_v4().simple().to_string();
    format!("{prefix}_{}", raw[..8].to_ascii_uppercase())
}

/// Strictly validates an upstream probe reply against a dynamic per-check challenge.
///
/// Only trims surrounding whitespace, at most one matching quote/backtick wrapper,
/// and at most one trailing period; rejects negations, partial substrings, and
/// unrelated extra text.
fn matches_exact_probe_challenge(actual: &str, expected: &str) -> bool {
    let mut s = actual.trim();
    if s.is_empty() {
        return false;
    }
    if (s.starts_with('`') && s.ends_with('`') && s.len() >= 2)
        || (s.starts_with('"') && s.ends_with('"') && s.len() >= 2)
        || (s.starts_with('\'') && s.ends_with('\'') && s.len() >= 2)
    {
        s = s[1..s.len() - 1].trim();
    }
    if let Some(without_dot) = s.strip_suffix('.') {
        s = without_dot.trim();
    }
    s.eq_ignore_ascii_case(expected)
}

fn model_verification_status_for_match(model_match: &str) -> &'static str {
    match model_match {
        "exact" => "reported_match",
        "snapshot_or_alias" => "reported_snapshot_or_alias",
        "unreported" => "unverified",
        _ => "mismatch",
    }
}

struct ParsedAnthropicSseProbe {
    ok: bool,
    event_count: usize,
    saw_message_start: bool,
    saw_content_block_start: bool,
    saw_text_delta: bool,
    saw_content_block_stop: bool,
    saw_message_delta: bool,
    saw_message_stop: bool,
    saw_error: bool,
    order_valid: bool,
    all_blocks_closed: bool,
    text: String,
    response_model: Option<String>,
    stop_reason: Option<String>,
    error_detail: Option<String>,
}

fn parse_and_validate_anthropic_sse_probe(bytes: &[u8]) -> ParsedAnthropicSseProbe {
    let mut out = ParsedAnthropicSseProbe {
        ok: false,
        event_count: 0,
        saw_message_start: false,
        saw_content_block_start: false,
        saw_text_delta: false,
        saw_content_block_stop: false,
        saw_message_delta: false,
        saw_message_stop: false,
        saw_error: false,
        order_valid: true,
        all_blocks_closed: false,
        text: String::new(),
        response_model: None,
        stop_reason: None,
        error_detail: None,
    };

    let mut decoder = SseFrameDecoder::default();
    let mut frames = match decoder.push_bytes(bytes) {
        Ok(f) => f,
        Err(err) => {
            out.order_valid = false;
            out.error_detail = Some(err);
            return out;
        }
    };
    match decoder.finish() {
        Ok(tail) => frames.extend(tail),
        Err(err) => {
            out.order_valid = false;
            out.error_detail = Some(err);
            return out;
        }
    }

    let mut open_blocks: std::collections::HashSet<u64> = std::collections::HashSet::new();
    for frame in frames {
        let payload = frame.data.trim();
        if payload.is_empty() {
            continue;
        }
        let Ok(val) = serde_json::from_str::<Value>(payload) else {
            out.order_valid = false;
            out.error_detail = Some("SSE frame data is not valid JSON".to_string());
            return out;
        };
        let Some(body_type) = val.get("type").and_then(Value::as_str) else {
            out.order_valid = false;
            out.error_detail = Some("SSE event JSON is missing 'type'".to_string());
            return out;
        };
        if let Some(ev_name) = frame.event.as_deref() {
            if ev_name != body_type {
                out.order_valid = false;
                out.error_detail = Some(format!(
                    "SSE event header '{ev_name}' disagrees with payload type '{body_type}'"
                ));
                return out;
            }
        }
        if body_type == "ping" {
            continue;
        }
        out.event_count += 1;
        if out.saw_message_stop {
            out.order_valid = false;
            out.error_detail = Some("Received SSE event after message_stop".to_string());
            return out;
        }

        match body_type {
            "message_start" => {
                if out.saw_message_start || out.event_count != 1 {
                    out.order_valid = false;
                    out.error_detail = Some("message_start must be the first event".to_string());
                    return out;
                }
                out.saw_message_start = true;
                out.response_model = val
                    .pointer("/message/model")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
            }
            "content_block_start" => {
                if !out.saw_message_start || out.saw_message_delta {
                    out.order_valid = false;
                    out.error_detail = Some("content_block_start out of order".to_string());
                    return out;
                }
                let Some(idx) = val.get("index").and_then(Value::as_u64) else {
                    out.order_valid = false;
                    out.error_detail = Some("content_block_start missing integer index".to_string());
                    return out;
                };
                if !open_blocks.insert(idx) {
                    out.order_valid = false;
                    out.error_detail = Some("Duplicate open content_block_start index".to_string());
                    return out;
                }
                out.saw_content_block_start = true;
            }
            "content_block_delta" => {
                let Some(idx) = val.get("index").and_then(Value::as_u64) else {
                    out.order_valid = false;
                    out.error_detail = Some("content_block_delta missing integer index".to_string());
                    return out;
                };
                if !open_blocks.contains(&idx) {
                    out.order_valid = false;
                    out.error_detail = Some("content_block_delta for unopened block".to_string());
                    return out;
                }
                if val.pointer("/delta/type").and_then(Value::as_str) == Some("text_delta") {
                    if let Some(txt) = val.pointer("/delta/text").and_then(Value::as_str) {
                        if !txt.is_empty() {
                            out.saw_text_delta = true;
                            out.text.push_str(txt);
                        }
                    }
                }
            }
            "content_block_stop" => {
                let Some(idx) = val.get("index").and_then(Value::as_u64) else {
                    out.order_valid = false;
                    out.error_detail = Some("content_block_stop missing integer index".to_string());
                    return out;
                };
                if !open_blocks.remove(&idx) {
                    out.order_valid = false;
                    out.error_detail = Some("content_block_stop without matching start".to_string());
                    return out;
                }
                out.saw_content_block_stop = true;
            }
            "message_delta" => {
                if !out.saw_message_start || !open_blocks.is_empty() {
                    out.order_valid = false;
                    out.error_detail = Some("message_delta arrived before closing content blocks".to_string());
                    return out;
                }
                out.saw_message_delta = true;
                out.stop_reason = val
                    .pointer("/delta/stop_reason")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
            }
            "message_stop" => {
                if !out.saw_message_delta || !open_blocks.is_empty() {
                    out.order_valid = false;
                    out.error_detail = Some("message_stop arrived without message_delta or open blocks".to_string());
                    return out;
                }
                out.saw_message_stop = true;
            }
            "error" => {
                out.saw_error = true;
                out.error_detail = val
                    .pointer("/error/message")
                    .and_then(Value::as_str)
                    .map(sanitize_error_text);
            }
            _ => {}
        }
    }

    out.all_blocks_closed = open_blocks.is_empty();
    out.ok = out.order_valid
        && out.all_blocks_closed
        && out.saw_message_start
        && out.saw_content_block_start
        && out.saw_text_delta
        && out.saw_content_block_stop
        && out.saw_message_delta
        && out.saw_message_stop
        && !out.saw_error;
    out
}

fn clone_probe_profile(
    profile: &ProviderProfile,
    override_effort: Option<Option<&str>>,
) -> ProviderProfile {
    let mut cloned = profile.clone();
    // Never allow global expand_reasoning_budget to unexpectedly inflate probe requests.
    let mut opts = cloned
        .openai_options
        .as_deref()
        .cloned()
        .unwrap_or_default();
    opts.expand_reasoning_budget = false;
    cloned.openai_options = Some(Arc::new(opts));
    if let Some(effort_opt) = override_effort {
        cloned.default_reasoning_effort = None;
        cloned.reasoning_effort = effort_opt.map(str::to_owned);
    }
    cloned
}

fn probe_budget_for_effort(effort: Option<&str>) -> u64 {
    match effort {
        Some("max") => 4_096,
        Some("xhigh") => 2_048,
        Some("high") => 1_024,
        Some("medium") => 512,
        Some("low") | None => 256,
        _ => 512,
    }
}

fn extract_anthropic_text(val: Option<&Value>) -> String {
    val.and_then(|v| v["content"].as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|b| (b["type"] == "text").then(|| b["text"].as_str()).flatten())
                .collect::<Vec<_>>()
                .join("")
        })
        .unwrap_or_default()
}

fn latest_isolated_diag_record(
    diag: &Arc<RwLock<OpenAiDiagnosticsStore>>,
) -> Option<OpenAiDiagnosticRecord> {
    diag.read()
        .unwrap_or_else(|e| e.into_inner())
        .recent
        .back()
        .cloned()
}

fn classify_probe_failure_reason(
    http_status: StatusCode,
    body_val: Option<&Value>,
    diag_record: Option<&OpenAiDiagnosticRecord>,
) -> Option<&'static str> {
    if http_status == StatusCode::GATEWAY_TIMEOUT {
        return Some("timeout");
    }
    if !http_status.is_success() {
        let err_msg = body_val
            .and_then(|v| v.pointer("/error/message").and_then(Value::as_str))
            .unwrap_or("")
            .to_ascii_lowercase();
        if err_msg.contains("effort")
            || err_msg.contains("unsupported_value")
            || err_msg.contains("reasoning")
        {
            return Some("effort_unsupported");
        }
        return Some("upstream_http_error");
    }
    if let Some(rec) = diag_record {
        if rec
            .diagnostic_flags
            .contains(&"reasoning_exhausted_budget")
        {
            return Some("reasoning_exhausted_budget");
        }
    }
    if body_val
        .and_then(|v| v["stop_reason"].as_str())
        == Some("max_tokens")
    {
        return Some("max_tokens_budget_exhausted");
    }
    None
}

/// Runs a synthetic, isolated deep compatibility check across the full Claude Messages
/// -> OpenAI adapter pipeline (JSON, SSE, token counting, Structured Outputs, tool call,
/// tool continuation, encrypted reasoning replay, and selected reasoning effort) without
/// modifying the active profile, persisted config, or production continuation cache.
pub(super) async fn run_deep_compatibility_probe(
    profile: &ProviderProfile,
    state: &AppState,
) -> Value {
    run_deep_compatibility_probe_with_timeouts(profile, state, DeepProbeTimeouts::default()).await
}

pub(super) async fn run_deep_compatibility_probe_with_timeouts(
    profile: &ProviderProfile,
    state: &AppState,
    timeouts: DeepProbeTimeouts,
) -> Value {
    let started = Instant::now();
    let started_tokio = tokio::time::Instant::now();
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
            "configured_model": profile.model,
            "upstream_reported_model": Value::Null,
            "model_match": "unreported",
            "model_verification_status": "unverified",
            "transport": profile.transport_name(),
            "error": {
                "stage": "auth",
                "message": "OpenAI provider credential is unavailable"
            }
        });
    };

    let isolated_cache: Arc<RwLock<ResponsesContinuationCache>> = Default::default();
    let probe_session = format!("deep-probe-{}", Uuid::new_v4().simple());
    let caps = profile.openai_capabilities();
    let is_responses = profile.creation_path == "responses";
    let selected_effort = profile.effective_openai_effort().map(str::to_owned);
    let selected_effort_label = selected_effort.as_deref().unwrap_or("default").to_owned();

    // Use the lowest model-supported reasoning effort for baseline protocol checks 1..=7
    // so running deep-test under high/xhigh/max does not multiply latency or cost.
    let base_effort: Option<&str> = if caps.supports_effort("low", is_responses) {
        Some("low")
    } else {
        None
    };
    let base_effort_label = base_effort.unwrap_or("default");
    let base_profile = clone_probe_profile(profile, Some(base_effort));
    let effort_profile = clone_probe_profile(profile, None);

    let total_timeout = if matches!(selected_effort.as_deref(), Some("xhigh" | "max")) {
        timeouts.total_deep_effort
    } else {
        timeouts.total_standard
    };
    let overall_deadline = started_tokio + total_timeout;
    let next_check_deadline = |per_check: Duration| -> Option<tokio::time::Instant> {
        let now = tokio::time::Instant::now();
        if now >= overall_deadline {
            None
        } else {
            Some((now + per_check).min(overall_deadline))
        }
    };

    let mut checks = Vec::new();
    let mut passed = 0usize;
    let mut degraded = 0usize;
    let mut failed = 0usize;
    let mut timeout_count = 0usize;
    let mut skipped = 0usize;
    let mut unverified = 0usize;

    let mut reported_models: Vec<Option<String>> = Vec::new();
    let mut observed_model_matches: Vec<&'static str> = Vec::new();

    let mut record_check =
        |name: &str, status: ProbeCheckStatus, detail: Value, elapsed_ms: u128| {
            match status {
                ProbeCheckStatus::Passed => passed += 1,
                ProbeCheckStatus::Degraded => degraded += 1,
                ProbeCheckStatus::Failed => failed += 1,
                ProbeCheckStatus::Timeout => timeout_count += 1,
                ProbeCheckStatus::Skipped => skipped += 1,
                ProbeCheckStatus::Unverified => unverified += 1,
            }
            checks.push(json!({
                "check": name,
                "status": status.as_str(),
                "latency_ms": elapsed_ms,
                "detail": detail
            }));
        };

    // 1. Non-streaming Claude Messages JSON translation (strict dynamic challenge)
    let c1_start = Instant::now();
    let c1_challenge = generate_probe_challenge("READY");
    let json_req = json!({
        "model": "claude-probe",
        "max_tokens": 256,
        "messages": [{
            "role": "user",
            "content": format!("Reply with ONLY the exact token {c1_challenge} and nothing else.")
        }]
    });
    if let Some(deadline) = next_check_deadline(timeouts.base_check) {
        let c1_diag: Arc<RwLock<OpenAiDiagnosticsStore>> = Default::default();
        let per_budget = deadline.saturating_duration_since(tokio::time::Instant::now());
        let call_fut = async {
            let r1 = handle_create_message_with_deadline(
                &base_profile,
                key,
                &json_req,
                None,
                None,
                isolated_cache.clone(),
                c1_diag.clone(),
                per_budget,
                Some(deadline),
            )
            .await;
            let status = r1.status();
            let bytes = axum::body::to_bytes(r1.into_body(), 1024 * 1024)
                .await
                .unwrap_or_default();
            (status, bytes)
        };
        let (r1_status, r1_bytes, outer_timed_out) =
            match tokio::time::timeout_at(deadline, call_fut).await {
                Ok((st, b)) => (st, b, false),
                Err(_) => (StatusCode::GATEWAY_TIMEOUT, axum::body::Bytes::new(), true),
            };
        let r1_val = serde_json::from_slice::<Value>(&r1_bytes).ok();
        let r1_diag = latest_isolated_diag_record(&c1_diag);
        let r1_text = extract_anthropic_text(r1_val.as_ref());
        let r1_trimmed = r1_text.trim();
        let r1_expected = matches_exact_probe_challenge(r1_trimmed, &c1_challenge);
        let r1_stop = r1_val
            .as_ref()
            .and_then(|v| v["stop_reason"].as_str())
            .map(str::to_owned);
        let r1_client_model = r1_val
            .as_ref()
            .and_then(|v| v["model"].as_str())
            .map(str::to_owned);
        // STRICTLY use raw upstream-reported model from this check's isolated diagnostic record.
        let r1_upstream_model = r1_diag.as_ref().and_then(|d| d.response_model.clone());
        let r1_match = classify_model_match(&profile.model, r1_upstream_model.as_deref());
        let r1_verif = model_verification_status_for_match(r1_match);
        let r1_timed_out = outer_timed_out
            || r1_status == StatusCode::GATEWAY_TIMEOUT
            || r1_diag
                .as_ref()
                .is_some_and(|d| d.error_category == Some("timeout"));
        let r1_failure =
            classify_probe_failure_reason(r1_status, r1_val.as_ref(), r1_diag.as_ref());
        let r1_functional_ok = !r1_timed_out
            && r1_status == StatusCode::OK
            && r1_val.as_ref().is_some_and(|v| v["type"] == "message")
            && r1_stop.as_deref() == Some("end_turn")
            && r1_expected;
        if !r1_timed_out && r1_status == StatusCode::OK {
            reported_models.push(r1_upstream_model.clone());
            observed_model_matches.push(r1_match);
        }
        let c1_status = if r1_timed_out {
            ProbeCheckStatus::Timeout
        } else if r1_match == "unexpected_substitution" || !r1_functional_ok {
            ProbeCheckStatus::Failed
        } else if r1_match == "unreported" {
            ProbeCheckStatus::Unverified
        } else {
            ProbeCheckStatus::Passed
        };
        record_check(
            "messages_json",
            c1_status,
            json!({
                "probe_effort": base_effort_label,
                "http_status": r1_status.as_u16(),
                "configured_model": profile.model,
                "upstream_reported_model": r1_upstream_model,
                "response_model": r1_upstream_model,
                "client_visible_model": r1_client_model,
                "model_match": r1_match,
                "model_verification_status": r1_verif,
                "functional_ok": r1_functional_ok,
                "has_text": !r1_trimmed.is_empty(),
                "matched_expected_output": r1_expected,
                "stop_reason": r1_stop,
                "reason": (c1_status == ProbeCheckStatus::Unverified).then_some(
                    "Protocol check succeeded functionally, but upstream did not report a model identifier"
                ),
                "failure_reason": match c1_status {
                    ProbeCheckStatus::Passed | ProbeCheckStatus::Unverified => None,
                    ProbeCheckStatus::Timeout => Some("timeout"),
                    _ if r1_match == "unexpected_substitution" => Some("model_mismatch"),
                    _ => r1_failure.or(Some("unexpected_content_or_stop_reason")),
                }
            }),
            c1_start.elapsed().as_millis(),
        );
    } else {
        record_check(
            "messages_json",
            ProbeCheckStatus::Skipped,
            json!({
                "skipped_due_to_timeout": true,
                "reason": "Not executed because overall deep probe deadline was reached"
            }),
            0,
        );
    }

    // 2. Streaming Claude Messages SSE (strict event parsing, ordering & dynamic challenge)
    let c2_start = Instant::now();
    let c2_challenge = generate_probe_challenge("STREAM_OK");
    let sse_req = json!({
        "model": "claude-probe",
        "max_tokens": 256,
        "stream": true,
        "messages": [{
            "role": "user",
            "content": format!("Reply with ONLY the exact token {c2_challenge} and nothing else.")
        }]
    });
    if let Some(deadline) = next_check_deadline(timeouts.base_check) {
        let c2_diag: Arc<RwLock<OpenAiDiagnosticsStore>> = Default::default();
        let per_budget = deadline.saturating_duration_since(tokio::time::Instant::now());
        let call_fut = async {
            let r2 = handle_create_message_with_deadline(
                &base_profile,
                key,
                &sse_req,
                None,
                None,
                isolated_cache.clone(),
                c2_diag.clone(),
                per_budget,
                Some(deadline),
            )
            .await;
            let status = r2.status();
            let bytes = axum::body::to_bytes(r2.into_body(), 1024 * 1024)
                .await
                .unwrap_or_default();
            (status, bytes)
        };
        let (r2_status, r2_bytes, outer_timed_out) =
            match tokio::time::timeout_at(deadline, call_fut).await {
                Ok((st, b)) => (st, b, false),
                Err(_) => (StatusCode::GATEWAY_TIMEOUT, axum::body::Bytes::new(), true),
            };
        let parsed = parse_and_validate_anthropic_sse_probe(&r2_bytes);
        let r2_diag = latest_isolated_diag_record(&c2_diag);
        // STRICTLY use raw upstream-reported model from this check's diagnostic record;
        // NEVER fall back to bridge-synthesized message_start.message.model.
        let r2_upstream_model = r2_diag.as_ref().and_then(|d| d.response_model.clone());
        let r2_client_model = parsed.response_model.clone();
        let r2_match = classify_model_match(&profile.model, r2_upstream_model.as_deref());
        let r2_verif = model_verification_status_for_match(r2_match);
        let r2_expected = matches_exact_probe_challenge(&parsed.text, &c2_challenge);
        let r2_timed_out = outer_timed_out
            || r2_status == StatusCode::GATEWAY_TIMEOUT
            || r2_diag
                .as_ref()
                .is_some_and(|d| d.error_category == Some("timeout"))
            || parsed.error_detail.as_deref().is_some_and(|msg| {
                let lower = msg.to_ascii_lowercase();
                lower.contains("timeout") || lower.contains("deadline")
            });
        let budget_exhausted = r2_diag
            .as_ref()
            .is_some_and(|d| d.diagnostic_flags.contains(&"reasoning_exhausted_budget"))
            || parsed.stop_reason.as_deref() == Some("max_tokens");
        let r2_functional_ok = !r2_timed_out
            && r2_status == StatusCode::OK
            && parsed.ok
            && parsed.stop_reason.as_deref() == Some("end_turn")
            && r2_expected;
        if !r2_timed_out && r2_status == StatusCode::OK && parsed.ok {
            reported_models.push(r2_upstream_model.clone());
            observed_model_matches.push(r2_match);
        }
        let c2_status = if r2_timed_out {
            ProbeCheckStatus::Timeout
        } else if r2_match == "unexpected_substitution" || !r2_functional_ok {
            ProbeCheckStatus::Failed
        } else if r2_match == "unreported" {
            ProbeCheckStatus::Unverified
        } else {
            ProbeCheckStatus::Passed
        };
        record_check(
            "messages_sse",
            c2_status,
            json!({
                "probe_effort": base_effort_label,
                "http_status": r2_status.as_u16(),
                "configured_model": profile.model,
                "upstream_reported_model": r2_upstream_model,
                "response_model": r2_upstream_model,
                "client_visible_model": r2_client_model,
                "model_match": r2_match,
                "model_verification_status": r2_verif,
                "functional_ok": r2_functional_ok,
                "event_count": parsed.event_count,
                "message_start": parsed.saw_message_start,
                "content_block_start": parsed.saw_content_block_start,
                "text_delta": parsed.saw_text_delta,
                "content_block_stop": parsed.saw_content_block_stop,
                "message_delta": parsed.saw_message_delta,
                "message_stop": parsed.saw_message_stop,
                "stream_error": parsed.saw_error,
                "order_valid": parsed.order_valid,
                "all_blocks_closed": parsed.all_blocks_closed,
                "stop_reason": parsed.stop_reason,
                "matched_expected_output": r2_expected,
                "parse_error": parsed.error_detail,
                "reason": (c2_status == ProbeCheckStatus::Unverified).then_some(
                    "SSE protocol check succeeded functionally, but upstream did not report a model identifier"
                ),
                "failure_reason": match c2_status {
                    ProbeCheckStatus::Passed | ProbeCheckStatus::Unverified => None,
                    ProbeCheckStatus::Timeout => Some("timeout"),
                    _ if r2_match == "unexpected_substitution" => Some("model_mismatch"),
                    _ if budget_exhausted => Some("reasoning_exhausted_budget"),
                    _ if !parsed.order_valid || !parsed.saw_message_stop => {
                        Some("incomplete_or_invalid_sse_sequence")
                    }
                    _ => Some("unexpected_sse_content"),
                }
            }),
            c2_start.elapsed().as_millis(),
        );
    } else {
        record_check(
            "messages_sse",
            ProbeCheckStatus::Skipped,
            json!({
                "skipped_due_to_timeout": true,
                "reason": "Not executed because overall deep probe deadline was reached"
            }),
            0,
        );
    }

    // 3. Token counting (strictly distinguish openai-native vs estimated-fallback vs Chat skipped)
    let c3_start = Instant::now();
    if let Some(deadline) = next_check_deadline(timeouts.count_tokens) {
        let c3_diag: Arc<RwLock<OpenAiDiagnosticsStore>> = Default::default();
        let per_budget = deadline.saturating_duration_since(tokio::time::Instant::now());
        let call_fut = async {
            let (r3, fallback_reason) = handle_count_tokens_with_deadline(
                &base_profile,
                key,
                &json_req,
                None,
                None,
                isolated_cache.clone(),
                c3_diag.clone(),
                per_budget,
                Some(deadline),
            )
            .await;
            let status = r3.status();
            let source = r3
                .headers()
                .get("x-claude-bridge-token-count")
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned);
            let bytes = axum::body::to_bytes(r3.into_body(), 256 * 1024)
                .await
                .unwrap_or_default();
            (status, source, bytes, fallback_reason)
        };
        let (r3_status, r3_source, r3_bytes, fallback_reason, outer_timed_out) =
            match tokio::time::timeout_at(deadline, call_fut).await {
                Ok((st, src, b, fb)) => (st, src, b, fb, false),
                Err(_) => (
                    StatusCode::GATEWAY_TIMEOUT,
                    None,
                    axum::body::Bytes::new(),
                    Some("timeout".to_string()),
                    true,
                ),
            };
        let r3_tokens = serde_json::from_slice::<Value>(&r3_bytes)
            .ok()
            .and_then(|v| v["input_tokens"].as_u64());
        let has_tokens = r3_status == StatusCode::OK && r3_tokens.is_some_and(|n| n > 0);
        let overall_expired = tokio::time::Instant::now() >= overall_deadline;
        let c3_status = if outer_timed_out
            || (overall_expired && fallback_reason.as_deref() == Some("timeout"))
        {
            ProbeCheckStatus::Timeout
        } else if !is_responses {
            if has_tokens && r3_source.as_deref() == Some("estimated-fallback") {
                ProbeCheckStatus::Skipped
            } else {
                ProbeCheckStatus::Failed
            }
        } else if has_tokens && r3_source.as_deref() == Some("openai-native") {
            ProbeCheckStatus::Passed
        } else if has_tokens && r3_source.as_deref() == Some("estimated-fallback") {
            ProbeCheckStatus::Degraded
        } else {
            ProbeCheckStatus::Failed
        };
        record_check(
            "token_count",
            c3_status,
            json!({
                "http_status": r3_status.as_u16(),
                "source": r3_source,
                "native_supported": is_responses && r3_source.as_deref() == Some("openai-native"),
                "fallback_available": has_tokens,
                "fallback_reason": fallback_reason,
                "input_tokens": r3_tokens,
                "failure_reason": (c3_status == ProbeCheckStatus::Timeout).then_some("timeout")
            }),
            c3_start.elapsed().as_millis(),
        );
    } else {
        record_check(
            "token_count",
            ProbeCheckStatus::Skipped,
            json!({
                "skipped_due_to_timeout": true,
                "reason": "Not executed because overall deep probe deadline was reached"
            }),
            0,
        );
    }

    // 4. Structured Outputs
    let c4_start = Instant::now();
    if !caps.supports_structured_outputs {
        record_check(
            "structured_outputs",
            ProbeCheckStatus::Skipped,
            json!({"reason": "Model capabilities mark Structured Outputs unsupported"}),
            0,
        );
    } else if let Some(deadline) = next_check_deadline(timeouts.base_check) {
        let c4_diag: Arc<RwLock<OpenAiDiagnosticsStore>> = Default::default();
        let per_budget = deadline.saturating_duration_since(tokio::time::Instant::now());
        let so_req = json!({
            "model": "claude-probe",
            "max_tokens": 256,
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
        let call_fut = async {
            let r4 = handle_create_message_with_deadline(
                &base_profile,
                key,
                &so_req,
                None,
                None,
                isolated_cache.clone(),
                c4_diag.clone(),
                per_budget,
                Some(deadline),
            )
            .await;
            let status = r4.status();
            let bytes = axum::body::to_bytes(r4.into_body(), 1024 * 1024)
                .await
                .unwrap_or_default();
            (status, bytes)
        };
        let (r4_status, r4_bytes, outer_timed_out) =
            match tokio::time::timeout_at(deadline, call_fut).await {
                Ok((st, b)) => (st, b, false),
                Err(_) => (StatusCode::GATEWAY_TIMEOUT, axum::body::Bytes::new(), true),
            };
        let r4_val = serde_json::from_slice::<Value>(&r4_bytes).ok();
        let r4_diag = latest_isolated_diag_record(&c4_diag);
        let r4_upstream_model = r4_diag.as_ref().and_then(|d| d.response_model.clone());
        let r4_client_model = r4_val
            .as_ref()
            .and_then(|v| v["model"].as_str())
            .map(str::to_owned);
        let r4_match = classify_model_match(&profile.model, r4_upstream_model.as_deref());
        let r4_verif = model_verification_status_for_match(r4_match);
        let r4_stop = r4_val
            .as_ref()
            .and_then(|v| v["stop_reason"].as_str())
            .map(str::to_owned);
        let raw_text = extract_anthropic_text(r4_val.as_ref());
        let parsed_json = serde_json::from_str::<Value>(raw_text.trim()).ok();
        let valid_schema = parsed_json
            .as_ref()
            .and_then(Value::as_object)
            .is_some_and(|obj| obj.len() == 1 && obj.get("ok") == Some(&Value::Bool(true)));
        let r4_timed_out = outer_timed_out
            || r4_status == StatusCode::GATEWAY_TIMEOUT
            || r4_diag
                .as_ref()
                .is_some_and(|d| d.error_category == Some("timeout"));
        let r4_failure =
            classify_probe_failure_reason(r4_status, r4_val.as_ref(), r4_diag.as_ref());
        let r4_functional_ok =
            !r4_timed_out && r4_status == StatusCode::OK && r4_stop.as_deref() == Some("end_turn") && valid_schema;
        if !r4_timed_out && r4_status == StatusCode::OK {
            reported_models.push(r4_upstream_model.clone());
            observed_model_matches.push(r4_match);
        }
        let c4_status = if r4_timed_out {
            ProbeCheckStatus::Timeout
        } else if r4_match == "unexpected_substitution" || !r4_functional_ok {
            ProbeCheckStatus::Failed
        } else if r4_match == "unreported" {
            ProbeCheckStatus::Unverified
        } else {
            ProbeCheckStatus::Passed
        };
        record_check(
            "structured_outputs",
            c4_status,
            json!({
                "probe_effort": base_effort_label,
                "http_status": r4_status.as_u16(),
                "configured_model": profile.model,
                "upstream_reported_model": r4_upstream_model,
                "response_model": r4_upstream_model,
                "client_visible_model": r4_client_model,
                "model_match": r4_match,
                "model_verification_status": r4_verif,
                "functional_ok": r4_functional_ok,
                "stop_reason": r4_stop,
                "valid_schema_output": valid_schema,
                "reason": (c4_status == ProbeCheckStatus::Unverified).then_some(
                    "Structured Outputs succeeded functionally, but upstream did not report a model identifier"
                ),
                "failure_reason": match c4_status {
                    ProbeCheckStatus::Passed | ProbeCheckStatus::Unverified => None,
                    ProbeCheckStatus::Timeout => Some("timeout"),
                    _ if r4_match == "unexpected_substitution" => Some("model_mismatch"),
                    _ => r4_failure.or(Some("schema_output_mismatch")),
                }
            }),
            c4_start.elapsed().as_millis(),
        );
    } else {
        record_check(
            "structured_outputs",
            ProbeCheckStatus::Skipped,
            json!({
                "skipped_due_to_timeout": true,
                "reason": "Not executed because overall deep probe deadline was reached"
            }),
            0,
        );
    }

    // 5. Tool call (echo_probe with dynamic challenge) + 6. Tool continuation + 7. Encrypted reasoning replay
    let c5_start = Instant::now();
    let c5_arg_challenge = generate_probe_challenge("PING");
    let t1_prompt =
        format!("Call echo_probe with value set to the exact string {c5_arg_challenge}.");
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
        "max_tokens": 512,
        "tools": probe_tools,
        "tool_choice": {"type": "tool", "name": "echo_probe"},
        "messages": [{"role": "user", "content": t1_prompt}]
    });

    let mut turn1_tool_call: Option<(Value, String)> = None;
    let mut turn1_returned_reasoning = 0usize;
    let mut turn1_skipped_for_timeout = false;

    if let Some(deadline) = next_check_deadline(timeouts.base_check) {
        let c5_diag: Arc<RwLock<OpenAiDiagnosticsStore>> = Default::default();
        let per_budget = deadline.saturating_duration_since(tokio::time::Instant::now());
        let call_fut = async {
            let t1_res = handle_create_message_with_deadline(
                &base_profile,
                key,
                &t1_req,
                None,
                Some(&probe_session),
                isolated_cache.clone(),
                c5_diag.clone(),
                per_budget,
                Some(deadline),
            )
            .await;
            let status = t1_res.status();
            let bytes = axum::body::to_bytes(t1_res.into_body(), 1024 * 1024)
                .await
                .unwrap_or_default();
            (status, bytes)
        };
        let (t1_status, t1_bytes, outer_timed_out) =
            match tokio::time::timeout_at(deadline, call_fut).await {
                Ok((st, b)) => (st, b, false),
                Err(_) => (StatusCode::GATEWAY_TIMEOUT, axum::body::Bytes::new(), true),
            };
        let t1_val = serde_json::from_slice::<Value>(&t1_bytes).ok();
        let t1_diag = latest_isolated_diag_record(&c5_diag);
        turn1_returned_reasoning = t1_diag.as_ref().map_or(0, |d| d.returned_reasoning_items);
        let t1_upstream_model = t1_diag.as_ref().and_then(|d| d.response_model.clone());
        let t1_client_model = t1_val
            .as_ref()
            .and_then(|v| v["model"].as_str())
            .map(str::to_owned);
        let t1_match = classify_model_match(&profile.model, t1_upstream_model.as_deref());
        let t1_verif = model_verification_status_for_match(t1_match);
        let t1_stop = t1_val
            .as_ref()
            .and_then(|v| v["stop_reason"].as_str())
            .map(str::to_owned);
        let tool_use = t1_val
            .as_ref()
            .and_then(|v| v["content"].as_array())
            .and_then(|arr| arr.iter().find(|b| b["type"] == "tool_use"))
            .cloned();
        let tool_name_ok = tool_use
            .as_ref()
            .and_then(|c| c["name"].as_str())
            == Some("echo_probe");
        let tool_id = tool_use
            .as_ref()
            .and_then(|c| c["id"].as_str())
            .filter(|s| !s.trim().is_empty())
            .map(str::to_owned);
        let tool_args_ok = tool_use
            .as_ref()
            .and_then(|c| c["input"].as_object())
            .is_some_and(|obj| {
                obj.len() == 1
                    && obj
                        .get("value")
                        .and_then(Value::as_str)
                        .is_some_and(|v| v.trim().eq_ignore_ascii_case(&c5_arg_challenge))
            });
        let t1_timed_out = outer_timed_out
            || t1_status == StatusCode::GATEWAY_TIMEOUT
            || t1_diag
                .as_ref()
                .is_some_and(|d| d.error_category == Some("timeout"));
        let t1_failure =
            classify_probe_failure_reason(t1_status, t1_val.as_ref(), t1_diag.as_ref());
        let t1_functional_ok = !t1_timed_out
            && t1_status == StatusCode::OK
            && t1_stop.as_deref() == Some("tool_use")
            && tool_name_ok
            && tool_id.is_some()
            && tool_args_ok;
        if !t1_timed_out && t1_status == StatusCode::OK {
            reported_models.push(t1_upstream_model.clone());
            observed_model_matches.push(t1_match);
        }
        let c5_status = if t1_timed_out {
            ProbeCheckStatus::Timeout
        } else if t1_match == "unexpected_substitution" || !t1_functional_ok {
            ProbeCheckStatus::Failed
        } else if t1_match == "unreported" {
            ProbeCheckStatus::Unverified
        } else {
            ProbeCheckStatus::Passed
        };

        if t1_functional_ok && t1_match != "unexpected_substitution" {
            if let (Some(msg), Some(cid)) = (t1_val.clone(), tool_id.clone()) {
                turn1_tool_call = Some((msg, cid));
            }
        }
        record_check(
            "tool_call",
            c5_status,
            json!({
                "probe_effort": base_effort_label,
                "http_status": t1_status.as_u16(),
                "configured_model": profile.model,
                "upstream_reported_model": t1_upstream_model,
                "response_model": t1_upstream_model,
                "client_visible_model": t1_client_model,
                "model_match": t1_match,
                "model_verification_status": t1_verif,
                "functional_ok": t1_functional_ok,
                "stop_reason": t1_stop,
                "tool_name_matched": tool_name_ok,
                "tool_args_matched": tool_args_ok,
                "returned_reasoning_items": turn1_returned_reasoning,
                "reason": (c5_status == ProbeCheckStatus::Unverified).then_some(
                    "Tool call succeeded functionally, but upstream did not report a model identifier"
                ),
                "failure_reason": match c5_status {
                    ProbeCheckStatus::Passed | ProbeCheckStatus::Unverified => None,
                    ProbeCheckStatus::Timeout => Some("timeout"),
                    _ if t1_match == "unexpected_substitution" => Some("model_mismatch"),
                    _ => t1_failure.or(Some("tool_call_mismatch")),
                }
            }),
            c5_start.elapsed().as_millis(),
        );
    } else {
        turn1_skipped_for_timeout = true;
        record_check(
            "tool_call",
            ProbeCheckStatus::Skipped,
            json!({
                "skipped_due_to_timeout": true,
                "reason": "Not executed because overall deep probe deadline was reached"
            }),
            0,
        );
    }

    // 6. Tool result second-turn continuation (independent challenge ONLY inside tool_result!)
    // + 7. Encrypted reasoning replay
    let c6_start = Instant::now();
    if let Some((t1_msg, call_id)) = turn1_tool_call {
        if let Some(deadline) = next_check_deadline(timeouts.base_check) {
            let c6_diag: Arc<RwLock<OpenAiDiagnosticsStore>> = Default::default();
            let per_budget = deadline.saturating_duration_since(tokio::time::Instant::now());
            let c6_result_challenge = generate_probe_challenge("TOOL_OK");
            // IMPORTANT: Do NOT include `c6_result_challenge` in the plain user text block;
            // only place it inside `tool_result.content` so the upstream MUST consume tool_result.
            let t2_req = json!({
                "model": "claude-probe",
                "max_tokens": 256,
                "tools": probe_tools,
                "messages": [
                    {"role": "user", "content": t1_prompt},
                    {"role": "assistant", "content": t1_msg["content"]},
                    {"role": "user", "content": [
                        {"type": "tool_result", "tool_use_id": call_id, "content": c6_result_challenge},
                        {"type": "text", "text": "Reply with ONLY the exact string returned in the tool result above and nothing else."}
                    ]}
                ]
            });
            let call_fut = async {
                let t2_res = handle_create_message_with_deadline(
                    &base_profile,
                    key,
                    &t2_req,
                    None,
                    Some(&probe_session),
                    isolated_cache.clone(),
                    c6_diag.clone(),
                    per_budget,
                    Some(deadline),
                )
                .await;
                let status = t2_res.status();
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
                let bytes = axum::body::to_bytes(t2_res.into_body(), 1024 * 1024)
                    .await
                    .unwrap_or_default();
                (status, replay_hdr, replayed_count, bytes)
            };
            let (t2_status, replay_hdr, replayed_count, t2_bytes, outer_timed_out) =
                match tokio::time::timeout_at(deadline, call_fut).await {
                    Ok((st, rh, rc, b)) => (st, rh, rc, b, false),
                    Err(_) => (
                        StatusCode::GATEWAY_TIMEOUT,
                        None,
                        0,
                        axum::body::Bytes::new(),
                        true,
                    ),
                };
            let t2_val = serde_json::from_slice::<Value>(&t2_bytes).ok();
            let t2_diag = latest_isolated_diag_record(&c6_diag);
            let t2_upstream_model = t2_diag.as_ref().and_then(|d| d.response_model.clone());
            let t2_client_model = t2_val
                .as_ref()
                .and_then(|v| v["model"].as_str())
                .map(str::to_owned);
            let t2_match = classify_model_match(&profile.model, t2_upstream_model.as_deref());
            let t2_verif = model_verification_status_for_match(t2_match);
            let t2_stop = t2_val
                .as_ref()
                .and_then(|v| v["stop_reason"].as_str())
                .map(str::to_owned);
            let t2_text = extract_anthropic_text(t2_val.as_ref());
            let t2_trimmed = t2_text.trim();
            let t2_ack_challenge = matches_exact_probe_challenge(t2_trimmed, &c6_result_challenge);
            let t2_timed_out = outer_timed_out
                || t2_status == StatusCode::GATEWAY_TIMEOUT
                || t2_diag
                    .as_ref()
                    .is_some_and(|d| d.error_category == Some("timeout"));
            let t2_failure =
                classify_probe_failure_reason(t2_status, t2_val.as_ref(), t2_diag.as_ref());
            let continuation_replayed = !is_responses || replay_hdr.as_deref() == Some("replayed");
            let t2_functional_ok = !t2_timed_out
                && t2_status == StatusCode::OK
                && t2_stop.as_deref() == Some("end_turn")
                && t2_ack_challenge
                && continuation_replayed;
            if !t2_timed_out && t2_status == StatusCode::OK {
                reported_models.push(t2_upstream_model.clone());
                observed_model_matches.push(t2_match);
            }
            let c6_status = if t2_timed_out {
                ProbeCheckStatus::Timeout
            } else if t2_match == "unexpected_substitution" || !t2_functional_ok {
                ProbeCheckStatus::Failed
            } else if t2_match == "unreported" {
                ProbeCheckStatus::Unverified
            } else {
                ProbeCheckStatus::Passed
            };
            record_check(
                "tool_continuation",
                c6_status,
                json!({
                    "probe_effort": base_effort_label,
                    "http_status": t2_status.as_u16(),
                    "configured_model": profile.model,
                    "upstream_reported_model": t2_upstream_model,
                    "response_model": t2_upstream_model,
                    "client_visible_model": t2_client_model,
                    "model_match": t2_match,
                    "model_verification_status": t2_verif,
                    "functional_ok": t2_functional_ok,
                    "stop_reason": t2_stop,
                    "has_text": !t2_trimmed.is_empty(),
                    "acknowledged_tool_result": t2_ack_challenge,
                    "continuation_status": replay_hdr,
                    "replayed_reasoning_items": replayed_count,
                    "reason": (c6_status == ProbeCheckStatus::Unverified).then_some(
                        "Tool continuation succeeded functionally, but upstream did not report a model identifier"
                    ),
                    "failure_reason": match c6_status {
                        ProbeCheckStatus::Passed | ProbeCheckStatus::Unverified => None,
                        ProbeCheckStatus::Timeout => Some("timeout"),
                        _ if t2_match == "unexpected_substitution" => Some("model_mismatch"),
                        _ if !continuation_replayed => Some("continuation_not_replayed"),
                        _ => t2_failure.or(Some("tool_result_not_acknowledged")),
                    }
                }),
                c6_start.elapsed().as_millis(),
            );

            // 7. Encrypted reasoning replay (explicitly unverified when upstream returned 0 reasoning items)
            if !is_responses {
                record_check(
                    "encrypted_reasoning_replay",
                    ProbeCheckStatus::Skipped,
                    json!({"reason": "Chat Completions does not support Responses encrypted reasoning replay"}),
                    0,
                );
            } else if t2_timed_out {
                record_check(
                    "encrypted_reasoning_replay",
                    ProbeCheckStatus::Unverified,
                    json!({
                        "continuation_status": replay_hdr,
                        "turn1_returned_reasoning_items": turn1_returned_reasoning,
                        "replayed_reasoning_items": replayed_count,
                        "reason": "Turn 2 continuation timed out; encrypted reasoning replay could not be verified"
                    }),
                    0,
                );
            } else if !t2_functional_ok
                || t2_match == "unexpected_substitution"
                || replay_hdr.as_deref() != Some("replayed")
            {
                record_check(
                    "encrypted_reasoning_replay",
                    ProbeCheckStatus::Failed,
                    json!({
                        "continuation_status": replay_hdr,
                        "turn1_returned_reasoning_items": turn1_returned_reasoning,
                        "replayed_reasoning_items": replayed_count,
                        "reason": "Turn 2 continuation did not complete with replayed state"
                    }),
                    0,
                );
            } else if replayed_count > 0 {
                record_check(
                    "encrypted_reasoning_replay",
                    ProbeCheckStatus::Passed,
                    json!({
                        "continuation_status": replay_hdr,
                        "turn1_returned_reasoning_items": turn1_returned_reasoning,
                        "replayed_reasoning_items": replayed_count,
                        "note": "replayed_reasoning_items reflects encrypted items replayed upstream and accepted without error"
                    }),
                    0,
                );
            } else {
                record_check(
                    "encrypted_reasoning_replay",
                    ProbeCheckStatus::Unverified,
                    json!({
                        "continuation_status": replay_hdr,
                        "turn1_returned_reasoning_items": turn1_returned_reasoning,
                        "replayed_reasoning_items": 0,
                        "reason": "Upstream did not return encrypted reasoning items on turn 1; history continuation succeeded but encrypted reasoning replay is unverified"
                    }),
                    0,
                );
            }
        } else {
            record_check(
                "tool_continuation",
                ProbeCheckStatus::Skipped,
                json!({
                    "skipped_due_to_timeout": true,
                    "reason": "Not executed because overall deep probe deadline was reached"
                }),
                0,
            );
            record_check(
                "encrypted_reasoning_replay",
                ProbeCheckStatus::Skipped,
                json!({
                    "skipped_due_to_timeout": true,
                    "reason": "Not executed because overall deep probe deadline was reached"
                }),
                0,
            );
        }
    } else if turn1_skipped_for_timeout || tokio::time::Instant::now() >= overall_deadline {
        record_check(
            "tool_continuation",
            ProbeCheckStatus::Skipped,
            json!({
                "skipped_due_to_timeout": true,
                "reason": "Not executed because overall deep probe deadline was reached"
            }),
            0,
        );
        record_check(
            "encrypted_reasoning_replay",
            ProbeCheckStatus::Skipped,
            json!({
                "skipped_due_to_timeout": true,
                "reason": "Not executed because overall deep probe deadline was reached"
            }),
            0,
        );
    } else {
        record_check(
            "tool_continuation",
            ProbeCheckStatus::Skipped,
            json!({
                "reason": "Skipped because prerequisite tool_call check did not succeed"
            }),
            0,
        );
        record_check(
            "encrypted_reasoning_replay",
            if is_responses {
                ProbeCheckStatus::Unverified
            } else {
                ProbeCheckStatus::Skipped
            },
            json!({
                "replayed_reasoning_items": 0,
                "reason": "Prerequisite tool_call check did not succeed; encrypted reasoning replay could not be verified"
            }),
            0,
        );
    }

    // 8. Selected reasoning effort compatibility check (uses user's configured/selected effort
    //    and verifies an independent dynamic challenge strictly)
    let c8_start = Instant::now();
    let effort_budget = probe_budget_for_effort(selected_effort.as_deref());
    let effort_timeout = if matches!(selected_effort.as_deref(), Some("xhigh" | "max")) {
        timeouts.high_effort_check
    } else {
        timeouts.base_check
    };
    if let Some(deadline) = next_check_deadline(effort_timeout) {
        let c8_diag: Arc<RwLock<OpenAiDiagnosticsStore>> = Default::default();
        let per_budget = deadline.saturating_duration_since(tokio::time::Instant::now());
        let c8_challenge = generate_probe_challenge("EFFORT_OK");
        let eff_req = json!({
            "model": "claude-probe",
            "max_tokens": effort_budget,
            "messages": [{
                "role": "user",
                "content": format!("Reply with ONLY the exact token {c8_challenge} and nothing else.")
            }]
        });
        let call_fut = async {
            let r8 = handle_create_message_with_deadline(
                &effort_profile,
                key,
                &eff_req,
                None,
                None,
                isolated_cache.clone(),
                c8_diag.clone(),
                per_budget,
                Some(deadline),
            )
            .await;
            let status = r8.status();
            let bytes = axum::body::to_bytes(r8.into_body(), 1024 * 1024)
                .await
                .unwrap_or_default();
            (status, bytes)
        };
        let (r8_status, r8_bytes, outer_timed_out) =
            match tokio::time::timeout_at(deadline, call_fut).await {
                Ok((st, b)) => (st, b, false),
                Err(_) => (StatusCode::GATEWAY_TIMEOUT, axum::body::Bytes::new(), true),
            };
        let r8_val = serde_json::from_slice::<Value>(&r8_bytes).ok();
        let r8_diag = latest_isolated_diag_record(&c8_diag);
        let r8_upstream_model = r8_diag.as_ref().and_then(|d| d.response_model.clone());
        let r8_client_model = r8_val
            .as_ref()
            .and_then(|v| v["model"].as_str())
            .map(str::to_owned);
        let r8_match = classify_model_match(&profile.model, r8_upstream_model.as_deref());
        let r8_verif = model_verification_status_for_match(r8_match);
        let r8_stop = r8_val
            .as_ref()
            .and_then(|v| v["stop_reason"].as_str())
            .map(str::to_owned);
        let r8_text = extract_anthropic_text(r8_val.as_ref());
        let r8_trimmed = r8_text.trim();
        let r8_expected = matches_exact_probe_challenge(r8_trimmed, &c8_challenge);
        let r8_timed_out = outer_timed_out
            || r8_status == StatusCode::GATEWAY_TIMEOUT
            || r8_diag
                .as_ref()
                .is_some_and(|d| d.error_category == Some("timeout"));
        let r8_failure =
            classify_probe_failure_reason(r8_status, r8_val.as_ref(), r8_diag.as_ref());
        let r8_functional_ok = !r8_timed_out
            && r8_status == StatusCode::OK
            && r8_stop.as_deref() == Some("end_turn")
            && r8_expected;
        if !r8_timed_out && r8_status == StatusCode::OK {
            reported_models.push(r8_upstream_model.clone());
            observed_model_matches.push(r8_match);
        }
        let c8_status = if r8_timed_out {
            ProbeCheckStatus::Timeout
        } else if r8_match == "unexpected_substitution" || !r8_functional_ok {
            ProbeCheckStatus::Failed
        } else if r8_match == "unreported" {
            ProbeCheckStatus::Unverified
        } else {
            ProbeCheckStatus::Passed
        };
        record_check(
            "selected_reasoning_effort",
            c8_status,
            json!({
                "selected_effort": selected_effort_label,
                "probe_max_tokens": effort_budget,
                "http_status": r8_status.as_u16(),
                "configured_model": profile.model,
                "upstream_reported_model": r8_upstream_model,
                "response_model": r8_upstream_model,
                "client_visible_model": r8_client_model,
                "model_match": r8_match,
                "model_verification_status": r8_verif,
                "functional_ok": r8_functional_ok,
                "stop_reason": r8_stop,
                "has_text": !r8_trimmed.is_empty(),
                "matched_expected_output": r8_expected,
                "reasoning_tokens": r8_diag.as_ref().and_then(|d| d.usage.reasoning_tokens),
                "reason": (c8_status == ProbeCheckStatus::Unverified).then_some(
                    "Selected reasoning effort check succeeded functionally, but upstream did not report a model identifier"
                ),
                "failure_reason": match c8_status {
                    ProbeCheckStatus::Passed | ProbeCheckStatus::Unverified => None,
                    ProbeCheckStatus::Timeout => Some("timeout"),
                    _ if r8_match == "unexpected_substitution" => Some("model_mismatch"),
                    _ => r8_failure.or(Some("unexpected_effort_response")),
                }
            }),
            c8_start.elapsed().as_millis(),
        );
    } else {
        record_check(
            "selected_reasoning_effort",
            ProbeCheckStatus::Skipped,
            json!({
                "selected_effort": selected_effort_label,
                "skipped_due_to_timeout": true,
                "reason": "Not executed because overall deep probe deadline was reached"
            }),
            0,
        );
    }

    let aggregate_model_match = if observed_model_matches.is_empty() {
        "unreported"
    } else if observed_model_matches.contains(&"unexpected_substitution") {
        "unexpected_substitution"
    } else if observed_model_matches.contains(&"unreported") {
        "unreported"
    } else if observed_model_matches.contains(&"snapshot_or_alias") {
        "snapshot_or_alias"
    } else {
        "exact"
    };
    let aggregate_reported_model = reported_models.into_iter().flatten().next();
    let aggregate_model_verification = model_verification_status_for_match(aggregate_model_match);

    let overall_status =
        if failed > 0 || timeout_count > 0 || (passed == 0 && degraded == 0 && unverified == 0) {
            "error"
        } else if degraded > 0 {
            "degraded"
        } else if unverified > 0 {
            "unverified"
        } else {
            "ok"
        };
    let error_obj = if timeout_count > 0 && failed == 0 {
        json!({
            "stage": "timeout",
            "message": format!("Deep compatibility probe timed out on {timeout_count} check(s)")
        })
    } else if failed > 0 || timeout_count > 0 {
        json!({
            "stage": "protocol",
            "message": format!(
                "Deep compatibility probe finished with {failed} failed and {timeout_count} timed-out check(s)"
            )
        })
    } else if passed == 0 && degraded == 0 && unverified == 0 {
        json!({
            "stage": "protocol",
            "message": "Deep compatibility probe completed with no verified checks"
        })
    } else {
        Value::Null
    };
    json!({
        "status": overall_status,
        "mode": "deep",
        "file": profile.file_name,
        "model": profile.model,
        "configured_model": profile.model,
        "upstream_reported_model": aggregate_reported_model,
        "model_match": aggregate_model_match,
        "model_verification_status": aggregate_model_verification,
        "model_verification_note": "A matching model_match only confirms the upstream response reported a matching model identifier; it does not prove actual backend model identity.",
        "base_probe_effort": base_effort_label,
        "effective_reasoning_effort": selected_effort_label,
        "protocol": profile.protocol.as_str(),
        "transport": profile.transport_name(),
        "latency_ms": started.elapsed().as_millis(),
        "timeout_secs": total_timeout.as_secs(),
        "summary": {
            "passed": passed,
            "degraded": degraded,
            "failed": failed,
            "timeout": timeout_count,
            "skipped": skipped,
            "unverified": unverified
        },
        "checks": checks,
        "error": error_obj
    })
}
