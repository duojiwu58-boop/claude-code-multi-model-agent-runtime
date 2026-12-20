// Explicitly coordinated capacity hierarchy:
// - Logical tool argument limits: 8 MiB per tool, 16 MiB cumulative per request, 256 tool blocks.
// - Upstream transport framing limits (24 MiB): sized above logical tool limits so a legal
//   8 MiB tool argument (even with heavy JSON escaping + SSE/JSON envelope metadata) or normal
//   multi-tool batch completes cleanly through SseFrameDecoder and non-streaming response reads,
//   while still keeping peak transport memory strictly bounded.
// - Downstream SSE chunking target: 16 KiB JSON-escaped payload per `input_json_delta` event.
const MAX_MESSAGES_REQUEST_BYTES: usize = 64 * 1024 * 1024;
const MAX_UPSTREAM_RESPONSE_BYTES: usize = 24 * 1024 * 1024;
const MAX_UPSTREAM_SSE_LINE_BYTES: usize = 24 * 1024 * 1024;
const MAX_UPSTREAM_SSE_EVENT_BYTES: usize = 24 * 1024 * 1024;
const MAX_STREAMED_TOOL_ARGUMENT_BYTES: usize = 8 * 1024 * 1024;
const MAX_TOTAL_TOOL_ARGUMENT_BYTES: usize = 16 * 1024 * 1024;
const MAX_BUFFERED_TOOL_BLOCKS: usize = 256;
const MAX_TRACKED_SEQUENCE_NUMBERS: usize = 65_536;
const TOOL_ARGS_SSE_CHUNK_TARGET_BYTES: usize = 16 * 1024;
const SSE_PING_INTERVAL: Duration = Duration::from_secs(15);
const COUNT_TOKENS_TIMEOUT: Duration = Duration::from_secs(20);
const OPENAI_RESPONSE_TIMEOUT: Duration = Duration::from_secs(20 * 60);
const OPENAI_DEEP_REASONING_TIMEOUT: Duration = Duration::from_secs(30 * 60);

pub(super) fn openai_response_timeout(profile: &ProviderProfile) -> Duration {
    if let Some(secs) = profile
        .openai_options
        .as_deref()
        .and_then(|opts| opts.response_timeout_secs)
    {
        return Duration::from_secs(secs);
    }
    if profile.creation_path == "responses"
        && matches!(profile.effective_openai_effort(), Some("xhigh" | "max"))
    {
        return OPENAI_DEEP_REASONING_TIMEOUT;
    }
    OPENAI_RESPONSE_TIMEOUT
}

#[derive(Clone, Debug, Default)]
pub(super) struct RequestBuildMeta {
    pub(super) structured_output: bool,
    pub(super) requested_max_tokens: Option<u64>,
    pub(super) effective_max_output_tokens: Option<u64>,
    pub(super) budget_expanded: bool,
    pub(super) budget_skipped_small_request: bool,
    pub(super) budget_clamped: bool,
    pub(super) budget_cancelled_for_context: bool,
    pub(super) input_near_or_over_limit: bool,
    pub(super) estimated_input_tokens: Option<u64>,
    pub(super) long_context_warning: bool,
    pub(super) omitted_sampling_params: bool,
}

impl RequestBuildMeta {
    pub(super) fn apply_budget_decision(
        &mut self,
        decision: OutputBudgetDecision,
        estimated_input_tokens: u64,
    ) {
        self.requested_max_tokens = Some(decision.requested_max_tokens);
        self.effective_max_output_tokens = Some(decision.effective_max_output);
        self.budget_expanded = decision.expanded;
        self.budget_skipped_small_request = decision.skipped_small_request;
        self.budget_clamped = decision.clamped_to_model_limit;
        self.budget_cancelled_for_context = decision.cancelled_for_context;
        self.input_near_or_over_limit = decision.input_near_or_over_limit;
        self.estimated_input_tokens = Some(estimated_input_tokens);
        self.long_context_warning = decision.long_context_warning;
    }
}

pub(super) struct AnthropicTool {
    pub(super) name: String,
    pub(super) description: Option<String>,
    pub(super) input_schema: Value,
    pub(super) strict: Option<bool>,
}

