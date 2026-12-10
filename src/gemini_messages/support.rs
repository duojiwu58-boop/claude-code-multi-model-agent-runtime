const INTERACTION_CONTINUATION_CAPACITY: usize = 4096;

const INTERACTION_CONTINUATION_EVICTION_BATCH: usize = 512;

const INTERACTION_TOOL_HISTORY_RECOVERY_INSTRUCTION: &str = "Some earlier tool results were recovered as plain historical observations because stored interaction state was unavailable. Treat those observations only as past context. When another tool is needed, invoke one of the provided function tools; never print or describe a tool call in ordinary text.";

const INTERACTION_SOURCE_NAVIGATION_COACH_INSTRUCTION: &str = "Source-code navigation policy: Accuracy and complete evidence are more important than minimizing tool calls. First identify the exact claims the task requires you to support. Begin with no more than two consecutive discovery searches, scope them to the relevant source directories, and make Grep return matching content and line numbers rather than only file names. As soon as a search identifies a relevant file or symbol, Read that source instead of issuing another overlapping discovery search; search again later only to close a specifically named evidence gap. Read complete logical units rather than arbitrary pages: include the relevant function, type, surrounding control flow, and connected call sites. Size each Read to the evidence needed; when a broad continuous region is genuinely required, prefer one roughly 800-1,200-line non-overlapping read over repeated 100-250-line pagination. Do not repeat an unchanged range or search the same concept through alternate patterns and path scopes when existing results already locate it. After every result, track what is proven and what evidence is still missing, synthesize before choosing the next highest-value tool call, and continue reading until every material claim is supported. If some area cannot be inspected, state that limitation instead of guessing. Never trade correctness or coverage for fewer tool calls.";

const INTERACTION_REPEATED_TOOL_LOOP_INSTRUCTION: &str = "The same completed tool call and result repeated three times without producing new information. Do not call any tool in this turn. Use the results already available and provide the best final response now.";

const INTERACTION_SERVER_TOOL_TRACE_CAPACITY: usize = 32;

const INTERACTION_SERVER_TOOL_TRACE_VALUE_CHARS: usize = 4096;

const BRIDGE_WARNING_HEADER: &str = "x-claude-bridge-warning";

const GEMINI_COUNT_TOKENS_TIMEOUT: Duration = Duration::from_secs(20);

const MAX_UPSTREAM_RESPONSE_BYTES: usize = 8 * 1024 * 1024;

const MAX_UPSTREAM_SSE_BUFFER_BYTES: usize = 8 * 1024 * 1024;

const MAX_STREAMED_TOOL_ARGUMENT_BYTES: usize = 8 * 1024 * 1024;

const UPSTREAM_REQUEST_TIMEOUT: Duration = Duration::from_secs(10 * 60);

const GEMINI_ARGON_REASONING_TIMEOUT: Duration = Duration::from_secs(15 * 60);

const UPSTREAM_STREAM_IDLE_TIMEOUT: Duration = Duration::from_secs(2 * 60);

const GEMINI_FLEX_REQUEST_TIMEOUT: Duration = Duration::from_secs(20 * 60);

const GEMINI_FLEX_STREAM_IDLE_TIMEOUT: Duration = Duration::from_secs(20 * 60);

const COMPUTER_PROTOCOL_VERSION: &str = "gemini-computer-v1";

const DOCUMENT_PROTOCOL_VERSION: &str = "gemini-document-v1";

type InteractionContinuationState = RwLock<InteractionContinuationCache>;

#[derive(Clone)]
struct InteractionCallContinuation {
    interaction_id: String,
    name: String,
}

#[derive(Clone)]
pub(super) struct InteractionContinuationCache {
    calls: IndexMap<String, InteractionCallContinuation>,
    transcripts: IndexMap<String, String>,
    persistence_path: Option<PathBuf>,
    persistence_writer: Arc<std::sync::Mutex<()>>,
}

impl Default for InteractionContinuationCache {
    fn default() -> Self {
        Self {
            calls: IndexMap::new(),
            transcripts: IndexMap::new(),
            persistence_path: None,
            persistence_writer: Default::default(),
        }
    }
}

const RATE_LIMIT_RETRY_ATTEMPTS: u32 = 3;

const RATE_LIMIT_RETRY_BACKOFF_MILLIS: [u64; 3] = [500, 1_000, 2_000];

