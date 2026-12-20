//! Claude Code Messages ingress for the native Google Interactions API.
use super::*;
use axum::body::Bytes;
use axum::http::HeaderValue;
use axum::response::sse::{Event, KeepAlive, Sse};
use base64::{engine::general_purpose::STANDARD as BASE64_STANDARD, Engine as _};
use futures_util::{stream, Stream, StreamExt};
use indexmap::IndexMap;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet, VecDeque};
use std::convert::Infallible;

const GEMINI_API_REVISION: &str = "2026-05-20";

include!("support.rs");
include!("documents.rs");
include!("interactions.rs");
include!("streaming.rs");
include!("background.rs");
include!("tokens.rs");

#[cfg(test)]
mod audit_tests;

#[derive(serde::Deserialize)]
#[serde(default)]
pub(super) struct GeminiOptions {
    default_reasoning_effort: Option<String>,
    include_thoughts: bool,
    max_output_tokens: Option<u64>,
    max_tool_result_chars: Option<u64>,
    gemini_store: bool,
    gemini_tool_retrieval: bool,
    gemini_service_tier: Option<String>,
    gemini_tool_choice_override: Option<String>,
    gemini_thinking_level_override: Option<String>,
    gemini_builtin_tools: Vec<Value>,
    gemini_file_search_store_names: Vec<String>,
    gemini_remote_mcp_servers: Vec<Value>,
    tool_schema: String,
}

impl Default for GeminiOptions {
    fn default() -> Self {
        Self {
            default_reasoning_effort: None,
            include_thoughts: true,
            max_output_tokens: None,
            max_tool_result_chars: None,
            gemini_store: true,
            gemini_tool_retrieval: true,
            gemini_service_tier: None,
            gemini_tool_choice_override: None,
            gemini_thinking_level_override: None,
            gemini_builtin_tools: vec![],
            gemini_file_search_store_names: vec![],
            gemini_remote_mcp_servers: vec![],
            tool_schema: "sanitize".into(),
        }
    }
}

pub(super) fn options(config: &Map<String, Value>, name: &str) -> Result<GeminiOptions, String> {
    let empty = json!({});
    let value = config.get("capabilities").unwrap_or(&empty);
    let mut options: GeminiOptions =
        serde_json::from_value(value.clone()).map_err(|e| e.to_string())?;
    let object = value.as_object().ok_or("Expected a capabilities object")?;
    if let Some(level) = profile_string(config, &["reasoning_effort", "reasoningEffort"]) {
        let model = profile_string(config, &["model"]).unwrap_or_default();
        let normalized = normalize_gemini_thinking_level(&level, &model)
            .ok_or_else(|| format!("Invalid Gemini reasoning_effort in '{name}'"))?;
        options.gemini_thinking_level_override = Some(normalized.into());
    }
    options.gemini_builtin_tools = capability_gemini_builtin_tools(
        object,
        &["gemini_builtin_tools", "geminiBuiltinTools"],
        vec![],
        name,
    )?;
    Ok(options)
}

pub(super) fn thinking_choices(profile: &ProviderProfile) -> &'static [&'static str] {
    if profile.protocol != Protocol::Gemini {
        return &[];
    }
    if gemini_supports_xhigh(&profile.model) {
        &["default", "low", "medium", "high", "xhigh"]
    } else if is_gemini_4_model(&profile.model) || is_gemini_37_or_newer_flash_model(&profile.model) {
        &["default", "low", "medium", "high"]
    } else {
        &[]
    }
}

pub(super) fn thinking_locked(profile: &ProviderProfile) -> bool {
    profile.gemini_options.as_ref().is_some_and(|opts| opts.gemini_thinking_level_override.is_some())
}

pub(super) fn effective_level(profile: &ProviderProfile) -> Option<String> {
    if thinking_choices(profile).is_empty() {
        return None;
    }
    interaction_thinking_level(&Value::Null, profile.gemini_options.as_ref()?,
        &profile.model, profile.reasoning_effort.as_deref())
}

pub(super) fn selected_level(profile: &ProviderProfile) -> Option<String> {
    if thinking_choices(profile).is_empty() {
        return None;
    }
    if !thinking_locked(profile) && profile.reasoning_effort.is_none() {
        Some("default".into())
    } else {
        effective_level(profile)
    }
}