pub(super) enum ToolChoiceSpec {
    Auto,
    Required,
    NoneChoice,
    Function(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TerminalOutcome {
    Completed,
    MaxTokens,
    ContentFilter,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct TerminalDecision {
    pub(super) stop_reason: &'static str,
    pub(super) truncation_reason: Option<&'static str>,
    pub(super) drop_all_tools: bool,
}

/// Unified deterministic terminal decision shared across Responses JSON,
/// Responses SSE, Chat JSON, and Chat SSE.
///
/// Priority:
/// 1. `ContentFilter` -> `stop_reason = "refusal"`, `truncation_reason = Some("content_filter")`, drop all tools.
/// 2. `saw_refusal` (explicit protocol refusal) -> `stop_reason = "refusal"`, drop all tools
///    (if `MaxTokens` also occurred, preserve `truncation_reason = Some("max_output_tokens")`).
/// 3. `MaxTokens` -> `stop_reason = "max_tokens"`, `truncation_reason = Some("max_output_tokens")`, drop all tools.
/// 4. `has_tool_use` -> `stop_reason = "tool_use"`, `truncation_reason = None`.
/// 5. Otherwise -> `stop_reason = "end_turn"`, `truncation_reason = None`.
pub(super) fn resolve_terminal_decision(
    outcome: TerminalOutcome,
    saw_refusal: bool,
    has_tool_use: bool,
) -> TerminalDecision {
    match outcome {
        TerminalOutcome::ContentFilter => TerminalDecision {
            stop_reason: "refusal",
            truncation_reason: Some("content_filter"),
            drop_all_tools: true,
        },
        TerminalOutcome::MaxTokens if saw_refusal => TerminalDecision {
            stop_reason: "refusal",
            truncation_reason: Some("max_output_tokens"),
            drop_all_tools: true,
        },
        TerminalOutcome::MaxTokens => TerminalDecision {
            stop_reason: "max_tokens",
            truncation_reason: Some("max_output_tokens"),
            drop_all_tools: true,
        },
        TerminalOutcome::Completed if saw_refusal => TerminalDecision {
            stop_reason: "refusal",
            truncation_reason: None,
            drop_all_tools: true,
        },
        TerminalOutcome::Completed if has_tool_use => TerminalDecision {
            stop_reason: "tool_use",
            truncation_reason: None,
            drop_all_tools: false,
        },
        TerminalOutcome::Completed => TerminalDecision {
            stop_reason: "end_turn",
            truncation_reason: None,
            drop_all_tools: false,
        },
    }
}

/// Canonical, key-order-independent SHA-256 digest of a JSON value for safe
/// SSE `sequence_number` duplicate vs conflict detection.
pub(super) fn canonical_json_sha256(value: &Value) -> [u8; 32] {
    use sha2::{Digest, Sha256};

    fn feed(value: &Value, hasher: &mut Sha256) {
        match value {
            Value::Null => hasher.update(b"N"),
            Value::Bool(true) => hasher.update(b"T"),
            Value::Bool(false) => hasher.update(b"F"),
            Value::Number(n) => {
                hasher.update(b"#");
                let s = n.to_string();
                hasher.update((s.len() as u64).to_le_bytes());
                hasher.update(s.as_bytes());
            }
            Value::String(s) => {
                hasher.update(b"S");
                hasher.update((s.len() as u64).to_le_bytes());
                hasher.update(s.as_bytes());
            }
            Value::Array(items) => {
                hasher.update(b"A");
                hasher.update((items.len() as u64).to_le_bytes());
                for item in items {
                    feed(item, hasher);
                }
            }
            Value::Object(map) => {
                hasher.update(b"O");
                hasher.update((map.len() as u64).to_le_bytes());
                let mut keys: Vec<&str> = map.keys().map(String::as_str).collect();
                keys.sort_unstable();
                for key in keys {
                    hasher.update((key.len() as u64).to_le_bytes());
                    hasher.update(key.as_bytes());
                    feed(&map[key], hasher);
                }
            }
        }
    }

    let mut hasher = Sha256::new();
    feed(value, &mut hasher);
    hasher.finalize().into()
}

pub(super) fn anthropic_error(status: StatusCode, error_type: &str, message: &str) -> Response {
    anthropic_error_with_retry_after(status, error_type, message, None)
}

pub(super) fn anthropic_error_with_retry_after(
    status: StatusCode,
    error_type: &str,
    message: &str,
    retry_after: Option<&HeaderValue>,
) -> Response {
    let mut response = (
        status,
        Json(json!({
            "type": "error",
            "error": {
                "type": error_type,
                "message": message
            }
        })),
    )
        .into_response();
    if let Some(ra) = retry_after {
        response.headers_mut().insert("retry-after", ra.clone());
    }
    response
}

pub(super) fn map_upstream_error_status(status: StatusCode, message: &str) -> (StatusCode, &'static str) {
    match status.as_u16() {
        401 => return (status, "authentication_error"),
        403 => return (status, "permission_error"),
        404 => return (status, "not_found_error"),
        429 => return (status, "rate_limit_error"),
        529 => return (status, "overloaded_error"),
        _ => {}
    }
    let lower = message.to_ascii_lowercase();
    let is_context = [
        "context length",
        "context_length",
        "context window",
        "maximum context",
        "too many tokens",
        "prompt is too long",
    ]
    .iter()
    .any(|m| lower.contains(m));
    if is_context {
        let code = if status.is_client_error() {
            status
        } else {
            StatusCode::BAD_REQUEST
        };
        return (code, "invalid_request_error");
    }
    if status.is_client_error() {
        (status, "invalid_request_error")
    } else {
        (status, "api_error")
    }
}

pub(super) fn sanitize_error_text(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return "Upstream OpenAI error".to_string();
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("<!doctype") || lower.starts_with("<html") || lower.contains("<body") {
        return "Upstream OpenAI returned an HTML error response".to_string();
    }
    let mut cleaned = String::with_capacity(trimmed.len().min(400));
    let tokens = trimmed.split_whitespace();
    let mut redact_next = false;
    for tok in tokens {
        if !cleaned.is_empty() {
            cleaned.push(' ');
        }
        if redact_next {
            cleaned.push_str("[REDACTED]");
            redact_next = false;
        } else if tok.eq_ignore_ascii_case("bearer") {
            cleaned.push_str(tok);
            redact_next = true;
        } else if tok.starts_with("sk-") && tok.len() >= 12 {
            cleaned.push_str("sk-[REDACTED]");
        } else {
            cleaned.push_str(tok);
        }
        if cleaned.len() >= 400 {
            break;
        }
    }
    cleaned.chars().take(400).collect()
}

pub(super) fn safe_error_message(value: &Value) -> String {
    value
        .pointer("/error/message")
        .and_then(Value::as_str)
        .or_else(|| value.get("error").and_then(Value::as_str))
        .or_else(|| value.pointer("/detail/message").and_then(Value::as_str))
        .or_else(|| value.get("detail").and_then(Value::as_str))
        .or_else(|| value.get("message").and_then(Value::as_str))
        .map(sanitize_error_text)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Upstream OpenAI error".to_string())
}

pub(super) fn push_anthropic_event(
    events: &mut Vec<Event>,
    event_type: &str,
    body: Value,
) -> Result<(), String> {
    let event = Event::default()
        .event(event_type)
        .json_data(body)
        .map_err(|err| err.to_string())?;
    events.push(event);
    Ok(())
}

pub(super) fn anthropic_stream_error_event(error_type: &str, message: &str) -> Event {
    Event::default().event("error").data(
        json!({
            "type": "error",
            "error": {
                "type": error_type,
                "message": message
            }
        })
        .to_string(),
    )
}

pub(super) fn anthropic_ping_event() -> Event {
    Event::default()
        .event("ping")
        .data(r#"{"type":"ping"}"#)
}

pub(super) fn anthropic_token_count_response(input_tokens: usize, source: &'static str) -> Response {
    let mut response = Json(json!({"input_tokens": input_tokens})).into_response();
    response.headers_mut().insert(
        "x-claude-bridge-token-count",
        HeaderValue::from_static(source),
    );
    response
}

pub(super) fn estimate_anthropic_input_tokens(request: &Value) -> usize {
    fn add_json_string(value: &str, ascii_bytes: &mut u64, non_ascii_bytes: &mut u64) {
        *ascii_bytes = ascii_bytes.saturating_add(2);
        for ch in value.chars() {
            if ch.is_ascii() {
                let add = match ch {
                    '"' | '\\' | '\u{0008}' | '\t' | '\n' | '\u{000C}' | '\r' => 2,
                    '\u{0000}'..='\u{001F}' => 6,
                    _ => 1,
                };
                *ascii_bytes = ascii_bytes.saturating_add(add);
            } else {
                *non_ascii_bytes = non_ascii_bytes.saturating_add(ch.len_utf8() as u64);
            }
        }
    }
    fn visit(value: &Value, ascii_bytes: &mut u64, non_ascii_bytes: &mut u64) {
        match value {
            Value::Null => *ascii_bytes = ascii_bytes.saturating_add(4),
            Value::Bool(true) => *ascii_bytes = ascii_bytes.saturating_add(4),
            Value::Bool(false) => *ascii_bytes = ascii_bytes.saturating_add(5),
            Value::Number(n) => {
                *ascii_bytes = ascii_bytes.saturating_add(n.to_string().len() as u64)
            }
            Value::String(s) => add_json_string(s, ascii_bytes, non_ascii_bytes),
            Value::Array(items) => {
                *ascii_bytes =
                    ascii_bytes.saturating_add(2u64.saturating_add(items.len().saturating_sub(1) as u64));
                for item in items {
                    visit(item, ascii_bytes, non_ascii_bytes);
                }
            }
            Value::Object(map) => {
                *ascii_bytes = ascii_bytes.saturating_add(
                    2u64.saturating_add(map.len().saturating_sub(1) as u64)
                        .saturating_add(map.len() as u64),
                );
                for (k, v) in map {
                    add_json_string(k, ascii_bytes, non_ascii_bytes);
                    visit(v, ascii_bytes, non_ascii_bytes);
                }
            }
        }
    }
    let (mut ascii_bytes, mut non_ascii_bytes) = (0u64, 0u64);
    visit(request, &mut ascii_bytes, &mut non_ascii_bytes);
    let total = ascii_bytes
        .div_ceil(4)
        .saturating_add(non_ascii_bytes.div_ceil(2))
        .max(1);
    usize::try_from(total).unwrap_or(usize::MAX)
}

/// Conservative local input-token estimate over the FINAL outgoing OpenAI wire payload
/// (Responses or Chat Completions).
///
/// Unlike naive byte counting:
/// - Does NOT equate opaque `reasoning.encrypted_content` ciphertext length to real model tokens
///   (counts a modest structural overhead + any visible `summary` text instead).
/// - Does NOT count megabytes of base64 image data URIs as text tokens (uses a fixed conservative
///   per-image estimate instead).
/// - Covers replayed history, dynamic developer updates, `configuration_update`,
///   `additional_tools`, tool catalog, tool calls/results, and Structured Outputs schemas.
pub(super) fn estimate_wire_input_tokens(wire: &Value) -> u64 {
    const ENCRYPTED_REASONING_ITEM_OVERHEAD_TOKENS: u64 = 64;
    const INLINE_IMAGE_ESTIMATE_TOKENS: u64 = 1_024;

    fn add_str(s: &str, ascii_bytes: &mut u64, non_ascii_bytes: &mut u64) {
        *ascii_bytes = ascii_bytes.saturating_add(2);
        for ch in s.chars() {
            if ch.is_ascii() {
                let add = match ch {
                    '"' | '\\' | '\u{0008}' | '\t' | '\n' | '\u{000C}' | '\r' => 2,
                    '\u{0000}'..='\u{001F}' => 6,
                    _ => 1,
                };
                *ascii_bytes = ascii_bytes.saturating_add(add);
            } else {
                *non_ascii_bytes = non_ascii_bytes.saturating_add(ch.len_utf8() as u64);
            }
        }
    }

    fn visit(
        value: &Value,
        ascii_bytes: &mut u64,
        non_ascii_bytes: &mut u64,
        fixed_tokens: &mut u64,
    ) {
        match value {
            Value::Null => *ascii_bytes = ascii_bytes.saturating_add(4),
            Value::Bool(true) => *ascii_bytes = ascii_bytes.saturating_add(4),
            Value::Bool(false) => *ascii_bytes = ascii_bytes.saturating_add(5),
            Value::Number(n) => {
                *ascii_bytes = ascii_bytes.saturating_add(n.to_string().len() as u64)
            }
            Value::String(s) => {
                if s.starts_with("data:image/") && s.contains(";base64,") {
                    *fixed_tokens = fixed_tokens.saturating_add(INLINE_IMAGE_ESTIMATE_TOKENS);
                } else {
                    add_str(s, ascii_bytes, non_ascii_bytes);
                }
            }
            Value::Array(items) => {
                *ascii_bytes = ascii_bytes
                    .saturating_add(2u64.saturating_add(items.len().saturating_sub(1) as u64));
                for item in items {
                    visit(item, ascii_bytes, non_ascii_bytes, fixed_tokens);
                }
            }
            Value::Object(map) => {
                // Opaque encrypted reasoning items: do NOT count ciphertext length as tokens.
                if map.get("type").and_then(Value::as_str) == Some("reasoning") {
                    *fixed_tokens =
                        fixed_tokens.saturating_add(ENCRYPTED_REASONING_ITEM_OVERHEAD_TOKENS);
                    if let Some(summary) = map.get("summary") {
                        visit(summary, ascii_bytes, non_ascii_bytes, fixed_tokens);
                    }
                    return;
                }
                *ascii_bytes = ascii_bytes.saturating_add(
                    2u64.saturating_add(map.len().saturating_sub(1) as u64)
                        .saturating_add(map.len() as u64),
                );
                for (k, v) in map {
                    if k == "encrypted_content" {
                        *fixed_tokens =
                            fixed_tokens.saturating_add(ENCRYPTED_REASONING_ITEM_OVERHEAD_TOKENS);
                        continue;
                    }
                    add_str(k, ascii_bytes, non_ascii_bytes);
                    visit(v, ascii_bytes, non_ascii_bytes, fixed_tokens);
                }
            }
        }
    }

    let (mut ascii_bytes, mut non_ascii_bytes, mut fixed_tokens) = (0u64, 0u64, 0u64);
    for key in [
        "instructions",
        "input",
        "messages",
        "tools",
        "tool_choice",
        "text",
        "response_format",
    ] {
        if let Some(v) = wire.get(key) {
            visit(v, &mut ascii_bytes, &mut non_ascii_bytes, &mut fixed_tokens);
        }
    }
    ascii_bytes
        .div_ceil(4)
        .saturating_add(non_ascii_bytes.div_ceil(2))
        .saturating_add(fixed_tokens)
        .max(1)
}

pub(super) enum ReadResponseError {
    Timeout(String),
    BodyTooLarge(String),
    Transport(String),
}

impl ReadResponseError {
    pub(super) fn message(&self) -> &str {
        match self {
            Self::Timeout(m) | Self::BodyTooLarge(m) | Self::Transport(m) => m,
        }
    }
}

pub(super) async fn read_response_bytes_limited_with_deadline(
    response: reqwest::Response,
    limit: usize,
    idle_timeout: Duration,
    hard_deadline: Option<tokio::time::Instant>,
) -> Result<Vec<u8>, ReadResponseError> {
    if response
        .content_length()
        .is_some_and(|length| length > limit as u64)
    {
        return Err(ReadResponseError::BodyTooLarge(format!(
            "Upstream response body exceeds {limit} bytes"
        )));
    }
    let read_fut = async move {
        let mut body = Vec::new();
        let mut stream = Box::pin(upstream_with_idle_timeout(response.bytes_stream(), idle_timeout));
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|err| {
                if err.kind() == std::io::ErrorKind::TimedOut {
                    ReadResponseError::Timeout(format!(
                        "Upstream response body timed out: {err}"
                    ))
                } else {
                    ReadResponseError::Transport(format!(
                        "Cannot read upstream response body: {err}"
                    ))
                }
            })?;
            if body.len().checked_add(chunk.len()).is_none_or(|len| len > limit) {
                return Err(ReadResponseError::BodyTooLarge(format!(
                    "Upstream response body exceeds {limit} bytes"
                )));
            }
            body.extend_from_slice(&chunk);
        }
        Ok(body)
    };
    if let Some(deadline) = hard_deadline {
        match tokio::time::timeout_at(deadline, read_fut).await {
            Ok(result) => result,
            Err(_) => Err(ReadResponseError::Timeout(
                "Upstream response body exceeded overall deadline".to_string(),
            )),
        }
    } else {
        read_fut.await
    }
}

pub(super) fn extract_system_prompt(request: &Value) -> Result<Option<String>, String> {
    let Some(system) = request.get("system") else {
        return Ok(None);
    };
    match system {
        Value::Null => Ok(None),
        Value::String(text) => Ok((!text.is_empty()).then(|| text.clone())),
        Value::Array(blocks) => {
            let mut parts = Vec::new();
            for block in blocks {
                let obj = block
                    .as_object()
                    .ok_or_else(|| "System block must be a JSON object".to_string())?;
                let kind = obj
                    .get("type")
                    .and_then(Value::as_str)
                    .ok_or_else(|| "System block is missing string field 'type'".to_string())?;
                if kind != "text" {
                    return Err(format!(
                        "Unsupported system block type '{kind}'; OpenAI upstreams only support text system prompts"
                    ));
                }
                let text = obj
                    .get("text")
                    .and_then(Value::as_str)
                    .ok_or_else(|| "System text block is missing string field 'text'".to_string())?;
                if !text.is_empty() {
                    parts.push(text);
                }
            }
            Ok((!parts.is_empty()).then(|| parts.join("\n\n")))
        }
        _ => Err("Field 'system' must be a string or an array of text blocks".to_string()),
    }
}

pub(super) fn extract_tools(request: &Value) -> Result<Vec<AnthropicTool>, String> {
    let Some(raw) = request.get("tools") else {
        return Ok(Vec::new());
    };
    if raw.is_null() {
        return Ok(Vec::new());
    }
    let items = raw
        .as_array()
        .ok_or_else(|| "Field 'tools' must be an array".to_string())?;
    let mut tools = Vec::with_capacity(items.len());
    for item in items {
        let obj = item
            .as_object()
            .ok_or_else(|| "Each entry in 'tools' must be a JSON object".to_string())?;
        if let Some(kind) = obj.get("type").and_then(Value::as_str) {
            if kind != "custom" {
                return Err(format!(
                    "Unsupported Anthropic tool type '{kind}'; OpenAI Messages adapter only supports custom function tools"
                ));
            }
        }
        let name = obj
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "Tool definition is missing non-empty string field 'name'".to_string())?
            .to_owned();
        let description = match obj.get("description") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) => Some(s.clone()),
            _ => return Err(format!("Tool '{name}' field 'description' must be a string")),
        };
        let input_schema = obj
            .get("input_schema")
            .filter(|v| v.is_object())
            .cloned()
            .ok_or_else(|| format!("Tool '{name}' is missing JSON object field 'input_schema'"))?;
        let strict = obj.get("strict").map(|value| {
            value.as_bool().ok_or_else(|| format!("Tool '{name}' field 'strict' must be a boolean"))
        }).transpose()?;
        tools.push(AnthropicTool {
            strict,
            name,
            description,
            input_schema,
        });
    }
    Ok(tools)
}