const RATE_LIMIT_RETRY_AFTER_CAP_SECS: u64 = 10;

/// DeepSeek enforces per-model concurrency (Pro 500, Flash 2500) with HTTP
/// 429. A shared bridge pools several peers onto one API account, so a burst
/// from one peer can exhaust the limit for everyone; retrying the 429 with
/// backoff keeps that burst from surfacing as failures. Honors Retry-After
/// when the upstream sends it.
fn rate_limit_retry_delay(
    attempt: u32,
    status_code: u16,
    retry_after_secs: Option<u64>,
) -> Option<Duration> {
    if status_code != StatusCode::TOO_MANY_REQUESTS.as_u16() || attempt >= RATE_LIMIT_RETRY_ATTEMPTS
    {
        return None;
    }
    if let Some(secs) = retry_after_secs {
        return Some(Duration::from_secs(
            secs.min(RATE_LIMIT_RETRY_AFTER_CAP_SECS),
        ));
    }
    Some(Duration::from_millis(
        RATE_LIMIT_RETRY_BACKOFF_MILLIS[attempt as usize],
    ))
}

async fn send_with_rate_limit_retry(
    build: impl Fn() -> reqwest::RequestBuilder,
    provider: &str,
) -> Result<reqwest::Response, reqwest::Error> {
    let mut attempt = 0;
    loop {
        let response = build().send().await?;
        let retry_after_secs = response
            .headers()
            .get("retry-after")
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.parse::<u64>().ok());
        let Some(delay) =
            rate_limit_retry_delay(attempt, response.status().as_u16(), retry_after_secs)
        else {
            return Ok(response);
        };
        warn!(
            provider,
            attempt = attempt + 1,
            retry_after_ms = delay.as_millis(),
            "Upstream rate limited (429); retrying with backoff"
        );
        drop(response);
        tokio::time::sleep(delay).await;
        attempt += 1;
    }
}

fn capability_gemini_builtin_tools(
    object: &Map<String, Value>,
    names: &[&str],
    default: Vec<Value>,
    file_name: &str,
) -> Result<Vec<Value>, String> {
    for name in names {
        let Some(value) = object.get(*name) else {
            continue;
        };
        let values = value.as_array().ok_or_else(|| {
            format!("Provider profile '{file_name}' capability '{name}' must be an array")
        })?;
        return values
            .iter()
            .map(|value| {
                let mut tool = if let Some(tool_type) = value.as_str() {
                    let tool_type = tool_type.trim();
                    if tool_type.is_empty() {
                        return Err(format!(
                            "Provider profile '{file_name}' capability '{name}' contains an empty tool type"
                        ));
                    }
                    if tool_type == "computer_use" {
                        json!({"type": tool_type, "environment": "browser", "enable_prompt_injection_detection": true})
                    } else {
                        json!({"type": tool_type})
                    }
                } else {
                    value.clone()
                };
                let tool_type = tool
                    .get("type")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .ok_or_else(|| {
                        format!(
                            "Provider profile '{file_name}' capability '{name}' entries must be strings or JSON objects with a non-empty 'type'"
                        )
                    })?;
                if !matches!(
                    tool_type,
                    "google_search"
                        | "url_context"
                        | "code_execution"
                        | "google_maps"
                        | "file_search"
                        | "computer_use"
                ) {
                    return Err(format!(
                        "Provider profile '{file_name}' capability '{name}' contains unsupported tool '{tool_type}' (expected google_search, url_context, code_execution, google_maps, file_search, or computer_use)"
                    ));
                }
                if tool_type == "computer_use" {
                    let environment = tool.get("environment").and_then(Value::as_str).unwrap_or("browser");
                    if !matches!(environment, "browser" | "desktop") {
                        return Err(format!("Provider profile '{file_name}' Computer Use environment must be browser or desktop"));
                    }
                    if tool.get("enable_prompt_injection_detection").and_then(Value::as_bool) != Some(true) {
                        return Err(format!("Provider profile '{file_name}' Computer Use must set enable_prompt_injection_detection to true"));
                    }
                    if tool.get("disabled_safety_policies").is_some() {
                        return Err(format!("Provider profile '{file_name}' may not set disabled_safety_policies in the Computer Use MVP"));
                    }
                    tool["enable_prompt_injection_detection"] = json!(true);
                }
                Ok(tool)
            })
            .collect();
    }
    Ok(default)
}

