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
                meta.requested_max_tokens = Some(limit);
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

    let mut wire = Value::Object(body);
    if !for_count_tokens {
        let est_input = estimate_wire_input_tokens(&wire);
        meta.estimated_input_tokens = Some(est_input);
        meta.long_context_warning = caps
            .long_context_threshold
            .is_some_and(|threshold| est_input > threshold);
        if let Some(limit) = meta.requested_max_tokens {
            let decision = resolve_output_budget(
                limit,
                profile,
                &caps,
                profile.effective_openai_effort(),
                est_input,
            )?;
            meta.apply_budget_decision(decision, est_input);
            wire.as_object_mut().unwrap().insert(
                "max_output_tokens".into(),
                json!(decision.effective_max_output),
            );
        }
    }

    Ok((wire, meta))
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
    let is_abnormal_truncation = is_max_tokens || is_content_filter;

    enum OutputEntry {
        Text(Value),
        Tool(Value),
    }

    let mut entries = Vec::new();
    let mut saw_refusal = false;
    let mut saw_truncated_tool = false;
    let mut returned_reasoning_items = 0usize;
    let mut total_tool_arg_bytes = 0usize;
    let mut tool_items_seen = 0usize;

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
                    // Strict safety policy: on max_output_tokens or content_filter,
                    // discard the entire tool batch even if some tool calls look complete.
                    if is_abnormal_truncation {
                        saw_truncated_tool = true;
                        continue;
                    }
                    tool_items_seen += 1;
                    if tool_items_seen > MAX_BUFFERED_TOOL_BLOCKS {
                        return Err(format!(
                            "Upstream Responses returned more than {MAX_BUFFERED_TOOL_BLOCKS} tool calls"
                        ));
                    }
                    let item_status = item.get("status").and_then(Value::as_str);
                    if matches!(
                        item_status,
                        Some("in_progress" | "incomplete" | "failed" | "cancelled")
                    ) {
                        return Err(
                            "Upstream Responses returned an incomplete function_call in a completed response"
                                .to_string(),
                        );
                    }
                    let name = item
                        .get("name")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .ok_or_else(|| {
                            "Upstream Responses function_call item is missing 'name'".to_string()
                        })?;
                    let call_id = item
                        .get("call_id")
                        .or_else(|| item.get("id"))
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned)
                        .unwrap_or_else(|| format!("toolu_{}", Uuid::new_v4().simple()));
                    let (raw_args, input) = parse_tool_arguments_value(item.get("arguments"))?;
                    check_tool_argument_size_budget(0, &mut total_tool_arg_bytes, raw_args.len())?;
                    entries.push(OutputEntry::Tool(json!({
                        "type": "tool_use",
                        "id": call_id,
                        "name": name,
                        "input": input
                    })));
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
                if !is_abnormal_truncation {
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ToolLifecycleState {
    InProgress,
    Incomplete,
    Completed,
}

/// Buffered until the terminal response event so incomplete/truncated tool calls
/// are never prematurely emitted as executable `tool_use` blocks or fabricated as `{}`.
struct OpenResponsesToolBlock {
    call_id: Option<String>,
    name: Option<String>,
    item_id: Option<String>,
    accumulated_args: String,
    args_present: bool,
    args_was_null: bool,
    args_finalized: bool,
    state: ToolLifecycleState,
    explicit_in_progress: bool,
}

impl OpenResponsesToolBlock {
    fn merge_final_args(
        &mut self,
        final_args: Option<&str>,
        total_bytes: &mut usize,
    ) -> Result<(), String> {
        if let Some(args) = final_args {
            if self.args_finalized {
                if args != self.accumulated_args {
                    return Err(
                        "Final tool arguments disagree with previously finalized arguments"
                            .to_string(),
                    );
                }
                return Ok(());
            }
            let suffix = args
                .strip_prefix(&self.accumulated_args)
                .ok_or("Final tool arguments disagree with previously streamed arguments")?;
            if !suffix.is_empty() {
                append_bounded_tool_arguments(&mut self.accumulated_args, total_bytes, suffix)?;
            }
            self.args_present = true;
            self.args_finalized = true;
        } else {
            self.args_finalized = true;
        }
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
    total_tool_arg_bytes: usize,
    pending_emitter: PendingToolEmitter,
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
            total_tool_arg_bytes: 0,
            pending_emitter: PendingToolEmitter::default(),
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

    pub(super) fn next_pending_event(&mut self) -> Result<Option<Event>, String> {
        self.pending_emitter.next_event()
    }

    pub(super) fn has_pending_events(&self) -> bool {
        !self.pending_emitter.is_empty()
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

    #[cfg_attr(not(test), allow(dead_code))]
    pub(super) fn process_frame(&mut self, frame: &SseFrame) -> Result<Vec<Event>, String> {
        let mut events = self.process_frame_lazy(frame)?;
        self.pending_emitter.drain_into(&mut events)?;
        Ok(events)
    }

    pub(super) fn process_frame_lazy(&mut self, frame: &SseFrame) -> Result<Vec<Event>, String> {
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
        let res: Result<(), String> = (|| {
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
                                    self.ensure_text_block(
                                        output_index,
                                        content_index,
                                        &mut events,
                                    )?;
                                }
                                if let Some(text) = part
                                    .get("text")
                                    .and_then(Value::as_str)
                                    .filter(|s| !s.is_empty())
                                {
                                    let prev = existing_text.as_deref().unwrap_or("");
                                    let suffix = text.strip_prefix(prev).ok_or(
                                        "Content part text disagrees with previously streamed text",
                                    )?;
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
                                    let suffix = text.strip_prefix(prev).ok_or(
                                        "Refusal text disagrees with previously streamed text",
                                    )?;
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
                "response.output_text.done"
                | "response.refusal.done"
                | "response.content_part.done" => {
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
                    if let Some(raw_delta) = event.get("delta") {
                        if !raw_delta.is_null() {
                            let delta = raw_delta.as_str().ok_or_else(|| {
                                "Upstream function_call_arguments.delta 'delta' must be a string"
                                    .to_string()
                            })?;
                            let block = self.tool_blocks.get_mut(&output_index).ok_or_else(|| {
                                format!(
                                    "Received function_call_arguments.delta for unknown output_index {output_index}"
                                )
                            })?;
                            if block.args_finalized {
                                return Err("Tool arguments changed after the call ended".into());
                            }
                            block.args_present = true;
                            if !delta.is_empty() {
                                append_bounded_tool_arguments(
                                    &mut block.accumulated_args,
                                    &mut self.total_tool_arg_bytes,
                                    delta,
                                )?;
                            }
                        }
                    }
                }
                "response.function_call_arguments.done" => {
                    let output_index = self.resolve_tool_output_index(&event)?;
                    match event.get("arguments") {
                        None => {
                            if let Some(block) = self.tool_blocks.get_mut(&output_index) {
                                block.merge_final_args(None, &mut self.total_tool_arg_bytes)?;
                            }
                        }
                        Some(Value::String(s)) => {
                            if let Some(block) = self.tool_blocks.get_mut(&output_index) {
                                block.args_was_null = false;
                                block.merge_final_args(
                                    Some(s.as_str()),
                                    &mut self.total_tool_arg_bytes,
                                )?;
                            }
                        }
                        Some(Value::Null) => {
                            if let Some(block) = self.tool_blocks.get_mut(&output_index) {
                                if !block.args_present {
                                    block.args_was_null = true;
                                }
                                block.args_finalized = true;
                            }
                        }
                        Some(_) => {
                            return Err(
                                "Upstream function_call_arguments.done 'arguments' must be a string"
                                    .to_string(),
                            );
                        }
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
                                self.reconcile_message_item(output_index, item, &mut events)?;
                            }
                            Some("function_call") => {
                                self.reconcile_tool_item(output_index, item, true)?;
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
                    if event
                        .pointer("/response/error")
                        .is_some_and(|v| !v.is_null())
                    {
                        let msg = event
                            .pointer("/response/error/message")
                            .and_then(Value::as_str)
                            .map(sanitize_error_text)
                            .unwrap_or_else(|| safe_error_message(&event));
                        return Err(msg);
                    }
                    if let Some(resp_status) =
                        event.pointer("/response/status").and_then(Value::as_str)
                    {
                        if resp_status != "completed" {
                            return Err(format!(
                                "Upstream response.completed carried unexpected status '{resp_status}'"
                            ));
                        }
                    }
                    if let Some(usage) = event.pointer("/response/usage").filter(|v| v.is_object())
                    {
                        self.usage = Some(usage.clone());
                    }
                    // Always reconcile authoritative output from response.completed so missing
                    // final tools/text are included and conflicting updates are rejected.
                    if let Some(output) =
                        event.pointer("/response/output").and_then(Value::as_array)
                    {
                        self.returned_reasoning_items = output
                            .iter()
                            .filter(|item| item["type"] == "reasoning")
                            .count();
                        for (output_index, item) in output.iter().enumerate() {
                            match item.get("type").and_then(Value::as_str) {
                                Some("message") => {
                                    self.reconcile_message_item(output_index, item, &mut events)?;
                                }
                                Some("function_call") => {
                                    self.reconcile_tool_item(output_index, item, true)?;
                                }
                                _ => {}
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
                    if let Some(usage) = event.pointer("/response/usage").filter(|v| v.is_object())
                    {
                        self.usage = Some(usage.clone());
                    }
                    if let Some(output) =
                        event.pointer("/response/output").and_then(Value::as_array)
                    {
                        self.returned_reasoning_items = output
                            .iter()
                            .filter(|item| item["type"] == "reasoning")
                            .count();
                        if output
                            .iter()
                            .any(|item| item.get("type").and_then(Value::as_str) == Some("function_call"))
                        {
                            self.saw_truncated_tool = true;
                        }
                        if self.text_blocks.is_empty() {
                            for (output_index, item) in output.iter().enumerate() {
                                if item.get("type").and_then(Value::as_str) == Some("message") {
                                    let _ =
                                        self.reconcile_message_item(output_index, item, &mut events);
                                }
                            }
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
                            let detail = other.unwrap_or("unspecified reason");
                            return Err(format!(
                                "Upstream OpenAI Responses stream incomplete: {detail}"
                            ));
                        }
                    }
                }
                "response.cancelled" => {
                    return Err("Upstream OpenAI Responses stream was cancelled".to_string());
                }
                "response.failed" | "error" => {
                    let msg = event
                        .pointer("/response/error/message")
                        .and_then(Value::as_str)
                        .map(sanitize_error_text)
                        .unwrap_or_else(|| safe_error_message(&event));
                    return Err(msg);
                }
                _ => {}
            }
            Ok(())
        })();

        if let Err(err) = res {
            self.errored = true;
            self.tool_blocks.clear();
            self.pending_emitter.clear();
            self.total_tool_arg_bytes = 0;
            return Err(err);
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

    fn reconcile_message_item(
        &mut self,
        output_index: usize,
        item: &Value,
        events: &mut Vec<Event>,
    ) -> Result<(), String> {
        let Some(parts) = item.get("content").and_then(Value::as_array) else {
            return Ok(());
        };
        for (content_index, part) in parts.iter().enumerate() {
            let kind = part.get("type").and_then(Value::as_str);
            let text = match kind {
                Some("output_text" | "text") => part.get("text").and_then(Value::as_str),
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
                let suffix = full
                    .strip_prefix(prev)
                    .ok_or("Final message text disagrees with previously streamed text")?;
                if !suffix.is_empty() {
                    self.append_text(output_index, content_index, suffix, events)?;
                }
            }
        }
        Ok(())
    }

    fn find_existing_tool_index(&self, output_index: usize, item: &Value) -> Option<usize> {
        if self.tool_blocks.contains_key(&output_index) {
            return Some(output_index);
        }
        let item_id = item
            .get("id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty());
        let call_id = item
            .get("call_id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty());
        if let Some(iid) = item_id {
            if let Some((idx, _)) = self
                .tool_blocks
                .iter()
                .find(|(_, block)| block.item_id.as_deref() == Some(iid))
            {
                return Some(*idx);
            }
        }
        if let Some(cid) = call_id {
            if let Some((idx, _)) = self
                .tool_blocks
                .iter()
                .find(|(_, block)| block.call_id.as_deref() == Some(cid))
            {
                return Some(*idx);
            }
        }
        None
    }

    fn register_tool_block(&mut self, output_index: usize, item: &Value) -> Result<(), String> {
        self.reconcile_tool_item(output_index, item, false)
    }

    fn reconcile_tool_item(
        &mut self,
        output_index: usize,
        item: &Value,
        is_final: bool,
    ) -> Result<(), String> {
        let incoming_name = item
            .get("name")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty());
        let incoming_item_id = item
            .get("id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty());
        let incoming_call_id = item
            .get("call_id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty());
        let item_status = item.get("status").and_then(Value::as_str);
        if let Some(status) = item_status {
            if !matches!(status, "in_progress" | "incomplete" | "completed") {
                return Err(format!(
                    "Upstream Responses function_call carried unexpected status '{status}'"
                ));
            }
        }

        let incoming_args: Option<Option<&str>> = match item.get("arguments") {
            None => None,
            Some(Value::Null) => Some(None),
            Some(Value::String(s)) => Some(Some(s.as_str())),
            Some(_) => {
                return Err(
                    "Upstream Responses function_call 'arguments' must be a JSON string"
                        .to_string(),
                );
            }
        };

        if let Some(existing_idx) = self.find_existing_tool_index(output_index, item) {
            let block = self.tool_blocks.get_mut(&existing_idx).unwrap();
            if let Some(name) = incoming_name {
                if let Some(existing_name) = block.name.as_deref() {
                    if existing_name != name {
                        return Err(format!(
                            "Conflicting function_call name for output_index {existing_idx}"
                        ));
                    }
                } else {
                    block.name = Some(name.to_owned());
                }
            }
            if let Some(iid) = incoming_item_id {
                if let Some(existing) = block.item_id.as_deref() {
                    if existing != iid {
                        return Err(format!(
                            "Conflicting function_call id for output_index {existing_idx}"
                        ));
                    }
                } else {
                    block.item_id = Some(iid.to_owned());
                }
            }
            if let Some(cid) = incoming_call_id {
                if let Some(existing) = block.call_id.as_deref() {
                    if existing != cid {
                        return Err(format!(
                            "Conflicting function_call call_id for output_index {existing_idx}"
                        ));
                    }
                } else {
                    block.call_id = Some(cid.to_owned());
                }
            }

            if is_final {
                match item_status {
                    Some("completed") => {
                        block.state = ToolLifecycleState::Completed;
                        block.explicit_in_progress = false;
                    }
                    Some("in_progress" | "incomplete") => {
                        block.state = ToolLifecycleState::Incomplete;
                    }
                    None if block.state == ToolLifecycleState::InProgress => {
                        block.state = ToolLifecycleState::Completed;
                        block.explicit_in_progress = false;
                    }
                    _ => {}
                }
                match incoming_args {
                    Some(Some(args)) => {
                        block.args_was_null = false;
                        block.merge_final_args(Some(args), &mut self.total_tool_arg_bytes)?;
                    }
                    Some(None) => {
                        if !block.args_present {
                            block.args_was_null = true;
                        }
                        block.args_finalized = true;
                    }
                    None => {
                        block.args_finalized = true;
                    }
                }
            } else {
                // Duplicate output_item.added for same tool: verify arguments do not contradict.
                if let Some(Some(args)) = incoming_args {
                    if !args.is_empty() && args != block.accumulated_args {
                        let suffix = args.strip_prefix(&block.accumulated_args).ok_or(
                            "Duplicate function_call item disagrees with previously streamed arguments",
                        )?;
                        if block.args_finalized && !suffix.is_empty() {
                            return Err("Tool arguments changed after the call ended".into());
                        }
                        if !suffix.is_empty() {
                            append_bounded_tool_arguments(
                                &mut block.accumulated_args,
                                &mut self.total_tool_arg_bytes,
                                suffix,
                            )?;
                        }
                        block.args_present = true;
                        block.args_was_null = false;
                    }
                }
            }
            return Ok(());
        }

        if self.tool_blocks.len() >= MAX_BUFFERED_TOOL_BLOCKS {
            return Err(format!(
                "Upstream Responses exceeded maximum of {MAX_BUFFERED_TOOL_BLOCKS} buffered tool calls"
            ));
        }

        let mut accumulated_args = String::new();
        let (args_present, args_was_null) = match incoming_args {
            Some(Some(args)) => {
                if !args.is_empty() {
                    append_bounded_tool_arguments(
                        &mut accumulated_args,
                        &mut self.total_tool_arg_bytes,
                        args,
                    )?;
                }
                (true, false)
            }
            Some(None) => (false, true),
            None => (false, false),
        };

        let (state, explicit_in_progress) = match (is_final, item_status) {
            (_, Some("completed")) => (ToolLifecycleState::Completed, false),
            (_, Some("incomplete")) => (ToolLifecycleState::Incomplete, false),
            (true, Some("in_progress")) => (ToolLifecycleState::Incomplete, true),
            (false, Some("in_progress")) => (ToolLifecycleState::InProgress, true),
            (true, None) => (ToolLifecycleState::Completed, false),
            (false, None) => (ToolLifecycleState::InProgress, false),
            _ => unreachable!(),
        };

        self.tool_blocks.insert(
            output_index,
            OpenResponsesToolBlock {
                call_id: incoming_call_id.map(str::to_owned),
                name: incoming_name.map(str::to_owned),
                item_id: incoming_item_id.map(str::to_owned),
                accumulated_args,
                args_present,
                args_was_null,
                args_finalized: is_final,
                state,
                explicit_in_progress,
            },
        );
        Ok(())
    }

    fn resolve_tool_output_index(&self, event: &Value) -> Result<usize, String> {
        let event_item_id = event
            .get("item_id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty());
        if let Some(output_index) = event
            .get("output_index")
            .and_then(Value::as_u64)
            .and_then(|v| usize::try_from(v).ok())
        {
            if let Some(block) = self.tool_blocks.get(&output_index) {
                if let (Some(expected_id), Some(actual_id)) =
                    (block.item_id.as_deref(), event_item_id)
                {
                    if expected_id != actual_id {
                        return Err(format!(
                            "Conflicting item_id for output_index {output_index} in function_call_arguments event"
                        ));
                    }
                }
                return Ok(output_index);
            }
        }
        if let Some(item_id) = event_item_id {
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

        if truncated {
            // Strict safety policy (P0-2): on max_output_tokens or content_filter,
            // discard the entire buffered tool batch unconditionally.
            self.saw_truncated_tool = true;
            self.has_tool_use = false;
            self.tool_call_count = 0;
            self.tool_blocks.clear();
            self.total_tool_arg_bytes = 0;
            return Ok(());
        }

        let mut ordered_indices: Vec<usize> = self.tool_blocks.keys().copied().collect();
        ordered_indices.sort_unstable();

        // Completed response: validate EVERY tool block strictly before queueing any.
        for idx in &ordered_indices {
            let b = &self.tool_blocks[idx];
            if b.name.is_none() {
                return Err("Upstream Responses function_call item is missing 'name'".to_string());
            }
            if b.state == ToolLifecycleState::Incomplete
                || (b.state == ToolLifecycleState::InProgress && b.explicit_in_progress)
            {
                return Err(
                    "Upstream Responses returned an incomplete function_call in a completed response"
                        .to_string(),
                );
            }
            if b.args_was_null {
                return Err("Upstream tool call 'arguments' is null".to_string());
            }
            if !b.args_present {
                return Err("Upstream tool call is missing 'arguments' field".to_string());
            }
            parse_tool_arguments_object(&b.accumulated_args)?;
        }

        // Move validated tool argument buffers into the lazy chunked emitter without copying.
        let mut blocks = std::mem::take(&mut self.tool_blocks);
        self.total_tool_arg_bytes = 0;
        for idx in ordered_indices {
            let block = blocks.swap_remove(&idx).unwrap();
            let anthropic_index = self.next_content_index;
            self.next_content_index += 1;
            let call_id = block
                .call_id
                .or(block.item_id)
                .unwrap_or_else(|| format!("toolu_{}", Uuid::new_v4().simple()));
            self.pending_emitter.push_tool(
                anthropic_index,
                call_id,
                block.name.unwrap_or_default(),
                block.accumulated_args,
            );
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
        let delta_ev = Event::default()
            .event("message_delta")
            .json_data(json!({
                "type": "message_delta",
                "delta": {
                    "stop_reason": stop_reason,
                    "stop_sequence": Value::Null
                },
                "usage": map_responses_usage(self.usage.as_ref())
            }))
            .map_err(|err| err.to_string())?;
        let stop_ev = Event::default()
            .event("message_stop")
            .json_data(json!({"type": "message_stop"}))
            .map_err(|err| err.to_string())?;
        if self.pending_emitter.is_empty() {
            events.push(delta_ev);
            events.push(stop_ev);
        } else {
            self.pending_emitter.push_terminal_event(delta_ev);
            self.pending_emitter.push_terminal_event(stop_ev);
        }
        self.finished = true;
        Ok(())
    }
}