struct InteractionProfile {
    saved_thinking_level: Option<String>,
    model: String,
    file_name: String,
    upstream_url: String,
    count_url: Url,
    context_window: Option<u64>,
    credential_header: &'static str,
    credential_value: String,
    client: Client,
    options: Arc<GeminiOptions>,
}

pub(super) fn continuations(path: &Path) -> Arc<InteractionContinuationState> {
    Arc::new(RwLock::new(load_interaction_continuation_cache(
        &interaction_continuation_state_path(path),
    )))
}

async fn count_tokens(profile: &InteractionProfile, request: &Value) -> Response {
    let wire = match gemini_count_tokens_request(request, profile) {
        Ok(body) => body,
        Err(message) => {
            return anthropic_error(StatusCode::BAD_REQUEST, "invalid_request_error", &message)
        }
    };
    let result = async {
        let response = profile
            .client
            .post(profile.count_url.clone())
            .header(profile.credential_header, &profile.credential_value)
            .json(&wire)
            .send()
            .await
            .ok()?
            .error_for_status()
            .ok()?;
        let value = read_response_json_limited(response).await.ok()?;
        usize::try_from(
            value
                .get("totalTokens")
                .or_else(|| value.get("total_tokens"))?
                .as_u64()?,
        )
        .ok()
    };
    match tokio::time::timeout(GEMINI_COUNT_TOKENS_TIMEOUT, result).await {
        Ok(Some(tokens)) => anthropic_token_count_response(tokens, "google-native"),
        _ => anthropic_token_count_response(
            estimate_anthropic_input_tokens(&wire),
            "estimated-fallback",
        ),
    }
}

pub(super) async fn handle(native: &ProviderProfile, state: &AppState, req: Request) -> Response {
    let counting = req.uri().path().ends_with("/count_tokens");
    let model = normalized_gemini_model_name(&native.model);
    if model.is_empty()
        || !model
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    {
        return anthropic_error(
            StatusCode::BAD_REQUEST,
            "invalid_request_error",
            "Invalid Gemini profile model",
        );
    }
    let count_path = format!("/v1beta/models/{model}:countTokens")
        .parse()
        .unwrap();
    let (Ok(count_url), Ok(interactions)) = (
        forward_url(native, &count_path),
        forward_url(native, &Uri::from_static("/v1beta/interactions")),
    ) else {
        return anthropic_error(
            StatusCode::BAD_REQUEST,
            "invalid_request_error",
            "Invalid Gemini profile endpoint",
        );
    };
    let key = native.credential.as_deref().or_else(|| {
        state
            .fallback_api_key
            .as_deref()
            .filter(|_| native.managed_key)
    });
    let Some(key) = key else {
        return anthropic_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "api_error",
            "Gemini credential unavailable",
        );
    };
    let profile = InteractionProfile {
        saved_thinking_level: native.reasoning_effort.clone(),
        model: native.model.clone(),
        file_name: native.file_name.clone(),
        upstream_url: interactions.to_string(),
        count_url,
        context_window: native.context_window,
        client: native.client.clone(),
        credential_header: native.credential_header,
        credential_value: if native.credential_header == "authorization" {
            format!("Bearer {key}")
        } else {
            key.to_owned()
        },
        options: native
            .gemini_options
            .as_ref()
            .expect("Gemini profile has options")
            .clone(),
    };
    let body = match axum::body::to_bytes(req.into_body(), 64 * 1024 * 1024).await {
        Ok(bytes) => bytes,
        Err(_) => {
            return anthropic_error(
                StatusCode::PAYLOAD_TOO_LARGE,
                "request_too_large",
                "Cannot read Messages body within 64 MiB",
            )
        }
    };
    let mut request = match serde_json::from_slice(&body) {
        Ok(value) => value,
        Err(_) => {
            return anthropic_error(
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                "Expected a JSON Messages request",
            )
        }
    };
    messages_route::apply_identity(native, &mut request);
    if counting {
        count_tokens(&profile, &request).await
    } else {
        forward_gemini_interactions_profile(profile, request, state.gemini_continuations.clone())
            .await
    }
}