fn append_bounded_text(
    target: &mut String,
    fragment: &str,
    limit: usize,
    label: &str,
) -> Result<(), String> {
    if target
        .len()
        .checked_add(fragment.len())
        .is_none_or(|length| length > limit)
    {
        return Err(format!("{label} exceed the {limit}-byte limit"));
    }
    target.push_str(fragment);
    Ok(())
}

fn append_streamed_tool_arguments(target: &mut String, fragment: &str) -> Result<(), String> {
    append_bounded_text(
        target,
        fragment,
        MAX_STREAMED_TOOL_ARGUMENT_BYTES,
        "Streamed tool arguments",
    )
}

fn value_as_u64(value: &Value) -> Option<u64> {
    value
        .as_u64()
        .or_else(|| value.as_str().and_then(|value| value.parse::<u64>().ok()))
}

async fn read_response_bytes_limited(
    response: reqwest::Response,
    limit: usize,
) -> Result<Vec<u8>, String> {
    if response
        .content_length()
        .is_some_and(|length| length > limit as u64)
    {
        return Err(format!("Upstream response body exceeds {limit} bytes"));
    }

    let mut body = Vec::new();
    let mut stream = response.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|err| format!("Cannot read upstream response body: {err}"))?;

        if body.len().saturating_add(chunk.len()) > limit {
            return Err(format!("Upstream response body exceeds {limit} bytes"));
        }
        body.extend_from_slice(&chunk);
    }

    Ok(body)
}

async fn read_response_text_limited(response: reqwest::Response) -> Result<String, String> {
    let body = read_response_bytes_limited(response, MAX_UPSTREAM_RESPONSE_BYTES).await?;
    Ok(String::from_utf8_lossy(&body).into_owned())
}

async fn read_response_json_limited(response: reqwest::Response) -> Result<Value, String> {
    let body = read_response_bytes_limited(response, MAX_UPSTREAM_RESPONSE_BYTES).await?;
    serde_json::from_slice(&body).map_err(|err| format!("Invalid JSON in upstream response: {err}"))
}

