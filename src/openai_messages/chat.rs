#[cfg_attr(not(test), allow(dead_code))]
pub(super) fn build_chat_request(
    profile: &ProviderProfile,
    request: &Value,
    stream: bool,
) -> Result<Value, String> {
    build_chat_request_with_meta(profile, request, stream).map(|(wire, _)| wire)
}

pub(super) fn build_chat_request_with_meta(
    profile: &ProviderProfile,
    request: &Value,
    stream: bool,
) -> Result<(Value, RequestBuildMeta), String> {
    validate_unsupported_top_level_fields(request, false)?;
    let caps = profile.openai_capabilities();
    let mut meta = RequestBuildMeta::default();

    let messages_raw = request
        .get("messages")
        .and_then(Value::as_array)
        .filter(|m| !m.is_empty())
        .ok_or_else(|| "Missing required non-empty array field 'messages'".to_string())?;

    let mut out_messages = Vec::new();
    if let Some(system) = extract_system_prompt(request)? {
        out_messages.push(json!({"role": "system", "content": system}));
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
            "user" => translate_user_message_for_chat(content, &mut out_messages)?,
            "assistant" => translate_assistant_message_for_chat(content, &mut out_messages)?,
            "system" => {
                if let Some(text) = extract_system_prompt(&json!({"system":content}))? {
                    out_messages.push(json!({"role":"system", "content":text}));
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
    profile.apply_reasoning_effort(&mut body);
    body.insert("model".into(), json!(profile.model));
    body.insert("messages".into(), Value::Array(out_messages));
    body.insert("stream".into(), json!(stream));
    if stream {
        body.insert("stream_options".into(), json!({"include_usage": true}));
    }

    if let Some(structured) = extract_structured_output(request, &caps, &profile.model)? {
        meta.structured_output = true;
        body.insert("response_format".into(), structured.to_chat_response_format());
    }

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
    if let Some(stop_sequences) = request
        .get("stop_sequences")
        .and_then(Value::as_array)
        .filter(|arr| !arr.is_empty())
    {
        body.insert("stop".into(), Value::Array(stop_sequences.clone()));
    }

    let tools = extract_tools(request)?;
    if !tools.is_empty() {
        let translated: Vec<Value> = tools
            .into_iter()
            .map(|tool| {
                let mut func = Map::new();
                func.insert("name".into(), json!(tool.name));
                if let Some(desc) = tool.description {
                    func.insert("description".into(), json!(desc));
                }
                func.insert("parameters".into(), tool.input_schema);
                if let Some(strict) = tool.strict {
                    func.insert("strict".into(), json!(strict));
                }
                json!({"type": "function", "function": Value::Object(func)})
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
            ToolChoiceSpec::Function(name) => {
                json!({"type": "function", "function": {"name": name}})
            }
        };
        body.insert("tool_choice".into(), mapped);
    }
    if let Some(disable) = disable_parallel {
        body.insert("parallel_tool_calls".into(), json!(!disable));
    }

    let mut wire = Value::Object(body);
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
            "max_completion_tokens".into(),
            json!(decision.effective_max_output),
        );
    }

    Ok((wire, meta))
}

fn translate_user_message_for_chat(
    content: &Value,
    out_messages: &mut Vec<Value>,
) -> Result<(), String> {
    match content {
        Value::String(text) => {
            out_messages.push(json!({"role": "user", "content": text}));
            Ok(())
        }
        Value::Array(blocks) => {
            let mut tool_messages = Vec::new();
            let mut user_parts = Vec::new();
            let mut has_image = false;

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
                        user_parts.push(json!({"type": "text", "text": text}));
                    }
                    "image" => {
                        let url = anthropic_image_to_url(obj)?;
                        has_image = true;
                        user_parts.push(json!({"type": "image_url", "image_url": {"url": url}}));
                    }
                    "tool_result" => {
                        let tool_use_id = obj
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
                        let result_text = extract_chat_tool_result_text(
                            obj.get("content").unwrap_or(&Value::Null),
                            is_error,
                        )?;
                        tool_messages.push(json!({
                            "role": "tool",
                            "tool_call_id": tool_use_id,
                            "content": result_text
                        }));
                    }
                    other => {
                        return Err(format!(
                            "Unsupported user content block type '{other}' for OpenAI Chat Completions"
                        ))
                    }
                }
            }

            // Chat Completions requires role:tool messages immediately after assistant tool_calls.
            if user_parts.is_empty() && tool_messages.is_empty() {
                return Err("User message contains no content blocks".to_string());
            }
            out_messages.extend(tool_messages);
            if !user_parts.is_empty() {
                if !has_image && user_parts.len() == 1 {
                    let text = user_parts[0]["text"].as_str().unwrap_or_default();
                    out_messages.push(json!({"role": "user", "content": text}));
                } else {
                    out_messages.push(json!({"role": "user", "content": user_parts}));
                }
            }
            Ok(())
        }
        _ => Err("User message 'content' must be a string or an array of content blocks".to_string()),
    }
}