pub(super) fn extract_tool_choice(
    request: &Value,
) -> Result<(Option<ToolChoiceSpec>, Option<bool>), String> {
    let Some(raw) = request.get("tool_choice") else {
        return Ok((None, None));
    };
    if raw.is_null() {
        return Ok((None, None));
    }
    let obj = raw
        .as_object()
        .ok_or_else(|| "Field 'tool_choice' must be a JSON object".to_string())?;
    let kind = obj
        .get("type")
        .and_then(Value::as_str)
        .ok_or_else(|| "Field 'tool_choice.type' must be a string".to_string())?;
    let disable_parallel = match obj.get("disable_parallel_tool_use") {
        None | Some(Value::Null) => None,
        Some(Value::Bool(b)) => Some(*b),
        _ => {
            return Err(
                "Field 'tool_choice.disable_parallel_tool_use' must be a boolean".to_string(),
            )
        }
    };
    let spec = match kind {
        "auto" => ToolChoiceSpec::Auto,
        "any" => ToolChoiceSpec::Required,
        "none" => ToolChoiceSpec::NoneChoice,
        "tool" => {
            let name = obj
                .get("name")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    "tool_choice of type 'tool' requires a non-empty string 'name'".to_string()
                })?;
            ToolChoiceSpec::Function(name.to_owned())
        }
        other => {
            return Err(format!(
                "Unsupported tool_choice type '{other}'; expected 'auto', 'any', 'none', or 'tool'"
            ))
        }
    };
    Ok((Some(spec), disable_parallel))
}