/// Model IDs can carry routing suffixes such as "deepseek-v4-pro[1m]". Those
/// are transport details, not part of a presentable identity.
fn display_model_name(model: &str) -> String {
    if let Some(bracket_start) = model.find('[') {
        if model.ends_with(']') {
            let trimmed = model[..bracket_start].trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
    }
    model.to_string()
}

fn bound_tool_result_text(text: String, max_chars: Option<u64>) -> String {
    let Some(max_chars) = max_chars.and_then(|value| usize::try_from(value).ok()) else {
        return text;
    };
    let original_chars = text.chars().count();
    if original_chars <= max_chars {
        return text;
    }

    let original_lines = text.lines().count();
    let marker = format!(
        "\n\n[Bridge truncated oversized tool result: original {original_chars} chars across {original_lines} lines. Showing the beginning and end only. The complete result remains in Claude Code's local transcript. Re-run the tool with offset/limit or targeted search to inspect omitted evidence; do not treat omitted text as reviewed.]\n\n"
    );
    let marker_chars = marker.chars().count();
    if marker_chars >= max_chars {
        return marker.chars().take(max_chars).collect();
    }

    let excerpt_chars = max_chars - marker_chars;
    let head_chars = excerpt_chars / 2;
    let tail_chars = excerpt_chars - head_chars;
    let head: String = text.chars().take(head_chars).collect();
    let mut tail: Vec<char> = text.chars().rev().take(tail_chars).collect();
    tail.reverse();
    format!("{head}{marker}{}", tail.into_iter().collect::<String>())
}

fn sanitize_json_schema(schema: &mut Value) {
    let Value::Object(object) = schema else {
        return;
    };

    object.remove("$schema");
    object.remove("$id");
    object.remove("$comment");
    if object.contains_key("properties") && !object.contains_key("type") {
        object.insert("type".to_string(), json!("object"));
    }

    for key in ["properties", "$defs", "definitions"] {
        if let Some(children) = object.get_mut(key).and_then(Value::as_object_mut) {
            for child in children.values_mut() {
                sanitize_json_schema(child);
            }
        }
    }
    if let Some(items) = object.get_mut("items") {
        match items {
            Value::Array(items) => {
                for item in items {
                    sanitize_json_schema(item);
                }
            }
            item => sanitize_json_schema(item),
        }
    }
    if let Some(additional_properties) = object.get_mut("additionalProperties") {
        if additional_properties.is_object() {
            sanitize_json_schema(additional_properties);
        }
    }
    for key in ["oneOf", "anyOf", "allOf"] {
        if let Some(children) = object.get_mut(key).and_then(Value::as_array_mut) {
            for child in children {
                sanitize_json_schema(child);
            }
        }
    }
}

fn push_anthropic_event(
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

fn value_to_text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Array(parts) => parts
            .iter()
            .filter_map(|part| {
                part.get("text")
                    .and_then(Value::as_str)
                    .or_else(|| part.get("content").and_then(Value::as_str))
            })
            .collect::<Vec<_>>()
            .join("\n"),
        Value::Object(object) => object
            .get("text")
            .or_else(|| object.get("content"))
            .map(value_to_text)
            .unwrap_or_else(|| value.to_string()),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

fn safe_error_message(value: &Value) -> String {
    value
        .pointer("/error/message")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .or_else(|| {
            value
                .get("error")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .or_else(|| {
            value
                .pointer("/detail/message")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .or_else(|| {
            value
                .get("detail")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .or_else(|| {
            value
                .pointer("/promptFeedback/blockReason")
                .and_then(Value::as_str)
                .map(|reason| {
                    format!(
                        "Gemini Safety Intercept: Request was blocked by safety guardrails (Reason: {reason})."
                    )
                })
        })
        .or_else(|| {
            value
                .get("message")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .unwrap_or_else(|| "Unknown upstream response".to_string())
}

#[derive(Default)]
struct SseDataDecoder {
    buffer: Vec<u8>,
    data_lines: Vec<String>,
    data_bytes: usize,
}

impl SseDataDecoder {
    fn push_bytes(&mut self, bytes: &[u8]) -> Result<Vec<String>, String> {
        let mut payloads = Vec::new();
        let mut cursor = 0;
        while let Some(relative_newline) = bytes[cursor..].iter().position(|byte| *byte == b'\n') {
            let newline = cursor + relative_newline;
            self.extend_buffer(&bytes[cursor..newline])?;
            let mut line_bytes = std::mem::take(&mut self.buffer);
            if line_bytes.last() == Some(&b'\r') {
                line_bytes.pop();
            }
            let line = String::from_utf8_lossy(&line_bytes);
            self.process_line(&line, &mut payloads)?;
            cursor = newline + 1;
        }
        self.extend_buffer(&bytes[cursor..])?;

        Ok(payloads)
    }

    fn finish(&mut self) -> Result<Vec<String>, String> {
        let mut payloads = Vec::new();
        if !self.buffer.is_empty() {
            let mut line_bytes = std::mem::take(&mut self.buffer);
            if line_bytes.last() == Some(&b'\r') {
                line_bytes.pop();
            }
            let line = String::from_utf8_lossy(&line_bytes);
            self.process_line(&line, &mut payloads)?;
        }
        self.flush_data(&mut payloads);
        Ok(payloads)
    }

    fn extend_buffer(&mut self, bytes: &[u8]) -> Result<(), String> {
        if self.buffer.len().saturating_add(bytes.len()) > MAX_UPSTREAM_SSE_BUFFER_BYTES {
            return Err(format!(
                "OpenAI-compatible SSE line exceeds {} bytes",
                MAX_UPSTREAM_SSE_BUFFER_BYTES
            ));
        }
        self.buffer.extend_from_slice(bytes);
        Ok(())
    }

    fn process_line(&mut self, line: &str, payloads: &mut Vec<String>) -> Result<(), String> {
        if line.is_empty() {
            self.flush_data(payloads);
            return Ok(());
        }
        if line.starts_with(':') {
            return Ok(());
        }
        if let Some(data) = line.strip_prefix("data:") {
            let data = data.strip_prefix(' ').unwrap_or(data);
            let separator_bytes = usize::from(!self.data_lines.is_empty());
            if self
                .data_bytes
                .saturating_add(separator_bytes)
                .saturating_add(data.len())
                > MAX_UPSTREAM_SSE_BUFFER_BYTES
            {
                return Err(format!(
                    "OpenAI-compatible SSE event exceeds {} bytes",
                    MAX_UPSTREAM_SSE_BUFFER_BYTES
                ));
            }
            self.data_bytes += separator_bytes + data.len();
            self.data_lines.push(data.to_string());
        }
        Ok(())
    }

    fn flush_data(&mut self, payloads: &mut Vec<String>) {
        if !self.data_lines.is_empty() {
            payloads.push(std::mem::take(&mut self.data_lines).join("\n"));
            self.data_bytes = 0;
        }
    }
}

fn parse_tool_arguments(arguments: &str) -> Result<Value, String> {
    parse_tool_arguments_with_json(arguments).map(|(input, _)| input)
}

fn parse_tool_arguments_with_json(arguments: &str) -> Result<(Value, String), String> {
    let arguments = if arguments.is_empty() {
        "{}"
    } else {
        arguments
    };
    let (input, normalized): (Value, String) = match serde_json::from_str(arguments) {
        Ok(input) => (input, arguments.to_string()),
        Err(original_error) => {
            let repaired = repair_tool_arguments_json(arguments).ok_or_else(|| {
                format!("Upstream returned invalid tool arguments JSON: {original_error}")
            })?;
            let input: Value = serde_json::from_str(&repaired).map_err(|_| {
                format!("Upstream returned invalid tool arguments JSON: {original_error}")
            })?;
            let normalized = input.to_string();
            (input, normalized)
        }
    };
    if !input.is_object() {
        return Err("Upstream tool arguments must be a JSON object".to_string());
    }
    Ok((input, normalized))
}

fn repair_tool_arguments_json(arguments: &str) -> Option<String> {
    let mut repaired = String::with_capacity(arguments.len() + 8);
    let mut expected_closers = Vec::new();
    let mut in_string = false;
    let mut escaped = false;

    for character in arguments.chars() {
        if in_string {
            if escaped {
                repaired.push(character);
                escaped = false;
                continue;
            }
            match character {
                '\\' => {
                    repaired.push(character);
                    escaped = true;
                }
                '"' => {
                    repaired.push(character);
                    in_string = false;
                }
                '\n' => repaired.push_str("\\n"),
                '\r' => repaired.push_str("\\r"),
                '\t' => repaired.push_str("\\t"),
                character if character.is_control() => {
                    use std::fmt::Write as _;
                    write!(&mut repaired, "\\u{:04x}", character as u32).ok()?;
                }
                _ => repaired.push(character),
            }
            continue;
        }

        match character {
            '"' => {
                repaired.push(character);
                in_string = true;
            }
            '{' => {
                repaired.push(character);
                expected_closers.push('}');
            }
            '[' => {
                repaired.push(character);
                expected_closers.push(']');
            }
            '}' | ']' => {
                if expected_closers.pop() != Some(character) {
                    return None;
                }
                while repaired.ends_with(char::is_whitespace) {
                    repaired.pop();
                }
                if repaired.ends_with(',') {
                    repaired.pop();
                }
                repaired.push(character);
            }
            _ => repaired.push(character),
        }
    }

    // Never invent the end of a string: that can materially change a tool
    // argument. Closing structurally balanced containers is deterministic.
    if in_string || escaped {
        return None;
    }
    while let Some(closer) = expected_closers.pop() {
        while repaired.ends_with(char::is_whitespace) {
            repaired.pop();
        }
        if repaired.ends_with(',') {
            repaired.pop();
        }
        repaired.push(closer);
    }
    (repaired != arguments).then_some(repaired)
}

fn usage_token(usage: &Value, fields: &[&str]) -> Option<u64> {
    fields
        .iter()
        .find_map(|field| usage.get(*field).and_then(value_as_u64))
}

fn anthropic_stream_error_event(message: &str) -> Event {
    Event::default().event("error").data(
        json!({
            "type": "error",
            "error": {
                "type": "api_error",
                "message": message
            }
        })
        .to_string(),
    )
}

fn is_gemini_37_or_newer_flash_model(model: &str) -> bool {
    let model = normalized_gemini_model_name(model);
    let Some(rest) = model.strip_prefix("gemini-") else {
        return false;
    };
    let Some((version, variant)) = rest.split_once('-') else {
        return false;
    };
    if variant != "flash" && !variant.starts_with("flash-") {
        return false;
    }

    let mut version_parts = version.split('.');
    let (Some(major), Some(minor), None) = (
        version_parts
            .next()
            .and_then(|part| part.parse::<u64>().ok()),
        version_parts
            .next()
            .and_then(|part| part.parse::<u64>().ok()),
        version_parts.next(),
    ) else {
        return false;
    };
    major > 3 || (major == 3 && minor >= 7)
}
