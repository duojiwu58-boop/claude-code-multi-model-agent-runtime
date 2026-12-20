#[cfg_attr(not(test), allow(dead_code))]
pub(super) fn build_responses_request(
    profile: &ProviderProfile,
    request: &Value,
    stream: bool,
    for_count_tokens: bool,
) -> Result<Value, String> {
    build_responses_request_with_meta(profile, request, stream, for_count_tokens)
        .map(|(wire, _)| wire)
}

pub(super) fn build_responses_request_with_meta(
    profile: &ProviderProfile,
    request: &Value,
    stream: bool,
    for_count_tokens: bool,
) -> Result<(Value, RequestBuildMeta), String> {
    validate_unsupported_top_level_fields(request, true)?;
    let caps = profile.openai_capabilities();
    let mut meta = RequestBuildMeta::default();

    let messages_raw = request
        .get("messages")
        .and_then(Value::as_array)
        .filter(|m| !m.is_empty())
        .ok_or_else(|| "Missing required non-empty array field 'messages'".to_string())?;

    let mut input_items = Vec::new();
    if let Some(system) = extract_system_prompt(request)? {
        input_items.push(developer_item(&system));
    }
    for msg in messages_raw {
        let obj = msg
            .as_object()
            .ok_or_else(|| "Each message in 'messages' must be a JSON object".to_string())?;
        let role = obj
            .get("role")
            .and_then(Value::as_str)
            .ok_or_else(|| "Message is missing string field 'role'".to_string())?;
        let content = obj.get("content").unwrap_or(&Value::Null);
        match role {
            "user" => translate_user_message_for_responses(content, &mut input_items)?,
            "assistant" => translate_assistant_message_for_responses(content, &mut input_items)?,
            "system" => {
                if let Some(text) = extract_system_prompt(&json!({"system":content}))? {
                    input_items.push(developer_item(&text));
                }
            }
            other => {
                return Err(format!(
                    "Unsupported message role '{other}'; expected 'user', 'assistant' or 'system'"
                ))
            }
        }
    }

    let mut body = Map::new();
    body.insert("model".into(), json!(profile.model));
    body.insert("input".into(), Value::Array(input_items));

    let tools = extract_tools(request)?;
    if !tools.is_empty() {
        let translated: Vec<Value> = tools
            .into_iter()
            .map(|tool| {
                let mut item = Map::new();
                item.insert("type".into(), json!("function"));
                item.insert("name".into(), json!(tool.name));
                if let Some(desc) = tool.description {
                    item.insert("description".into(), json!(desc));
                }
                item.insert("parameters".into(), tool.input_schema);
                item.insert("strict".into(), json!(tool.strict.unwrap_or(false)));
                Value::Object(item)
            })
            .collect();
        body.insert("tools".into(), Value::Array(translated));
    }

    let (tool_choice, disable_parallel) = extract_tool_choice(request)?;
    if let Some(choice) = tool_choice {
        let mapped = match choice {
            ToolChoiceSpec::Auto => json!("auto"),
            ToolChoiceSpec::Required => json!("required"),
            ToolChoiceSpec::NoneChoice => json!("none"),
            ToolChoiceSpec::Function(name) => json!({"type": "function", "name": name}),
        };
        body.insert("tool_choice".into(), mapped);
    }
    if let Some(disable) = disable_parallel {
        body.insert("parallel_tool_calls".into(), json!(!disable));
    }

    // Structured Outputs: map Anthropic output_config.format -> Responses text.format.
    // Preserved in count_tokens as /v1/responses/input_tokens supports `text`.
    if let Some(structured) = extract_structured_output(request, &caps, &profile.model)? {
        meta.structured_output = true;
        body.insert(
            "text".into(),
            json!({ "format": structured.to_responses_text_format() }),
        );
    }

    if !for_count_tokens {
        profile.apply_reasoning_effort(&mut body);
        body.insert("stream".into(), json!(stream));
        body.insert("store".into(), json!(false));
        // Request encrypted reasoning state for stateless multi-turn replay.
        body.insert("include".into(), json!(["reasoning.encrypted_content"]));
        if let Some(max_tokens) = request.get("max_tokens") {
            if !max_tokens.is_null() {
                let limit = max_tokens
                    .as_u64()
                    .filter(|v| *v > 0)
                    .ok_or_else(|| "Field 'max_tokens' must be a positive integer".to_string())?;
                let est_input = estimate_anthropic_input_tokens(request) as u64;
                let decision = resolve_output_budget(
                    limit,
                    profile,
                    &caps,
                    profile.effective_openai_effort(),
                    est_input,
                )?;
                meta.budget_expanded = decision.expanded;
                meta.budget_clamped = decision.clamped_to_model_limit;
                body.insert("max_output_tokens".into(), json!(decision.effective_max_output));
            }
        }
        if let Some(temp) = request.get("temperature").filter(|v| !v.is_null()) {
            if !temp.is_number() {
                return Err("Field 'temperature' must be a number".to_string());
            }
            if caps.supports_sampling_params {
                body.insert("temperature".into(), temp.clone());
            } else {
                meta.omitted_sampling_params = true;
            }
        }
        if let Some(top_p) = request.get("top_p").filter(|v| !v.is_null()) {
            if !top_p.is_number() {
                return Err("Field 'top_p' must be a number".to_string());
            }
            if caps.supports_sampling_params {
                body.insert("top_p".into(), top_p.clone());
            } else {
                meta.omitted_sampling_params = true;
            }
        }
        if meta.omitted_sampling_params {
            info!(
                model = %profile.model,
                family = caps.family_name(),
                "Omitted unsupported temperature/top_p sampling parameters for reasoning model"
            );
        }
    }

    Ok((Value::Object(body), meta))
}