pub(super) fn anthropic_image_to_url(block: &Map<String, Value>) -> Result<String, String> {
    let source = block
        .get("source")
        .and_then(Value::as_object)
        .ok_or_else(|| "Image block is missing object field 'source'".to_string())?;
    let source_type = source
        .get("type")
        .and_then(Value::as_str)
        .ok_or_else(|| "Image source is missing string field 'type'".to_string())?;
    match source_type {
        "base64" => {
            let media_type = source
                .get("media_type")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    "Base64 image source is missing non-empty 'media_type'".to_string()
                })?;
            let data = source
                .get("data")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "Base64 image source is missing non-empty 'data'".to_string())?;
            Ok(format!("data:{media_type};base64,{data}"))
        }
        "url" => {
            let url = source
                .get("url")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "URL image source is missing non-empty 'url'".to_string())?;
            if !(url.starts_with("http://")
                || url.starts_with("https://")
                || url.starts_with("data:"))
            {
                return Err(format!(
                    "Unsupported image URL scheme in '{url}'; expected http(s) or data URL"
                ));
            }
            Ok(url.to_owned())
        }
        other => Err(format!(
            "Unsupported image source type '{other}'; expected 'base64' or 'url'"
        )),
    }
}

pub(super) fn validate_unsupported_top_level_fields(
    request: &Value,
    is_responses: bool,
) -> Result<(), String> {
    if request.get("top_k").is_some_and(|v| !v.is_null()) {
        return Err("OpenAI upstreams do not support 'top_k'".to_string());
    }
    if let Some(thinking) = request.get("thinking").filter(|v| !v.is_null()) {
        let kind = thinking
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or("unknown");
        // Claude Code enables adaptive thinking by default. This requests that
        // the model decide how to reason; it does not require Claude-signed
        // thinking blocks. OpenAI uses the selected profile's native reasoning
        // effort (or its own default), with opaque state retained by Responses.
        if !matches!(kind, "disabled" | "adaptive") {
            return Err(format!(
                "Unsupported Anthropic thinking mode '{kind}' for OpenAI; use 'adaptive' or 'disabled'. Explicit Claude thinking token budgets are not supported"
            ));
        }
        if thinking.get("budget_tokens").is_some_and(|v| !v.is_null()) {
            return Err("Explicit Claude thinking token budgets are not supported by OpenAI; use adaptive thinking with the provider reasoning effort".into());
        }
    }
    if let Some(stop_sequences) = request.get("stop_sequences").filter(|v| !v.is_null()) {
        let arr = stop_sequences
            .as_array()
            .ok_or_else(|| "Field 'stop_sequences' must be an array of strings".to_string())?;
        for item in arr {
            if !item.is_string() {
                return Err("Every entry in 'stop_sequences' must be a string".to_string());
            }
        }
        if is_responses && !arr.is_empty() {
            return Err("OpenAI Responses API does not support 'stop_sequences'".to_string());
        }
    }
    if let Some(output_config) = request.get("output_config").filter(|v| !v.is_null()) {
        let obj = output_config
            .as_object()
            .ok_or_else(|| "Field 'output_config' must be a JSON object".to_string())?;
        if let Some(effort) = obj.get("effort").filter(|v| !v.is_null()) {
            if !effort.is_string() {
                return Err("Field 'output_config.effort' must be a string".to_string());
            }
        }
    }
    if let Some(container) = request.get("container").filter(|v| !v.is_null()) {
        let _ = container;
        return Err("Anthropic 'container' parameter has no equivalent on OpenAI Messages adapter".to_string());
    }
    Ok(())
}