fn extract_chat_tool_result_text(content: &Value, is_error: bool) -> Result<String, String> {
    let raw = match content {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        Value::Array(blocks) => {
            let mut texts = Vec::new();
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
                if kind != "text" {
                    return Err(format!(
                        "OpenAI Chat Completions tool messages do not support tool_result block type '{kind}'"
                    ));
                }
                let text = obj
                    .get("text")
                    .and_then(Value::as_str)
                    .ok_or_else(|| {
                        "tool_result text block is missing string field 'text'".to_string()
                    })?;
                texts.push(text);
            }
            texts.join("\n")
        }
        _ => {
            return Err(
                "tool_result 'content' must be a string, null, or an array of content blocks"
                    .to_string(),
            )
        }
    };
    if is_error {
        if raw.is_empty() {
            Ok("[tool_error]".to_string())
        } else {
            Ok(format!("[tool_error]\n{raw}"))
        }
    } else {
        Ok(raw)
    }
}

fn translate_assistant_message_for_chat(
    content: &Value,
    out_messages: &mut Vec<Value>,
) -> Result<(), String> {
    match content {
        Value::String(text) => {
            out_messages.push(json!({"role": "assistant", "content": text}));
            Ok(())
        }
        Value::Array(blocks) => {
            let mut text_parts = Vec::new();
            let mut tool_calls = Vec::new();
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
                            text_parts.push(text);
                        }
                    }
                    "thinking" | "redacted_thinking" => {}
                    "tool_use" => {
                        let id = obj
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
                        tool_calls.push(json!({
                            "id": id,
                            "type": "function",
                            "function": {
                                "name": name,
                                "arguments": arguments
                            }
                        }));
                    }
                    other => {
                        return Err(format!(
                            "Unsupported assistant content block type '{other}' for OpenAI Chat Completions"
                        ))
                    }
                }
            }
            if text_parts.is_empty() && tool_calls.is_empty() {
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
            let mut msg = Map::new();
            msg.insert("role".into(), json!("assistant"));
            if !text_parts.is_empty() {
                msg.insert("content".into(), json!(text_parts.join("\n")));
            } else {
                msg.insert("content".into(), Value::Null);
            }
            if !tool_calls.is_empty() {
                msg.insert("tool_calls".into(), Value::Array(tool_calls));
            }
            out_messages.push(Value::Object(msg));
            Ok(())
        }
        _ => Err(
            "Assistant message 'content' must be a string or an array of content blocks"
                .to_string(),
        ),
    }
}

fn chat_terminal_outcome(finish_reason: Option<&str>) -> TerminalOutcome {
    match finish_reason {
        Some("length") => TerminalOutcome::MaxTokens,
        Some("content_filter") => TerminalOutcome::ContentFilter,
        _ => TerminalOutcome::Completed,
    }
}