fn translate_user_message_for_responses(
    content: &Value,
    input_items: &mut Vec<Value>,
) -> Result<(), String> {
    match content {
        Value::String(text) => {
            input_items.push(json!({
                "type": "message",
                "role": "user",
                "content": [{"type": "input_text", "text": text}]
            }));
            Ok(())
        }
        Value::Array(blocks) => {
            let mut emitted_any = false;
            let mut user_parts = Vec::new();
            for block in blocks {
                let obj = block
                    .as_object()
                    .ok_or_else(|| "User content block must be a JSON object".to_string())?;
                let kind = obj
                    .get("type")
                    .and_then(Value::as_str)
                    .ok_or_else(|| "User content block is missing string field 'type'".to_string())?;
                match kind {
                    "text" => {
                        let text = obj
                            .get("text")
                            .and_then(Value::as_str)
                            .ok_or_else(|| "Text block is missing string field 'text'".to_string())?;
                        user_parts.push(json!({"type": "input_text", "text": text}));
                    }
                    "image" => {
                        let url = anthropic_image_to_url(obj)?;
                        user_parts.push(json!({"type": "input_image", "image_url": url}));
                    }
                    "tool_result" => {
                        if !user_parts.is_empty() {
                            input_items.push(json!({
                                "type": "message",
                                "role": "user",
                                "content": std::mem::take(&mut user_parts)
                            }));
                        }
                        let call_id = obj
                            .get("tool_use_id")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .ok_or_else(|| {
                                "tool_result block is missing non-empty 'tool_use_id'".to_string()
                            })?;
                        let is_error = obj
                            .get("is_error")
                            .and_then(Value::as_bool)
                            .unwrap_or(false);
                        let output = extract_responses_tool_result_output(
                            obj.get("content").unwrap_or(&Value::Null),
                            is_error,
                        )?;
                        input_items.push(json!({
                            "type": "function_call_output",
                            "call_id": call_id,
                            "output": output
                        }));
                        emitted_any = true;
                    }
                    other => {
                        return Err(format!(
                            "Unsupported user content block type '{other}' for OpenAI Responses"
                        ))
                    }
                }
            }
            if !user_parts.is_empty() {
                input_items.push(json!({
                    "type": "message",
                    "role": "user",
                    "content": user_parts
                }));
                emitted_any = true;
            }
            if !emitted_any {
                return Err("User message contains no content blocks".to_string());
            }
            Ok(())
        }
        _ => Err("User message 'content' must be a string or an array of content blocks".to_string()),
    }
}

fn extract_responses_tool_result_output(content: &Value, is_error: bool) -> Result<Value, String> {
    match content {
        Value::Null => Ok(json!(if is_error { "[tool_error]" } else { "" })),
        Value::String(s) => {
            if is_error {
                if s.is_empty() {
                    Ok(json!("[tool_error]"))
                } else {
                    Ok(json!(format!("[tool_error]\n{s}")))
                }
            } else {
                Ok(json!(s))
            }
        }
        Value::Array(blocks) => {
            let mut texts = Vec::new();
            let mut rich_parts = Vec::new();
            let mut has_image = false;
            for block in blocks {
                let obj = block
                    .as_object()
                    .ok_or_else(|| "tool_result content item must be a JSON object".to_string())?;
                let kind = obj
                    .get("type")
                    .and_then(Value::as_str)
                    .ok_or_else(|| {
                        "tool_result content item is missing string field 'type'".to_string()
                    })?;
                match kind {
                    "text" => {
                        let text = obj
                            .get("text")
                            .and_then(Value::as_str)
                            .ok_or_else(|| {
                                "tool_result text block is missing string field 'text'".to_string()
                            })?;
                        texts.push(text.to_owned());
                        rich_parts.push(json!({"type": "input_text", "text": text}));
                    }
                    "image" => {
                        let url = anthropic_image_to_url(obj)?;
                        has_image = true;
                        rich_parts.push(json!({"type": "input_image", "image_url": url}));
                    }
                    other => {
                        return Err(format!(
                            "OpenAI Responses function_call_output does not support tool_result block type '{other}'"
                        ))
                    }
                }
            }
            if has_image {
                if is_error {
                    rich_parts.insert(0, json!({"type": "input_text", "text": "[tool_error]"}));
                }
                Ok(Value::Array(rich_parts))
            } else {
                let joined = texts.join("\n");
                if is_error {
                    if joined.is_empty() {
                        Ok(json!("[tool_error]"))
                    } else {
                        Ok(json!(format!("[tool_error]\n{joined}")))
                    }
                } else {
                    Ok(json!(joined))
                }
            }
        }
        _ => Err(
            "tool_result 'content' must be a string, null, or an array of content blocks"
                .to_string(),
        ),
    }
}