/// Strictly parses an upstream tool call `arguments` string into a JSON object.
///
/// Explicitly distinguishes `"{}"` (valid empty JSON object) from empty or
/// whitespace-only strings, which MUST NOT be fabricated into `{}`.
pub(super) fn parse_tool_arguments_object(raw: &str) -> Result<Value, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(
            "Upstream tool call 'arguments' is empty or whitespace-only; refusing to fabricate '{}'"
                .to_string(),
        );
    }
    let input = serde_json::from_str::<Value>(trimmed)
        .map_err(|err| format!("Upstream returned invalid tool arguments JSON: {err}"))?;
    if !input.is_object() {
        return Err("Upstream tool arguments JSON must be an object".to_string());
    }
    Ok(input)
}

/// Strictly validates the raw JSON value of an upstream tool call's `arguments` field,
/// distinguishing missing, `null`, non-string, empty/whitespace, malformed JSON,
/// and non-object JSON before accepting valid object JSON (including explicit `"{}"`).
pub(super) fn parse_tool_arguments_value(raw: Option<&Value>) -> Result<(&str, Value), String> {
    let value = raw.ok_or_else(|| "Upstream tool call is missing 'arguments' field".to_string())?;
    if value.is_null() {
        return Err("Upstream tool call 'arguments' is null".to_string());
    }
    let raw_str = value
        .as_str()
        .ok_or_else(|| "Upstream tool call 'arguments' must be a JSON string".to_string())?;
    let parsed = parse_tool_arguments_object(raw_str)?;
    Ok((raw_str, parsed))
}