fn map_chat_usage(usage: Option<&Value>) -> Value {
    let input_tokens = usage
        .and_then(|u| u.get("prompt_tokens").and_then(Value::as_u64))
        .unwrap_or(0);
    let output_tokens = usage
        .and_then(|u| u.get("completion_tokens").and_then(Value::as_u64))
        .unwrap_or(0);
    let mut map = Map::new();
    map.insert("input_tokens".into(), json!(input_tokens));
    map.insert("output_tokens".into(), json!(output_tokens));
    if let Some(cached) = usage
        .and_then(|u| u.pointer("/prompt_tokens_details/cached_tokens"))
        .and_then(Value::as_u64)
    {
        let cached = cached.min(input_tokens);
        map.insert("input_tokens".into(), json!(input_tokens - cached));
        map.insert("cache_read_input_tokens".into(), json!(cached));
    }
    Value::Object(map)
}

#[cfg_attr(not(test), allow(dead_code))]
pub(super) fn translate_chat_response(
    model: &str,
    upstream: &Value,
) -> Result<Value, String> {
    translate_chat_response_detailed(model, upstream).map(|detail| detail.message)
}

pub(super) fn translate_chat_response_detailed(
    model: &str,
    upstream: &Value,
) -> Result<TranslatedResponseDetail, String> {
    if let Some(err) = upstream.get("error").filter(|v| !v.is_null()) {
        return Err(safe_error_message(&json!({"error": err})));
    }
    let choices = upstream
        .get("choices")
        .and_then(Value::as_array)
        .filter(|c| !c.is_empty())
        .ok_or_else(|| {
            "Upstream Chat Completions response returned empty or missing choices".to_string()
        })?;
    let choice = &choices[0];
    let message = choice
        .get("message")
        .and_then(Value::as_object)
        .ok_or_else(|| "Upstream Chat Completions choice is missing 'message'".to_string())?;
    let finish_reason = choice.get("finish_reason").and_then(Value::as_str);
    let outcome = chat_terminal_outcome(finish_reason);
    let is_truncated = matches!(
        outcome,
        TerminalOutcome::MaxTokens | TerminalOutcome::ContentFilter
    );

    let mut content = Vec::new();
    let mut has_visible_text = false;
    if let Some(raw_content) = message.get("content") {
        match raw_content {
            Value::String(text) if !text.is_empty() => {
                has_visible_text = true;
                content.push(json!({"type": "text", "text": text}));
            }
            Value::Array(parts) => {
                let mut joined = Vec::new();
                for part in parts {
                    if let Some(text) = part.get("text").and_then(Value::as_str) {
                        if !text.is_empty() {
                            joined.push(text);
                        }
                    }
                }
                if !joined.is_empty() {
                    has_visible_text = true;
                    content.push(json!({"type": "text", "text": joined.join("")}));
                }
            }
            _ => {}
        }
    }

    let refusal = message
        .get("refusal")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty());
    let saw_refusal = refusal.is_some();
    if let Some(text) = refusal {
        has_visible_text = true;
        content.push(json!({"type": "text", "text": text}));
    }

    let drop_all_tools = resolve_terminal_decision(outcome, saw_refusal, false).drop_all_tools;
    let mut pending_tools = Vec::new();
    let mut saw_truncated_tool = false;
    let mut total_tool_arg_bytes = 0usize;
    let mut seen_ids: std::collections::HashSet<String> = std::collections::HashSet::new();
    if let Some(tool_calls) = message.get("tool_calls").and_then(Value::as_array) {
        if drop_all_tools {
            // Strict safety policy (P0-2 & P0-3): on length, content_filter, or
            // explicit protocol refusal, discard the entire tool batch unconditionally.
            if is_truncated && !tool_calls.is_empty() {
                saw_truncated_tool = true;
            }
        } else {
            if tool_calls.len() > MAX_BUFFERED_TOOL_BLOCKS {
                return Err(format!(
                    "Upstream Chat Completions returned more than {MAX_BUFFERED_TOOL_BLOCKS} tool calls"
                ));
            }
            for call in tool_calls {
                let id = match call.get("id") {
                    None | Some(Value::Null) => {
                        format!("toolu_{}", Uuid::new_v4().simple())
                    }
                    Some(Value::String(s)) => {
                        let t = s.trim();
                        if t.is_empty() {
                            format!("toolu_{}", Uuid::new_v4().simple())
                        } else {
                            t.to_owned()
                        }
                    }
                    Some(_) => {
                        return Err(
                            "Upstream Chat Completions tool_call 'id' must be a string".to_string(),
                        );
                    }
                };
                if !seen_ids.insert(id.clone()) {
                    return Err(
                        "Upstream Chat Completions returned duplicate tool_call id".to_string(),
                    );
                }
                let function = call
                    .get("function")
                    .and_then(Value::as_object)
                    .ok_or_else(|| "Upstream tool_call is missing 'function' object".to_string())?;
                let name = function
                    .get("name")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| "Upstream tool_call is missing 'function.name'".to_string())?;
                let (raw_args, input) = parse_tool_arguments_value(function.get("arguments"))?;
                check_tool_argument_size_budget(0, &mut total_tool_arg_bytes, raw_args.len())?;
                pending_tools.push(json!({
                    "type": "tool_use",
                    "id": id,
                    "name": name,
                    "input": input
                }));
            }
        }
    }

    let tool_call_count = if drop_all_tools {
        0
    } else {
        let count = pending_tools.len();
        content.extend(pending_tools);
        count
    };

    let decision = resolve_terminal_decision(outcome, saw_refusal, tool_call_count > 0);
    let stop_reason = decision.stop_reason;
    let truncation_reason = decision.truncation_reason;

    let id = upstream
        .get("id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| format!("msg_{}", Uuid::new_v4().simple()));
    let response_model = upstream
        .get("model")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let usage_metrics = OpenAiUsageMetrics::from_chat_usage(upstream.get("usage"));

    let translated = json!({
        "id": id,
        "type": "message",
        "role": "assistant",
        "model": response_model.as_deref().unwrap_or(model),
        "content": content,
        "stop_reason": stop_reason,
        "stop_sequence": Value::Null,
        "usage": map_chat_usage(upstream.get("usage"))
    });

    Ok(TranslatedResponseDetail {
        message: translated,
        response_model,
        usage_metrics,
        returned_reasoning_items: 0,
        tool_call_count,
        has_visible_text,
        saw_truncated_tool,
        truncation_reason,
    })
}