fn translate_assistant_message_for_responses(
    content: &Value,
    input_items: &mut Vec<Value>,
) -> Result<(), String> {
    match content {
        Value::String(text) => {
            input_items.push(json!({
                "type": "message",
                "role": "assistant",
                "content": [{"type": "output_text", "text": text}]
            }));
            Ok(())
        }
        Value::Array(blocks) => {
            // Preserve exact interleaved order between assistant text and function_call items.
            let mut message_parts = Vec::new();
            let mut emitted_any = false;
            for block in blocks {
                let obj = block
                    .as_object()
                    .ok_or_else(|| "Assistant content block must be a JSON object".to_string())?;
                let kind = obj
                    .get("type")
                    .and_then(Value::as_str)
                    .ok_or_else(|| {
                        "Assistant content block is missing string field 'type'".to_string()
                    })?;
                match kind {
                    "text" => {
                        let text = obj
                            .get("text")
                            .and_then(Value::as_str)
                            .ok_or_else(|| {
                                "Assistant text block is missing string field 'text'".to_string()
                            })?;
                        if !text.is_empty() {
                            message_parts.push(json!({"type": "output_text", "text": text}));
                        }
                    }
                    "thinking" | "redacted_thinking" => {}
                    "tool_use" => {
                        if !message_parts.is_empty() {
                            input_items.push(json!({
                                "type": "message",
                                "role": "assistant",
                                "content": std::mem::take(&mut message_parts)
                            }));
                        }
                        let call_id = obj
                            .get("id")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .ok_or_else(|| {
                                "Assistant tool_use block is missing non-empty 'id'".to_string()
                            })?;
                        let name = obj
                            .get("name")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .ok_or_else(|| {
                                "Assistant tool_use block is missing non-empty 'name'".to_string()
                            })?;
                        let input = obj
                            .get("input")
                            .filter(|v| v.is_object())
                            .ok_or_else(|| {
                                format!("Assistant tool_use '{name}' is missing object 'input'")
                            })?;
                        let arguments = serde_json::to_string(input)
                            .map_err(|err| format!("Cannot serialize tool_use input: {err}"))?;
                        input_items.push(json!({
                            "type": "function_call",
                            "call_id": call_id,
                            "name": name,
                            "arguments": arguments
                        }));
                        emitted_any = true;
                    }
                    other => {
                        return Err(format!(
                            "Unsupported assistant content block type '{other}' for OpenAI Responses"
                        ))
                    }
                }
            }
            if !message_parts.is_empty() {
                input_items.push(json!({
                    "type": "message",
                    "role": "assistant",
                    "content": message_parts
                }));
                emitted_any = true;
            }
            if !emitted_any {
                if blocks.iter().any(|block| {
                    matches!(
                        block["type"].as_str(),
                        Some("thinking" | "redacted_thinking")
                    )
                }) {
                    return Ok(());
                }
                return Err("Assistant message contains no supported content blocks".to_string());
            }
            Ok(())
        }
        _ => Err(
            "Assistant message 'content' must be a string or an array of content blocks"
                .to_string(),
        ),
    }
}

fn map_responses_usage(usage: Option<&Value>) -> Value {
    let input_tokens = usage
        .and_then(|u| u.get("input_tokens").and_then(Value::as_u64))
        .unwrap_or(0);
    let output_tokens = usage
        .and_then(|u| u.get("output_tokens").and_then(Value::as_u64))
        .unwrap_or(0);
    let mut map = Map::new();
    map.insert("input_tokens".into(), json!(input_tokens));
    map.insert("output_tokens".into(), json!(output_tokens));
    if let Some(cached) = usage
        .and_then(|u| u.pointer("/input_tokens_details/cached_tokens"))
        .and_then(Value::as_u64)
    {
        let cached = cached.min(input_tokens);
        map.insert("input_tokens".into(), json!(input_tokens - cached));
        map.insert("cache_read_input_tokens".into(), json!(cached));
    }
    Value::Object(map)
}

pub(super) struct TranslatedResponseDetail {
    pub(super) message: Value,
    pub(super) response_model: Option<String>,
    pub(super) usage_metrics: OpenAiUsageMetrics,
    pub(super) returned_reasoning_items: usize,
    pub(super) tool_call_count: usize,
    pub(super) has_visible_text: bool,
    pub(super) saw_truncated_tool: bool,
    pub(super) truncation_reason: Option<&'static str>,
}

pub(super) fn translate_responses_response(
    model: &str,
    upstream: &Value,
) -> Result<Value, String> {
    translate_responses_response_detailed(model, upstream).map(|detail| detail.message)
}