pub(super) fn check_tool_argument_size_budget(
    tool_len: usize,
    request_total_bytes: &mut usize,
    added_bytes: usize,
) -> Result<(), String> {
    if tool_len
        .checked_add(added_bytes)
        .is_none_or(|len| len > MAX_STREAMED_TOOL_ARGUMENT_BYTES)
    {
        return Err(format!(
            "Tool arguments exceed per-tool limit of {MAX_STREAMED_TOOL_ARGUMENT_BYTES} bytes"
        ));
    }
    let next_total = request_total_bytes
        .checked_add(added_bytes)
        .filter(|len| *len <= MAX_TOTAL_TOOL_ARGUMENT_BYTES)
        .ok_or_else(|| {
            format!(
                "Cumulative tool arguments exceed request limit of {MAX_TOTAL_TOOL_ARGUMENT_BYTES} bytes"
            )
        })?;
    *request_total_bytes = next_total;
    Ok(())
}

pub(super) fn append_bounded_tool_arguments(
    target: &mut String,
    request_total_bytes: &mut usize,
    fragment: &str,
) -> Result<(), String> {
    if fragment.is_empty() {
        return Ok(());
    }
    check_tool_argument_size_budget(target.len(), request_total_bytes, fragment.len())?;
    target.push_str(fragment);
    Ok(())
}