/// Buffered until Chat stream `finalize()` so truncated tool arguments never
/// emit partial executable tool blocks or fabricate `{}`.
struct OpenChatToolBlock {
    id: Option<String>,
    name: Option<String>,
    accumulated_args: String,
    args_present: bool,
    args_was_null: bool,
    order_seq: usize,
}

pub(super) struct ChatStreamTranslator {
    message_id: String,
    model: String,
    response_model: Option<String>,
    next_content_index: usize,
    next_tool_order: usize,
    open_text_index: Option<usize>,
    tool_blocks: IndexMap<usize, OpenChatToolBlock>,
    total_tool_arg_bytes: usize,
    pending_emitter: PendingToolEmitter,
    finish_reason: Option<String>,
    usage: Option<Value>,
    saw_refusal: bool,
    saw_truncated_tool: bool,
    tool_call_count: usize,
    emitted_visible_text: bool,
    first_event_ms: Option<u64>,
    first_text_ms: Option<u64>,
    started_at: Instant,
    final_stop_reason: Option<String>,
    truncation_reason: Option<&'static str>,
    finished: bool,
    errored: bool,
}

impl ChatStreamTranslator {
    pub(super) fn new(model: String) -> Self {
        Self {
            message_id: format!("msg_{}", Uuid::new_v4().simple()),
            model,
            response_model: None,
            next_content_index: 0,
            next_tool_order: 0,
            open_text_index: None,
            tool_blocks: IndexMap::new(),
            total_tool_arg_bytes: 0,
            pending_emitter: PendingToolEmitter::default(),
            finish_reason: None,
            usage: None,
            saw_refusal: false,
            saw_truncated_tool: false,
            tool_call_count: 0,
            emitted_visible_text: false,
            first_event_ms: None,
            first_text_ms: None,
            started_at: Instant::now(),
            final_stop_reason: None,
            truncation_reason: None,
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
        if payload.is_empty() {
            return Ok(Vec::new());
        }
        if payload == "[DONE]" {
            return self.finalize_lazy();
        }
        let chunk: Value = serde_json::from_str(payload)
            .map_err(|err| format!("Invalid JSON in upstream Chat Completions SSE chunk: {err}"))?;
        if self.first_event_ms.is_none() {
            self.first_event_ms = Some(self.started_at.elapsed().as_millis() as u64);
        }
        if self.response_model.is_none() {
            if let Some(m) = chunk
                .get("model")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                self.response_model = Some(m.to_owned());
            }
        }
        if chunk.get("error").is_some_and(|v| !v.is_null()) {
            self.errored = true;
            self.tool_blocks.clear();
            self.pending_emitter.clear();
            self.total_tool_arg_bytes = 0;
            return Err(safe_error_message(&chunk));
        }
        if let Some(usage) = chunk.get("usage").filter(|v| v.is_object()) {
            self.usage = Some(usage.clone());
        }
        let Some(choices) = chunk.get("choices").and_then(Value::as_array) else {
            return Ok(Vec::new());
        };
        if choices.is_empty() {
            // Legal trailing usage-only frame when stream_options.include_usage is enabled.
            return Ok(Vec::new());
        }

        let mut events = Vec::new();
        let choice = &choices[0];
        let res: Result<(), String> = (|| {
            if let Some(delta) = choice.get("delta").and_then(Value::as_object) {
                for key in ["content", "refusal"] {
                    let Some(text) = delta
                        .get(key)
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                    else {
                        continue;
                    };
                    if self.finish_reason.is_some() {
                        return Err(
                            "Upstream Chat Completions emitted content after finish_reason"
                                .to_string(),
                        );
                    }
                    self.saw_refusal |= key == "refusal";
                    if self.first_text_ms.is_none() {
                        self.first_text_ms = Some(self.started_at.elapsed().as_millis() as u64);
                    }
                    self.emitted_visible_text = true;
                    let index = match self.open_text_index {
                        Some(idx) => idx,
                        None => {
                            let idx = self.next_content_index;
                            self.next_content_index += 1;
                            self.open_text_index = Some(idx);
                            push_anthropic_event(
                                &mut events,
                                "content_block_start",
                                json!({
                                    "type": "content_block_start",
                                    "index": idx,
                                    "content_block": {"type": "text", "text": ""}
                                }),
                            )?;
                            idx
                        }
                    };
                    push_anthropic_event(
                        &mut events,
                        "content_block_delta",
                        json!({
                            "type": "content_block_delta",
                            "index": index,
                            "delta": {"type": "text_delta", "text": text}
                        }),
                    )?;
                }

                if let Some(tool_calls) = delta.get("tool_calls").and_then(Value::as_array) {
                    if !tool_calls.is_empty() && self.finish_reason.is_some() {
                        return Err(
                            "Upstream Chat Completions emitted tool_calls after finish_reason"
                                .to_string(),
                        );
                    }
                    if let Some(text_idx) = self.open_text_index.take() {
                        push_anthropic_event(
                            &mut events,
                            "content_block_stop",
                            json!({"type": "content_block_stop", "index": text_idx}),
                        )?;
                    }
                    for (pos, tc) in tool_calls.iter().enumerate() {
                        let tc_index = match tc.get("index") {
                            None | Some(Value::Null) => pos,
                            Some(v) => v
                                .as_u64()
                                .and_then(|n| usize::try_from(n).ok())
                                .ok_or_else(|| {
                                    "Upstream Chat tool_calls delta has invalid 'index'".to_string()
                                })?,
                        };
                        if !self.tool_blocks.contains_key(&tc_index)
                            && self.tool_blocks.len() >= MAX_BUFFERED_TOOL_BLOCKS
                        {
                            return Err(format!(
                                "Upstream Chat Completions exceeded maximum of {MAX_BUFFERED_TOOL_BLOCKS} buffered tool calls"
                            ));
                        }
                        let incoming_id = match tc.get("id") {
                            None | Some(Value::Null) => None,
                            Some(Value::String(s)) => {
                                let t = s.trim();
                                (!t.is_empty()).then_some(t)
                            }
                            Some(_) => {
                                return Err(
                                    "Upstream Chat tool_call 'id' must be a string".to_string(),
                                );
                            }
                        };
                        if let Some(id) = incoming_id {
                            if self
                                .tool_blocks
                                .iter()
                                .any(|(idx, blk)| *idx != tc_index && blk.id.as_deref() == Some(id))
                            {
                                return Err(
                                    "Upstream Chat Completions returned duplicate tool_call id across different indices"
                                        .to_string(),
                                );
                            }
                        }
                        let next_order = self.next_tool_order;
                        let entry = self.tool_blocks.entry(tc_index).or_insert_with(|| {
                            self.next_tool_order += 1;
                            OpenChatToolBlock {
                                id: None,
                                name: None,
                                accumulated_args: String::new(),
                                args_present: false,
                                args_was_null: false,
                                order_seq: next_order,
                            }
                        });
                        if let Some(id) = incoming_id {
                            if let Some(existing_id) = entry.id.as_deref() {
                                if existing_id != id {
                                    return Err(format!(
                                        "Conflicting tool_call id for index {tc_index}"
                                    ));
                                }
                            } else {
                                entry.id = Some(id.to_owned());
                            }
                        }
                        if let Some(name) = tc
                            .pointer("/function/name")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        {
                            if let Some(existing_name) = entry.name.as_deref() {
                                if existing_name != name {
                                    return Err(format!(
                                        "Conflicting tool_call function.name for index {tc_index}"
                                    ));
                                }
                            } else {
                                entry.name = Some(name.to_owned());
                            }
                        }
                        if let Some(raw_args) = tc.pointer("/function/arguments") {
                            match raw_args {
                                Value::String(arg_fragment) => {
                                    entry.args_present = true;
                                    entry.args_was_null = false;
                                    append_bounded_tool_arguments(
                                        &mut entry.accumulated_args,
                                        &mut self.total_tool_arg_bytes,
                                        arg_fragment,
                                    )?;
                                }
                                Value::Null => {
                                    entry.args_was_null = true;
                                }
                                _ => {
                                    return Err(
                                        "Upstream Chat tool_call 'function.arguments' must be a string"
                                            .to_string(),
                                    );
                                }
                            }
                        }
                    }
                }
            }

            if let Some(fr) = choice
                .get("finish_reason")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                if let Some(prev) = self.finish_reason.as_deref() {
                    if prev != fr {
                        return Err(format!(
                            "Conflicting Chat Completions finish_reason '{fr}' after '{prev}'"
                        ));
                    }
                } else {
                    self.finish_reason = Some(fr.to_owned());
                }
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

        Ok(events)
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(super) fn finish_eof(&mut self) -> Result<Vec<Event>, String> {
        let mut events = self.finish_eof_lazy()?;
        self.pending_emitter.drain_into(&mut events)?;
        Ok(events)
    }

    pub(super) fn finish_eof_lazy(&mut self) -> Result<Vec<Event>, String> {
        if self.finished || self.errored {
            return Ok(Vec::new());
        }
        if self.finish_reason.is_none() {
            self.errored = true;
            self.tool_blocks.clear();
            self.pending_emitter.clear();
            self.total_tool_arg_bytes = 0;
            return Err(
                "Upstream Chat Completions stream ended unexpectedly before completion".to_string(),
            );
        }
        self.finalize_lazy()
    }

    fn finalize_lazy(&mut self) -> Result<Vec<Event>, String> {
        if self.finished {
            return Ok(Vec::new());
        }
        if self.finish_reason.is_none() {
            self.errored = true;
            self.tool_blocks.clear();
            self.pending_emitter.clear();
            self.total_tool_arg_bytes = 0;
            return Err(
                "Upstream Chat Completions stream completed without choices or finish_reason"
                    .to_string(),
            );
        }
        let mut events = Vec::new();
        if let Some(text_idx) = self.open_text_index.take() {
            push_anthropic_event(
                &mut events,
                "content_block_stop",
                json!({"type": "content_block_stop", "index": text_idx}),
            )?;
        }

        let outcome = chat_terminal_outcome(self.finish_reason.as_deref());
        let is_truncated = matches!(
            outcome,
            TerminalOutcome::MaxTokens | TerminalOutcome::ContentFilter
        );
        let pre_decision = resolve_terminal_decision(outcome, self.saw_refusal, false);

        if pre_decision.drop_all_tools {
            // Strict safety policy (P0-2 & P0-3): on length, content_filter, or explicit
            // protocol refusal, discard all buffered tool calls unconditionally.
            if !self.tool_blocks.is_empty() {
                if is_truncated {
                    self.saw_truncated_tool = true;
                }
                self.tool_blocks.clear();
                self.total_tool_arg_bytes = 0;
            }
            self.tool_call_count = 0;
        } else if !self.tool_blocks.is_empty() {
            let mut ordered: Vec<(usize, usize)> = self
                .tool_blocks
                .iter()
                .map(|(tc_index, block)| (block.order_seq, *tc_index))
                .collect();
            ordered.sort_by_key(|(seq, _)| *seq);

            let mut seen_ids: std::collections::HashSet<String> = std::collections::HashSet::new();
            let mut resolved_ids: Vec<String> = Vec::with_capacity(ordered.len());

            for (_, tc_index) in &ordered {
                let block = &self.tool_blocks[tc_index];
                if block.name.is_none() {
                    self.errored = true;
                    self.tool_blocks.clear();
                    self.total_tool_arg_bytes = 0;
                    return Err(format!(
                        "Upstream streamed tool call index {tc_index} without a function name"
                    ));
                }
                if block.args_was_null {
                    self.errored = true;
                    self.tool_blocks.clear();
                    self.total_tool_arg_bytes = 0;
                    return Err("Upstream tool call 'arguments' is null".to_string());
                }
                if !block.args_present {
                    self.errored = true;
                    self.tool_blocks.clear();
                    self.total_tool_arg_bytes = 0;
                    return Err("Upstream tool call is missing 'arguments' field".to_string());
                }
                if let Err(err) = parse_tool_arguments_object(&block.accumulated_args) {
                    self.errored = true;
                    self.tool_blocks.clear();
                    self.total_tool_arg_bytes = 0;
                    return Err(err);
                }
                let final_id = block
                    .id
                    .clone()
                    .unwrap_or_else(|| format!("toolu_{}", Uuid::new_v4().simple()));
                if !seen_ids.insert(final_id.clone()) {
                    self.errored = true;
                    self.tool_blocks.clear();
                    self.total_tool_arg_bytes = 0;
                    return Err(
                        "Upstream Chat Completions returned duplicate tool_call id".to_string(),
                    );
                }
                resolved_ids.push(final_id);
            }

            let mut blocks = std::mem::take(&mut self.tool_blocks);
            self.total_tool_arg_bytes = 0;
            for ((_, tc_index), id) in ordered.into_iter().zip(resolved_ids.into_iter()) {
                let block = blocks.swap_remove(&tc_index).unwrap();
                let a_idx = self.next_content_index;
                self.next_content_index += 1;
                let name = block.name.unwrap_or_default();
                self.pending_emitter
                    .push_tool(a_idx, id, name, block.accumulated_args);
                self.tool_call_count += 1;
            }
        }

        let decision = resolve_terminal_decision(outcome, self.saw_refusal, self.tool_call_count > 0);
        self.truncation_reason = decision.truncation_reason;
        let stop_reason = decision.stop_reason;
        self.final_stop_reason = Some(stop_reason.to_owned());
        let delta_ev = Event::default()
            .event("message_delta")
            .json_data(json!({
                "type": "message_delta",
                "delta": {
                    "stop_reason": stop_reason,
                    "stop_sequence": Value::Null
                },
                "usage": map_chat_usage(self.usage.as_ref())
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
        Ok(events)
    }
}