pub(super) fn translate_responses_response_detailed(
    model: &str,
    upstream: &Value,
) -> Result<TranslatedResponseDetail, String> {
    if upstream.get("error").is_some_and(|v| !v.is_null()) {
        return Err(safe_error_message(upstream));
    }
    let status = upstream.get("status").and_then(Value::as_str);
    if status == Some("failed") {
        return Err(safe_error_message(upstream));
    }
    if status == Some("cancelled") {
        return Err("Upstream OpenAI response was cancelled".to_string());
    }
    if matches!(status, Some("queued" | "in_progress")) {
        return Err("Upstream returned an unfinished response to synchronous generation".into());
    }
    if !upstream.get("output").is_some_and(Value::is_array)
        && !upstream.get("output_text").is_some_and(Value::is_string)
    {
        return Err("Upstream Responses payload is missing output".into());
    }
    let incomplete_reason = upstream
        .pointer("/incomplete_details/reason")
        .and_then(Value::as_str);
    if status == Some("incomplete")
        && !matches!(incomplete_reason, Some("max_output_tokens" | "content_filter"))
    {
        let reason = incomplete_reason.unwrap_or("unspecified reason");
        return Err(format!("Upstream OpenAI response was incomplete: {reason}"));
    }

    let is_max_tokens =
        status == Some("incomplete") && incomplete_reason == Some("max_output_tokens");
    let is_content_filter =
        status == Some("incomplete") && incomplete_reason == Some("content_filter");

    enum OutputEntry {
        Text(Value),
        Tool(Value),
    }

    let mut entries = Vec::new();
    let mut saw_refusal = false;
    let mut saw_truncated_tool = false;
    let mut returned_reasoning_items = 0usize;

    if let Some(output) = upstream.get("output").and_then(Value::as_array) {
        for item in output {
            match item.get("type").and_then(Value::as_str) {
                Some("reasoning") => {
                    returned_reasoning_items += 1;
                }
                Some("message") => {
                    if let Some(parts) = item.get("content").and_then(Value::as_array) {
                        for part in parts {
                            match part.get("type").and_then(Value::as_str) {
                                Some("output_text" | "text") => {
                                    if let Some(text) = part
                                        .get("text")
                                        .and_then(Value::as_str)
                                        .filter(|s| !s.is_empty())
                                    {
                                        entries.push(OutputEntry::Text(
                                            json!({"type": "text", "text": text}),
                                        ));
                                    }
                                }
                                Some("refusal") => {
                                    saw_refusal = true;
                                    if let Some(text) = part
                                        .get("refusal")
                                        .or_else(|| part.get("text"))
                                        .and_then(Value::as_str)
                                        .filter(|s| !s.is_empty())
                                    {
                                        entries.push(OutputEntry::Text(
                                            json!({"type": "text", "text": text}),
                                        ));
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                }
                Some("function_call") => {
                    let item_status = item.get("status").and_then(Value::as_str);
                    let item_incomplete = matches!(item_status, Some("in_progress" | "incomplete"));
                    let name = item
                        .get("name")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty());
                    if item_incomplete || name.is_none() {
                        if is_max_tokens || is_content_filter {
                            saw_truncated_tool = true;
                            continue;
                        }
                        if name.is_none() {
                            return Err(
                                "Upstream Responses function_call item is missing 'name'"
                                    .to_string(),
                            );
                        }
                        return Err(
                            "Upstream Responses returned an incomplete function_call in a completed response"
                                .to_string(),
                        );
                    }
                    let name = name.unwrap();
                    let call_id = item
                        .get("call_id")
                        .or_else(|| item.get("id"))
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned)
                        .unwrap_or_else(|| format!("toolu_{}", Uuid::new_v4().simple()));
                    let args_raw = item
                        .get("arguments")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    match parse_tool_arguments_object(args_raw) {
                        Ok(input) => {
                            entries.push(OutputEntry::Tool(json!({
                                "type": "tool_use",
                                "id": call_id,
                                "name": name,
                                "input": input
                            })));
                        }
                        Err(err) => {
                            // If truncated by max_output_tokens (and not marked completed),
                            // drop the incomplete tool call instead of turning it into 502 or {}.
                            if is_max_tokens && item_status != Some("completed") {
                                saw_truncated_tool = true;
                            } else {
                                return Err(err);
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    } else if let Some(text) = upstream
        .get("output_text")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        entries.push(OutputEntry::Text(json!({"type": "text", "text": text})));
    }

    // Never return a partial parallel tool batch when max_output_tokens / content_filter
    // truncated a tool call: keep all completed valid text and drop the incomplete batch.
    let drop_tools = (is_max_tokens || is_content_filter) && saw_truncated_tool;
    let mut content = Vec::with_capacity(entries.len());
    let mut tool_call_count = 0usize;
    let mut has_visible_text = false;
    for entry in entries {
        match entry {
            OutputEntry::Text(block) => {
                has_visible_text = true;
                content.push(block);
            }
            OutputEntry::Tool(block) => {
                if !drop_tools {
                    tool_call_count += 1;
                    content.push(block);
                }
            }
        }
    }

    let has_tool_use = tool_call_count > 0;
    let (stop_reason, truncation_reason) = if is_max_tokens {
        ("max_tokens", Some("max_output_tokens"))
    } else if is_content_filter {
        ("refusal", Some("content_filter"))
    } else if saw_refusal {
        ("refusal", None)
    } else if has_tool_use {
        ("tool_use", None)
    } else {
        ("end_turn", None)
    };

    let id = upstream
        .get("id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| format!("msg_{}", Uuid::new_v4().simple()));
    let response_model = upstream
        .get("model")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let usage_metrics = OpenAiUsageMetrics::from_responses_usage(upstream.get("usage"));

    let message = json!({
        "id": id,
        "type": "message",
        "role": "assistant",
        "model": response_model.as_deref().unwrap_or(model),
        "content": content,
        "stop_reason": stop_reason,
        "stop_sequence": Value::Null,
        "usage": map_responses_usage(upstream.get("usage"))
    });

    Ok(TranslatedResponseDetail {
        message,
        response_model,
        usage_metrics,
        returned_reasoning_items,
        tool_call_count,
        has_visible_text,
        saw_truncated_tool,
        truncation_reason,
    })
}

struct OpenResponsesTextBlock {
    anthropic_index: usize,
    closed: bool,
    text: String,
}

/// Buffered until the terminal response event so incomplete/truncated tool calls
/// are never prematurely emitted as executable `tool_use` blocks or fabricated as `{}`.
struct OpenResponsesToolBlock {
    call_id: String,
    name: String,
    item_id: Option<String>,
    accumulated_args: String,
    done_seen: bool,
    item_incomplete: bool,
    item_completed_status: bool,
}

impl OpenResponsesToolBlock {
    fn merge_final_args(&mut self, final_args: Option<&str>) -> Result<(), String> {
        if let Some(args) = final_args {
            let suffix = args
                .strip_prefix(&self.accumulated_args)
                .ok_or("Final tool arguments disagree with previously streamed arguments")?;
            if !suffix.is_empty() {
                if self.done_seen {
                    return Err("Tool arguments changed after the call ended".into());
                }
                append_bounded_arguments(&mut self.accumulated_args, suffix)?;
            }
        }
        self.done_seen = true;
        Ok(())
    }
}

pub(super) struct ResponsesStreamTranslator {
    replay: Option<ResponsesReplay>,
    message_id: String,
    model: String,
    response_model: Option<String>,
    next_content_index: usize,
    text_blocks: IndexMap<(usize, usize), OpenResponsesTextBlock>,
    tool_blocks: IndexMap<usize, OpenResponsesToolBlock>,
    seen_sequence_numbers: std::collections::HashSet<u64>,
    has_tool_use: bool,
    saw_refusal: bool,
    saw_truncated_tool: bool,
    returned_reasoning_items: usize,
    tool_call_count: usize,
    emitted_visible_text: bool,
    first_event_ms: Option<u64>,
    first_text_ms: Option<u64>,
    started_at: Instant,
    final_stop_reason: Option<String>,
    truncation_reason: Option<&'static str>,
    store_outcome: Option<&'static str>,
    usage: Option<Value>,
    finished: bool,
    errored: bool,
}

impl ResponsesStreamTranslator {
    pub(super) fn new(model: String) -> Self {
        Self {
            replay: None,
            message_id: format!("msg_{}", Uuid::new_v4().simple()),
            model,
            response_model: None,
            next_content_index: 0,
            text_blocks: IndexMap::new(),
            tool_blocks: IndexMap::new(),
            seen_sequence_numbers: std::collections::HashSet::new(),
            has_tool_use: false,
            saw_refusal: false,
            saw_truncated_tool: false,
            returned_reasoning_items: 0,
            tool_call_count: 0,
            emitted_visible_text: false,
            first_event_ms: None,
            first_text_ms: None,
            started_at: Instant::now(),
            final_stop_reason: None,
            truncation_reason: None,
            store_outcome: None,
            usage: None,
            finished: false,
            errored: false,
        }
    }

    pub(super) fn start_events(&self) -> Result<Vec<Event>, String> {
        let mut events = Vec::new();
        push_anthropic_event(
            &mut events,
            "message_start",
            json!({
                "type": "message_start",
                "message": {
                    "id": self.message_id,
                    "type": "message",
                    "role": "assistant",
                    "model": self.model,
                    "content": [],
                    "stop_reason": Value::Null,
                    "stop_sequence": Value::Null,
                    "usage": {
                        "input_tokens": 0,
                        "output_tokens": 0
                    }
                }
            }),
        )?;
        Ok(events)
    }

    pub(super) fn process_frame(&mut self, frame: &SseFrame) -> Result<Vec<Event>, String> {
        if self.finished || self.errored {
            return Ok(Vec::new());
        }
        let payload = frame.data.trim();
        if payload.is_empty() || payload == "[DONE]" {
            return Ok(Vec::new());
        }
        let event: Value = serde_json::from_str(payload)
            .map_err(|err| format!("Invalid JSON in upstream Responses SSE event: {err}"))?;
        if self.first_event_ms.is_none() {
            self.first_event_ms = Some(self.started_at.elapsed().as_millis() as u64);
        }
        // Deduplicate exact repeated SSE events carrying the same sequence_number
        // without rejecting out-of-order deliveries.
        if let Some(seq) = event.get("sequence_number").and_then(Value::as_u64) {
            if self.seen_sequence_numbers.len() < 65_536 && !self.seen_sequence_numbers.insert(seq)
            {
                return Ok(Vec::new());
            }
        }
        if self.response_model.is_none() {
            if let Some(m) = event
                .pointer("/response/model")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                self.response_model = Some(m.to_owned());
            }
        }
        let event_type = event
            .get("type")
            .and_then(Value::as_str)
            .or(frame.event.as_deref())
            .unwrap_or_default();

        let mut events = Vec::new();
        match event_type {
            "response.created" | "response.in_progress" => {}
            "response.output_item.added" => {
                let output_index = event
                    .get("output_index")
                    .and_then(Value::as_u64)
                    .and_then(|v| usize::try_from(v).ok())
                    .unwrap_or(0);
                if let Some(item) = event.get("item") {
                    if item.get("type").and_then(Value::as_str) == Some("function_call") {
                        self.register_tool_block(output_index, item)?;
                    }
                }
            }
            "response.content_part.added" => {
                let output_index = event
                    .get("output_index")
                    .and_then(Value::as_u64)
                    .and_then(|v| usize::try_from(v).ok())
                    .unwrap_or(0);
                let content_index = event
                    .get("content_index")
                    .and_then(Value::as_u64)
                    .and_then(|v| usize::try_from(v).ok())
                    .unwrap_or(0);
                if let Some(part) = event.get("part") {
                    match part.get("type").and_then(Value::as_str) {
                        Some("output_text" | "text") => {
                            let existing_text = self
                                .text_blocks
                                .get(&(output_index, content_index))
                                .map(|b| b.text.clone());
                            if existing_text.is_none() {
                                self.ensure_text_block(output_index, content_index, &mut events)?;
                            }
                            if let Some(text) = part
                                .get("text")
                                .and_then(Value::as_str)
                                .filter(|s| !s.is_empty())
                            {
                                let prev = existing_text.as_deref().unwrap_or("");
                                if let Some(suffix) = text.strip_prefix(prev) {
                                    if !suffix.is_empty() {
                                        self.append_text(
                                            output_index,
                                            content_index,
                                            suffix,
                                            &mut events,
                                        )?;
                                    }
                                }
                            }
                        }
                        Some("refusal") => {
                            self.saw_refusal = true;
                            if let Some(text) = part
                                .get("refusal")
                                .or_else(|| part.get("text"))
                                .and_then(Value::as_str)
                                .filter(|s| !s.is_empty())
                            {
                                let prev = self
                                    .text_blocks
                                    .get(&(output_index, content_index))
                                    .map(|b| b.text.as_str())
                                    .unwrap_or("");
                                if let Some(suffix) = text.strip_prefix(prev) {
                                    if !suffix.is_empty() {
                                        self.append_text(
                                            output_index,
                                            content_index,
                                            suffix,
                                            &mut events,
                                        )?;
                                    }
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
            "response.output_text.delta" | "response.refusal.delta" => {
                self.saw_refusal |= event_type == "response.refusal.delta";
                let output_index = event
                    .get("output_index")
                    .and_then(Value::as_u64)
                    .and_then(|v| usize::try_from(v).ok())
                    .unwrap_or(0);
                let content_index = event
                    .get("content_index")
                    .and_then(Value::as_u64)
                    .and_then(|v| usize::try_from(v).ok())
                    .unwrap_or(0);
                if let Some(delta) = event
                    .get("delta")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    self.append_text(output_index, content_index, delta, &mut events)?;
                }
            }
            "response.output_text.done" | "response.refusal.done" | "response.content_part.done" => {
                self.saw_refusal |= event_type == "response.refusal.done"
                    || event.pointer("/part/type").and_then(Value::as_str) == Some("refusal");
                let output_index = event
                    .get("output_index")
                    .and_then(Value::as_u64)
                    .and_then(|v| usize::try_from(v).ok())
                    .unwrap_or(0);
                let content_index = event
                    .get("content_index")
                    .and_then(Value::as_u64)
                    .and_then(|v| usize::try_from(v).ok())
                    .unwrap_or(0);
                let final_text = event
                    .get("text")
                    .or_else(|| event.get("refusal"))
                    .or_else(|| event.pointer("/part/text"))
                    .or_else(|| event.pointer("/part/refusal"))
                    .and_then(Value::as_str);
                if let Some(text) = final_text {
                    let previous = self
                        .text_blocks
                        .get(&(output_index, content_index))
                        .map(|block| block.text.as_str())
                        .unwrap_or("");
                    let suffix = text
                        .strip_prefix(previous)
                        .ok_or("Final text disagrees with previously streamed text")?;
                    if !suffix.is_empty() {
                        self.append_text(output_index, content_index, suffix, &mut events)?;
                    }
                }
                if let Some(block) = self.text_blocks.get_mut(&(output_index, content_index)) {
                    if !block.closed {
                        push_anthropic_event(
                            &mut events,
                            "content_block_stop",
                            json!({"type": "content_block_stop", "index": block.anthropic_index}),
                        )?;
                        block.closed = true;
                    }
                }
            }
            "response.function_call_arguments.delta" => {
                let output_index = self.resolve_tool_output_index(&event)?;
                if let Some(delta) = event
                    .get("delta")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    let block = self.tool_blocks.get_mut(&output_index).ok_or_else(|| {
                        format!(
                            "Received function_call_arguments.delta for unknown output_index {output_index}"
                        )
                    })?;
                    if block.done_seen {
                        return Err("Tool arguments changed after the call ended".into());
                    }
                    append_bounded_arguments(&mut block.accumulated_args, delta)?;
                }
            }
            "response.function_call_arguments.done" => {
                let output_index = self.resolve_tool_output_index(&event)?;
                let event_args = event.get("arguments").and_then(Value::as_str);
                if let Some(block) = self.tool_blocks.get_mut(&output_index) {
                    block.merge_final_args(event_args)?;
                }
            }
            "response.output_item.done" => {
                let output_index = event
                    .get("output_index")
                    .and_then(Value::as_u64)
                    .and_then(|v| usize::try_from(v).ok())
                    .unwrap_or(0);
                if let Some(item) = event.get("item") {
                    match item.get("type").and_then(Value::as_str) {
                        Some("reasoning") => {
                            self.returned_reasoning_items += 1;
                        }
                        Some("message") => {
                            if let Some(parts) = item.get("content").and_then(Value::as_array) {
                                for (content_index, part) in parts.iter().enumerate() {
                                    let kind = part.get("type").and_then(Value::as_str);
                                    let text = match kind {
                                        Some("output_text" | "text") => {
                                            part.get("text").and_then(Value::as_str)
                                        }
                                        Some("refusal") => {
                                            self.saw_refusal = true;
                                            part.get("refusal")
                                                .or_else(|| part.get("text"))
                                                .and_then(Value::as_str)
                                        }
                                        _ => None,
                                    };
                                    if let Some(full) = text.filter(|s| !s.is_empty()) {
                                        let prev = self
                                            .text_blocks
                                            .get(&(output_index, content_index))
                                            .map(|b| b.text.as_str())
                                            .unwrap_or("");
                                        if let Some(suffix) = full.strip_prefix(prev) {
                                            if !suffix.is_empty() {
                                                self.append_text(
                                                    output_index,
                                                    content_index,
                                                    suffix,
                                                    &mut events,
                                                )?;
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        Some("function_call") => {
                            if !self.tool_blocks.contains_key(&output_index) {
                                self.register_tool_block(output_index, item)?;
                            }
                            if let Some(block) = self.tool_blocks.get_mut(&output_index) {
                                let item_status = item.get("status").and_then(Value::as_str);
                                if matches!(item_status, Some("in_progress" | "incomplete")) {
                                    block.item_incomplete = true;
                                } else if item_status == Some("completed") {
                                    block.item_completed_status = true;
                                }
                                let args = item.get("arguments").and_then(Value::as_str);
                                block.merge_final_args(args)?;
                            }
                        }
                        _ => {}
                    }
                }
                for ((o_idx, _), block) in &mut self.text_blocks {
                    if *o_idx == output_index && !block.closed {
                        push_anthropic_event(
                            &mut events,
                            "content_block_stop",
                            json!({"type": "content_block_stop", "index": block.anthropic_index}),
                        )?;
                        block.closed = true;
                    }
                }
            }
            "response.completed" => {
                if let Some(usage) = event.pointer("/response/usage").filter(|v| v.is_object()) {
                    self.usage = Some(usage.clone());
                }
                // Fallback when upstream provides authoritative content only inside response.completed.
                if let Some(output) = event.pointer("/response/output").and_then(Value::as_array) {
                    if self.returned_reasoning_items == 0 {
                        self.returned_reasoning_items = output
                            .iter()
                            .filter(|item| item["type"] == "reasoning")
                            .count();
                    }
                    if self.text_blocks.is_empty() && self.tool_blocks.is_empty() {
                        for (output_index, item) in output.iter().enumerate() {
                            match item.get("type").and_then(Value::as_str) {
                                Some("message") => {
                                    if let Some(parts) =
                                        item.get("content").and_then(Value::as_array)
                                    {
                                        for (c_idx, part) in parts.iter().enumerate() {
                                            match part.get("type").and_then(Value::as_str) {
                                                Some("output_text" | "text") => {
                                                    if let Some(text) = part
                                                        .get("text")
                                                        .and_then(Value::as_str)
                                                        .filter(|s| !s.is_empty())
                                                    {
                                                        self.append_text(
                                                            output_index,
                                                            c_idx,
                                                            text,
                                                            &mut events,
                                                        )?;
                                                    }
                                                }
                                                Some("refusal") => {
                                                    self.saw_refusal = true;
                                                    if let Some(text) = part
                                                        .get("refusal")
                                                        .or_else(|| part.get("text"))
                                                        .and_then(Value::as_str)
                                                        .filter(|s| !s.is_empty())
                                                    {
                                                        self.append_text(
                                                            output_index,
                                                            c_idx,
                                                            text,
                                                            &mut events,
                                                        )?;
                                                    }
                                                }
                                                _ => {}
                                            }
                                        }
                                    }
                                }
                                Some("function_call") => {
                                    self.register_tool_block(output_index, item)?;
                                    if let Some(block) = self.tool_blocks.get_mut(&output_index) {
                                        block.done_seen = true;
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                }
                self.close_all_open_blocks(&mut events, false)?;
                let stop_reason = if self.has_tool_use {
                    "tool_use"
                } else if self.saw_refusal {
                    "refusal"
                } else {
                    "end_turn"
                };
                self.emit_terminal_stop(stop_reason, &mut events)?;
            }
            "response.incomplete" => {
                if let Some(usage) = event.pointer("/response/usage").filter(|v| v.is_object()) {
                    self.usage = Some(usage.clone());
                }
                if self.returned_reasoning_items == 0 {
                    if let Some(output) =
                        event.pointer("/response/output").and_then(Value::as_array)
                    {
                        self.returned_reasoning_items = output
                            .iter()
                            .filter(|item| item["type"] == "reasoning")
                            .count();
                    }
                }
                let reason = event
                    .pointer("/response/incomplete_details/reason")
                    .and_then(Value::as_str);
                match reason {
                    Some("max_output_tokens") => {
                        self.truncation_reason = Some("max_output_tokens");
                        self.close_all_open_blocks(&mut events, true)?;
                        self.emit_terminal_stop("max_tokens", &mut events)?;
                    }
                    Some("content_filter") => {
                        self.truncation_reason = Some("content_filter");
                        self.close_all_open_blocks(&mut events, true)?;
                        self.emit_terminal_stop("refusal", &mut events)?;
                    }
                    other => {
                        self.errored = true;
                        let detail = other.unwrap_or("unspecified reason");
                        return Err(format!("Upstream OpenAI Responses stream incomplete: {detail}"));
                    }
                }
            }
            "response.cancelled" => {
                self.errored = true;
                return Err("Upstream OpenAI Responses stream was cancelled".to_string());
            }
            "response.failed" | "error" => {
                self.errored = true;
                let msg = event
                    .pointer("/response/error/message")
                    .and_then(Value::as_str)
                    .map(sanitize_error_text)
                    .unwrap_or_else(|| safe_error_message(&event));
                return Err(msg);
            }
            _ => {}
        }

        if let Some(replay) = &mut self.replay {
            if let Some(outcome) = replay.observe_stream(&event, event_type, &self.model) {
                self.store_outcome = Some(outcome);
            }
        }
        Ok(events)
    }

    pub(super) fn finish_eof(&mut self) -> Result<Vec<Event>, String> {
        if self.finished || self.errored {
            return Ok(Vec::new());
        }
        self.errored = true;
        Err("Upstream OpenAI Responses stream ended unexpectedly before completion".to_string())
    }

    fn ensure_text_block(
        &mut self,
        output_index: usize,
        content_index: usize,
        events: &mut Vec<Event>,
    ) -> Result<usize, String> {
        if let Some(block) = self.text_blocks.get(&(output_index, content_index)) {
            if block.closed {
                return Err("Text changed after the content block ended".into());
            }
            return Ok(block.anthropic_index);
        }
        let idx = self.next_content_index;
        self.next_content_index += 1;
        self.text_blocks.insert(
            (output_index, content_index),
            OpenResponsesTextBlock {
                anthropic_index: idx,
                closed: false,
                text: String::new(),
            },
        );
        push_anthropic_event(
            events,
            "content_block_start",
            json!({
                "type": "content_block_start",
                "index": idx,
                "content_block": {"type": "text", "text": ""}
            }),
        )?;
        Ok(idx)
    }

    fn append_text(
        &mut self,
        output_index: usize,
        content_index: usize,
        text: &str,
        events: &mut Vec<Event>,
    ) -> Result<(), String> {
        if text.is_empty() {
            return Ok(());
        }
        let idx = self.ensure_text_block(output_index, content_index, events)?;
        if self.first_text_ms.is_none() {
            self.first_text_ms = Some(self.started_at.elapsed().as_millis() as u64);
        }
        self.emitted_visible_text = true;
        self.text_blocks
            .get_mut(&(output_index, content_index))
            .unwrap()
            .text
            .push_str(text);
        push_anthropic_event(
            events,
            "content_block_delta",
            json!({
                "type": "content_block_delta", "index": idx,
                "delta": {"type": "text_delta", "text": text}
            }),
        )
    }

    fn register_tool_block(&mut self, output_index: usize, item: &Value) -> Result<(), String> {
        if self.tool_blocks.contains_key(&output_index) {
            return Ok(());
        }
        let call_id = item
            .get("call_id")
            .or_else(|| item.get("id"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| format!("toolu_{}", Uuid::new_v4().simple()));
        let name = item
            .get("name")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "Upstream Responses function_call item is missing 'name'".to_string())?;
        let item_id = item
            .get("id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let initial_args = item
            .get("arguments")
            .and_then(Value::as_str)
            .unwrap_or("");
        let item_status = item.get("status").and_then(Value::as_str);

        let mut accumulated_args = String::new();
        if !initial_args.is_empty() {
            append_bounded_arguments(&mut accumulated_args, initial_args)?;
        }

        self.tool_blocks.insert(
            output_index,
            OpenResponsesToolBlock {
                call_id,
                name: name.to_owned(),
                item_id,
                accumulated_args,
                done_seen: false,
                item_incomplete: matches!(item_status, Some("in_progress" | "incomplete")),
                item_completed_status: item_status == Some("completed"),
            },
        );
        Ok(())
    }

    fn resolve_tool_output_index(&self, event: &Value) -> Result<usize, String> {
        if let Some(output_index) = event
            .get("output_index")
            .and_then(Value::as_u64)
            .and_then(|v| usize::try_from(v).ok())
        {
            if self.tool_blocks.contains_key(&output_index) {
                return Ok(output_index);
            }
        }
        if let Some(item_id) = event.get("item_id").and_then(Value::as_str) {
            if let Some((idx, _)) = self
                .tool_blocks
                .iter()
                .find(|(_, block)| block.item_id.as_deref() == Some(item_id))
            {
                return Ok(*idx);
            }
        }
        Err("Upstream function_call_arguments event references an unknown tool call item".to_string())
    }

    fn close_all_open_blocks(
        &mut self,
        events: &mut Vec<Event>,
        truncated: bool,
    ) -> Result<(), String> {
        let mut to_close: Vec<usize> = Vec::new();
        for block in self.text_blocks.values_mut() {
            if !block.closed {
                block.closed = true;
                to_close.push(block.anthropic_index);
            }
        }
        to_close.sort_unstable();
        for idx in to_close {
            push_anthropic_event(
                events,
                "content_block_stop",
                json!({"type": "content_block_stop", "index": idx}),
            )?;
        }

        if self.tool_blocks.is_empty() {
            return Ok(());
        }

        let mut ordered_indices: Vec<usize> = self.tool_blocks.keys().copied().collect();
        ordered_indices.sort_unstable();

        if truncated {
            // Check whether ANY tool block is incomplete/truncated.
            let any_truncated = ordered_indices.iter().any(|idx| {
                let b = &self.tool_blocks[idx];
                b.item_incomplete
                    || (b.accumulated_args.trim().is_empty() && !b.done_seen)
                    || parse_tool_arguments_object(&b.accumulated_args).is_err()
            });
            if any_truncated {
                // Never emit unvalidated/partial tools or fabricate `{}` on truncation.
                self.saw_truncated_tool = true;
                self.has_tool_use = false;
                self.tool_call_count = 0;
                return Ok(());
            }
        } else {
            // Completed response: validate EVERY tool block strictly before emitting any.
            for idx in &ordered_indices {
                let b = &self.tool_blocks[idx];
                if b.item_incomplete && !b.item_completed_status {
                    return Err(
                        "Upstream Responses returned an incomplete function_call in a completed response"
                            .to_string(),
                    );
                }
                parse_tool_arguments_object(&b.accumulated_args)?;
            }
        }

        for idx in ordered_indices {
            let block = &self.tool_blocks[&idx];
            let anthropic_index = self.next_content_index;
            self.next_content_index += 1;
            let partial_json = if block.accumulated_args.trim().is_empty() {
                "{}"
            } else {
                block.accumulated_args.as_str()
            };
            push_anthropic_event(
                events,
                "content_block_start",
                json!({
                    "type": "content_block_start",
                    "index": anthropic_index,
                    "content_block": {
                        "type": "tool_use",
                        "id": block.call_id,
                        "name": block.name,
                        "input": {}
                    }
                }),
            )?;
            push_anthropic_event(
                events,
                "content_block_delta",
                json!({
                    "type": "content_block_delta",
                    "index": anthropic_index,
                    "delta": {
                        "type": "input_json_delta",
                        "partial_json": partial_json
                    }
                }),
            )?;
            push_anthropic_event(
                events,
                "content_block_stop",
                json!({"type": "content_block_stop", "index": anthropic_index}),
            )?;
            self.has_tool_use = true;
            self.tool_call_count += 1;
        }
        Ok(())
    }

    fn emit_terminal_stop(
        &mut self,
        stop_reason: &str,
        events: &mut Vec<Event>,
    ) -> Result<(), String> {
        self.final_stop_reason = Some(stop_reason.to_owned());
        push_anthropic_event(
            events,
            "message_delta",
            json!({
                "type": "message_delta",
                "delta": {
                    "stop_reason": stop_reason,
                    "stop_sequence": Value::Null
                },
                "usage": map_responses_usage(self.usage.as_ref())
            }),
        )?;
        push_anthropic_event(events, "message_stop", json!({"type": "message_stop"}))?;
        self.finished = true;
        Ok(())
    }
}