#[inline]
fn json_escaped_char_len(ch: char) -> usize {
    match ch {
        '"' | '\\' | '\u{0008}' | '\u{000C}' | '\n' | '\r' | '\t' => 2,
        '\u{0000}'..='\u{001F}' => 6,
        _ => ch.len_utf8(),
    }
}

/// Returns the end byte offset (guaranteed on a UTF-8 char boundary, `> start`)
/// for the next `input_json_delta` chunk of `raw[start..]`, keeping the outer
/// JSON-escaped `partial_json` payload within `target_encoded_bytes`.
pub(super) fn next_tool_arg_chunk_end(
    raw: &str,
    start: usize,
    target_encoded_bytes: usize,
) -> usize {
    let slice = &raw[start..];
    if slice.is_empty() {
        return start;
    }
    let budget = target_encoded_bytes.max(16);
    let mut encoded = 0usize;
    for (rel_idx, ch) in slice.char_indices() {
        let ch_encoded = json_escaped_char_len(ch);
        if encoded.saturating_add(ch_encoded) > budget && rel_idx > 0 {
            return start + rel_idx;
        }
        encoded = encoded.saturating_add(ch_encoded);
    }
    raw.len()
}

pub(super) struct PendingToolCall {
    pub(super) anthropic_index: usize,
    pub(super) id: String,
    pub(super) name: String,
    pub(super) args: String,
    pub(super) offset: usize,
    pub(super) started: bool,
}

/// Lazily emits validated tool calls (`content_block_start`, chunked `input_json_delta`,
/// `content_block_stop`) followed by terminal events (`message_delta`, `message_stop`)
/// one SSE `Event` at a time so large tool batches do not multiply peak memory.
#[derive(Default)]
pub(super) struct PendingToolEmitter {
    tools: VecDeque<PendingToolCall>,
    terminal_events: VecDeque<Event>,
}

#[derive(serde::Serialize)]
struct InputJsonDeltaBody<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    partial_json: &'a str,
}

#[derive(serde::Serialize)]
struct ContentBlockDeltaPayload<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    index: usize,
    delta: InputJsonDeltaBody<'a>,
}

impl PendingToolEmitter {
    pub(super) fn push_tool(&mut self, anthropic_index: usize, id: String, name: String, args: String) {
        self.tools.push_back(PendingToolCall {
            anthropic_index,
            id,
            name,
            args,
            offset: 0,
            started: false,
        });
    }

    pub(super) fn push_terminal_event(&mut self, event: Event) {
        self.terminal_events.push_back(event);
    }

    pub(super) fn is_empty(&self) -> bool {
        self.tools.is_empty() && self.terminal_events.is_empty()
    }

    pub(super) fn clear(&mut self) {
        self.tools.clear();
        self.terminal_events.clear();
    }

    pub(super) fn next_event(&mut self) -> Result<Option<Event>, String> {
        if let Some(front) = self.tools.front_mut() {
            if !front.started {
                front.started = true;
                let event = Event::default()
                    .event("content_block_start")
                    .json_data(json!({
                        "type": "content_block_start",
                        "index": front.anthropic_index,
                        "content_block": {
                            "type": "tool_use",
                            "id": front.id,
                            "name": front.name,
                            "input": {}
                        }
                    }))
                    .map_err(|err| err.to_string())?;
                return Ok(Some(event));
            }
            if front.offset < front.args.len() {
                let end = next_tool_arg_chunk_end(
                    &front.args,
                    front.offset,
                    TOOL_ARGS_SSE_CHUNK_TARGET_BYTES,
                );
                let chunk = &front.args[front.offset..end];
                front.offset = end;
                let payload = ContentBlockDeltaPayload {
                    kind: "content_block_delta",
                    index: front.anthropic_index,
                    delta: InputJsonDeltaBody {
                        kind: "input_json_delta",
                        partial_json: chunk,
                    },
                };
                let event = Event::default()
                    .event("content_block_delta")
                    .json_data(&payload)
                    .map_err(|err| err.to_string())?;
                return Ok(Some(event));
            }
            let finished = self.tools.pop_front().unwrap();
            let idx = finished.anthropic_index;
            // Drop `finished.args` immediately after closing the block to release memory.
            drop(finished);
            let event = Event::default()
                .event("content_block_stop")
                .json_data(json!({"type": "content_block_stop", "index": idx}))
                .map_err(|err| err.to_string())?;
            return Ok(Some(event));
        }
        Ok(self.terminal_events.pop_front())
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(super) fn drain_into(&mut self, out: &mut Vec<Event>) -> Result<(), String> {
        while let Some(event) = self.next_event()? {
            out.push(event);
        }
        Ok(())
    }
}

/// Byte-accurate incremental SSE frame decoder.
///
/// Buffers raw bytes until `\n` so multi-byte UTF-8 characters split across
/// arbitrary network chunks are always decoded as complete UTF-8 sequences.
#[derive(Default)]
pub(super) struct SseFrameDecoder {
    line_buf: Vec<u8>,
    event_name: Option<String>,
    data_lines: Vec<String>,
    data_bytes: usize,
}

pub(super) struct SseFrame {
    pub(super) event: Option<String>,
    pub(super) data: String,
}

impl SseFrameDecoder {
    pub(super) fn clear(&mut self) {
        self.line_buf.clear();
        self.line_buf.shrink_to_fit();
        self.event_name = None;
        self.data_lines.clear();
        self.data_lines.shrink_to_fit();
        self.data_bytes = 0;
    }

    pub(super) fn push_bytes(&mut self, bytes: &[u8]) -> Result<Vec<SseFrame>, String> {
        let mut frames = Vec::new();
        let mut cursor = 0;
        while let Some(rel_nl) = bytes[cursor..].iter().position(|b| *b == b'\n') {
            let nl = cursor + rel_nl;
            if let Err(err) = self.extend_line_buf(&bytes[cursor..nl]) {
                self.clear();
                return Err(err);
            }
            let mut raw_line = std::mem::take(&mut self.line_buf);
            if raw_line.last() == Some(&b'\r') {
                raw_line.pop();
            }
            let line = match String::from_utf8(raw_line) {
                Ok(s) => s,
                Err(err) => {
                    self.clear();
                    return Err(format!("Invalid UTF-8 in upstream SSE stream: {err}"));
                }
            };
            if let Err(err) = self.process_line(&line, &mut frames) {
                self.clear();
                return Err(err);
            }
            cursor = nl + 1;
        }
        if let Err(err) = self.extend_line_buf(&bytes[cursor..]) {
            self.clear();
            return Err(err);
        }
        Ok(frames)
    }

    pub(super) fn finish(&mut self) -> Result<Vec<SseFrame>, String> {
        let mut frames = Vec::new();
        if !self.line_buf.is_empty() {
            let mut raw_line = std::mem::take(&mut self.line_buf);
            if raw_line.last() == Some(&b'\r') {
                raw_line.pop();
            }
            let line = match String::from_utf8(raw_line) {
                Ok(s) => s,
                Err(err) => {
                    self.clear();
                    return Err(format!(
                        "Invalid UTF-8 at end of upstream SSE stream: {err}"
                    ));
                }
            };
            if let Err(err) = self.process_line(&line, &mut frames) {
                self.clear();
                return Err(err);
            }
        }
        self.flush(&mut frames);
        Ok(frames)
    }

    fn extend_line_buf(&mut self, slice: &[u8]) -> Result<(), String> {
        if self
            .line_buf
            .len()
            .checked_add(slice.len())
            .is_none_or(|len| len > MAX_UPSTREAM_SSE_LINE_BYTES)
        {
            return Err(format!(
                "Upstream SSE line exceeds {MAX_UPSTREAM_SSE_LINE_BYTES} bytes"
            ));
        }
        self.line_buf.extend_from_slice(slice);
        Ok(())
    }

    fn process_line(&mut self, line: &str, frames: &mut Vec<SseFrame>) -> Result<(), String> {
        if line.is_empty() {
            self.flush(frames);
            return Ok(());
        }
        if line.starts_with(':') {
            return Ok(());
        }
        if let Some(rest) = line.strip_prefix("event:") {
            let name = rest.strip_prefix(' ').unwrap_or(rest).trim();
            self.event_name = (!name.is_empty()).then(|| name.to_owned());
            return Ok(());
        }
        if let Some(rest) = line.strip_prefix("data:") {
            let data = rest.strip_prefix(' ').unwrap_or(rest);
            let sep = usize::from(!self.data_lines.is_empty());
            if self
                .data_bytes
                .checked_add(sep)
                .and_then(|n| n.checked_add(data.len()))
                .is_none_or(|len| len > MAX_UPSTREAM_SSE_EVENT_BYTES)
            {
                return Err(format!(
                    "Upstream SSE event exceeds {MAX_UPSTREAM_SSE_EVENT_BYTES} bytes"
                ));
            }
            self.data_bytes += sep + data.len();
            self.data_lines.push(data.to_owned());
        }
        Ok(())
    }

    fn flush(&mut self, frames: &mut Vec<SseFrame>) {
        if !self.data_lines.is_empty() {
            // Avoid an extra full-frame allocation/copy for the common single-line SSE frame.
            let data = if self.data_lines.len() == 1 {
                self.data_lines.pop().unwrap()
            } else {
                std::mem::take(&mut self.data_lines).join("\n")
            };
            frames.push(SseFrame {
                event: self.event_name.take(),
                data,
            });
            self.data_bytes = 0;
        } else {
            self.event_name = None;
        }
    }
}
