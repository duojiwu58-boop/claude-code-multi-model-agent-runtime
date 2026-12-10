pub(super) fn build_chat_request(
    profile: &ProviderProfile,
    request: &Value,
    stream: bool,
) -> Result<Value, String> {
    validate_unsupported_top_level_fields(request, false)?;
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

    if let Some(max_tokens) = request.get("max_tokens") {
        if !max_tokens.is_null() {
            let limit = max_tokens
                .as_u64()
                .filter(|v| *v > 0)
                .ok_or_else(|| "Field 'max_tokens' must be a positive integer".to_string())?;
            body.insert("max_completion_tokens".into(), json!(limit));
        }
    }
    if let Some(temp) = request.get("temperature").filter(|v| !v.is_null()) {
        if !temp.is_number() {
            return Err("Field 'temperature' must be a number".to_string());
        }
        body.insert("temperature".into(), temp.clone());
    }
    if let Some(top_p) = request.get("top_p").filter(|v| !v.is_null()) {
        if !top_p.is_number() {
            return Err("Field 'top_p' must be a number".to_string());
        }
        body.insert("top_p".into(), top_p.clone());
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

    Ok(Value::Object(body))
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

            // Emit tool messages first so they immediately follow the prior assistant tool_calls.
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
                    .ok_or_else(|| "tool_result text block is missing string field 'text'".to_string())?;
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
                if blocks.iter().any(|block| matches!(block["type"].as_str(), Some("thinking" | "redacted_thinking"))) {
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

fn map_chat_stop_reason(finish_reason: Option<&str>, has_tool_use: bool, refused: bool) -> &'static str {
    match finish_reason {
        Some("tool_calls" | "function_call") => "tool_use",
        Some("length") => "max_tokens",
        Some("content_filter") => "refusal",
        _ if refused => "refusal",
        _ if has_tool_use => "tool_use",
        _ => "end_turn",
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

pub(super) fn translate_chat_response(
    model: &str,
    upstream: &Value,
) -> Result<Value, String> {
    if let Some(err) = upstream.get("error").filter(|v| !v.is_null()) {
        return Err(safe_error_message(&json!({"error": err})));
    }
    let choices = upstream
        .get("choices")
        .and_then(Value::as_array)
        .filter(|c| !c.is_empty())
        .ok_or_else(|| "Upstream Chat Completions response returned empty or missing choices".to_string())?;
    let choice = &choices[0];
    let message = choice
        .get("message")
        .and_then(Value::as_object)
        .ok_or_else(|| "Upstream Chat Completions choice is missing 'message'".to_string())?;

    let mut content = Vec::new();
    if let Some(raw_content) = message.get("content") {
        match raw_content {
            Value::String(text) if !text.is_empty() => {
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
                    content.push(json!({"type": "text", "text": joined.join("")}));
                }
            }
            _ => {}
        }
    }

    let refusal = message.get("refusal").and_then(Value::as_str).filter(|s| !s.is_empty());
    if let Some(text) = refusal {
        content.push(json!({"type": "text", "text": text}));
    }
    let mut has_tool_use = false;
    if let Some(tool_calls) = message.get("tool_calls").and_then(Value::as_array) {
        for call in tool_calls {
            let id = call
                .get("id")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| format!("toolu_{}", Uuid::new_v4().simple()));
            let function = call
                .get("function")
                .and_then(Value::as_object)
                .ok_or_else(|| "Upstream tool_call is missing 'function' object".to_string())?;
            let name = function
                .get("name")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "Upstream tool_call is missing 'function.name'".to_string())?;
            let args_raw = function
                .get("arguments")
                .and_then(Value::as_str)
                .unwrap_or("");
            let input = parse_tool_arguments_object(args_raw)?;
            has_tool_use = true;
            content.push(json!({
                "type": "tool_use",
                "id": id,
                "name": name,
                "input": input
            }));
        }
    }

    let finish_reason = choice.get("finish_reason").and_then(Value::as_str);
    let stop_reason = map_chat_stop_reason(finish_reason, has_tool_use, refusal.is_some());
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
        .unwrap_or(model);

    Ok(json!({
        "id": id,
        "type": "message",
        "role": "assistant",
        "model": response_model,
        "content": content,
        "stop_reason": stop_reason,
        "stop_sequence": Value::Null,
        "usage": map_chat_usage(upstream.get("usage"))
    }))
}

struct OpenChatToolBlock {
    anthropic_index: Option<usize>,
    id: Option<String>,
    name: Option<String>,
    pending_args: String,
    accumulated_args: String,
    emitted_delta: bool,
    closed: bool,
}

pub(super) struct ChatStreamTranslator {
    message_id: String,
    model: String,
    next_content_index: usize,
    open_text_index: Option<usize>,
    tool_blocks: IndexMap<usize, OpenChatToolBlock>,
    finish_reason: Option<String>,
    usage: Option<Value>,
    saw_refusal: bool,
    finished: bool,
    errored: bool,
}

impl ChatStreamTranslator {
    pub(super) fn new(model: String) -> Self {
        Self {
            message_id: format!("msg_{}", Uuid::new_v4().simple()),
            model,
            next_content_index: 0,
            open_text_index: None,
            tool_blocks: IndexMap::new(),
            finish_reason: None,
            usage: None,
            saw_refusal: false,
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
        if payload.is_empty() {
            return Ok(Vec::new());
        }
        if payload == "[DONE]" {
            return self.finalize();
        }
        let chunk: Value = serde_json::from_str(payload)
            .map_err(|err| format!("Invalid JSON in upstream Chat Completions SSE chunk: {err}"))?;
        if chunk.get("error").is_some_and(|v| !v.is_null()) {
            self.errored = true;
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
        if let Some(delta) = choice.get("delta").and_then(Value::as_object) {
            for key in ["content", "refusal"] {
                let Some(text) = delta.get(key).and_then(Value::as_str).filter(|s| !s.is_empty()) else {
                    continue;
                };
                self.saw_refusal |= key == "refusal";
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
                if let Some(text_idx) = self.open_text_index.take() {
                    push_anthropic_event(
                        &mut events,
                        "content_block_stop",
                        json!({"type": "content_block_stop", "index": text_idx}),
                    )?;
                }
                for tc in tool_calls {
                    let tc_index = tc
                        .get("index")
                        .and_then(Value::as_u64)
                        .and_then(|v| usize::try_from(v).ok())
                        .unwrap_or(0);
                    let entry = self
                        .tool_blocks
                        .entry(tc_index)
                        .or_insert_with(|| OpenChatToolBlock {
                            anthropic_index: None,
                            id: None,
                            name: None,
                            pending_args: String::new(),
                            accumulated_args: String::new(),
                            emitted_delta: false,
                            closed: false,
                        });
                    if let Some(id) = tc
                        .get("id")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                    {
                        entry.id = Some(id.to_owned());
                    }
                    if let Some(name) = tc
                        .pointer("/function/name")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                    {
                        entry.name = Some(name.to_owned());
                    }
                    let arg_fragment = tc
                        .pointer("/function/arguments")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    if !arg_fragment.is_empty() {
                        append_bounded_arguments(&mut entry.accumulated_args, arg_fragment)?;
                    }
                    if entry.anthropic_index.is_none() {
                        if let Some(name) = entry.name.clone() {
                            let anthropic_index = self.next_content_index;
                            self.next_content_index += 1;
                            entry.anthropic_index = Some(anthropic_index);
                            let id = entry
                                .id
                                .clone()
                                .unwrap_or_else(|| format!("toolu_{}", Uuid::new_v4().simple()));
                            entry.id = Some(id.clone());
                            push_anthropic_event(
                                &mut events,
                                "content_block_start",
                                json!({
                                    "type": "content_block_start",
                                    "index": anthropic_index,
                                    "content_block": {
                                        "type": "tool_use",
                                        "id": id,
                                        "name": name,
                                        "input": {}
                                    }
                                }),
                            )?;
                            if !entry.pending_args.is_empty() {
                                let buffered = std::mem::take(&mut entry.pending_args);
                                entry.emitted_delta = true;
                                push_anthropic_event(
                                    &mut events,
                                    "content_block_delta",
                                    json!({
                                        "type": "content_block_delta",
                                        "index": anthropic_index,
                                        "delta": {
                                            "type": "input_json_delta",
                                            "partial_json": buffered
                                        }
                                    }),
                                )?;
                            }
                            if !arg_fragment.is_empty() {
                                entry.emitted_delta = true;
                                push_anthropic_event(
                                    &mut events,
                                    "content_block_delta",
                                    json!({
                                        "type": "content_block_delta",
                                        "index": anthropic_index,
                                        "delta": {
                                            "type": "input_json_delta",
                                            "partial_json": arg_fragment
                                        }
                                    }),
                                )?;
                            }
                        } else if !arg_fragment.is_empty() {
                            append_bounded_arguments(&mut entry.pending_args, arg_fragment)?;
                        }
                    } else if let Some(anthropic_index) = entry.anthropic_index.filter(|_| !arg_fragment.is_empty()) {
                        entry.emitted_delta = true;
                        push_anthropic_event(
                            &mut events,
                            "content_block_delta",
                            json!({
                                "type": "content_block_delta",
                                "index": anthropic_index,
                                "delta": {
                                    "type": "input_json_delta",
                                    "partial_json": arg_fragment
                                }
                            }),
                        )?;
                    }
                }
            }
        }

        if let Some(fr) = choice
            .get("finish_reason")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            self.finish_reason = Some(fr.to_owned());
        }

        Ok(events)
    }

    pub(super) fn finish_eof(&mut self) -> Result<Vec<Event>, String> {
        if self.finished || self.errored {
            return Ok(Vec::new());
        }
        if self.finish_reason.is_none() {
            self.errored = true;
            return Err(
                "Upstream Chat Completions stream ended unexpectedly before completion".to_string(),
            );
        }
        self.finalize()
    }

    fn finalize(&mut self) -> Result<Vec<Event>, String> {
        if self.finished {
            return Ok(Vec::new());
        }
        if self.finish_reason.is_none() {
            self.errored = true;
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

        // Validate and close every tool call block in deterministic anthropic_index order.
        let mut tool_indices: Vec<(usize, usize)> = Vec::new();
        for (tc_index, block) in &mut self.tool_blocks {
            if block.anthropic_index.is_none() {
                self.errored = true;
                return Err(format!(
                    "Upstream streamed tool call index {tc_index} without a function name"
                ));
            }
            parse_tool_arguments_object(&block.accumulated_args)?;
            let a_idx = block.anthropic_index.unwrap();
            tool_indices.push((a_idx, *tc_index));
        }
        tool_indices.sort_by_key(|(a_idx, _)| *a_idx);
        for (a_idx, tc_index) in tool_indices {
            if let Some(block) = self.tool_blocks.get_mut(&tc_index) {
                if !block.emitted_delta {
                    push_anthropic_event(
                        &mut events,
                        "content_block_delta",
                        json!({
                            "type": "content_block_delta",
                            "index": a_idx,
                            "delta": {
                                "type": "input_json_delta",
                                "partial_json": "{}"
                            }
                        }),
                    )?;
                    block.emitted_delta = true;
                }
                if !block.closed {
                    push_anthropic_event(
                        &mut events,
                        "content_block_stop",
                        json!({"type": "content_block_stop", "index": a_idx}),
                    )?;
                    block.closed = true;
                }
            }
        }

        let stop_reason =
            map_chat_stop_reason(self.finish_reason.as_deref(), !self.tool_blocks.is_empty(), self.saw_refusal);
        push_anthropic_event(
            &mut events,
            "message_delta",
            json!({
                "type": "message_delta",
                "delta": {
                    "stop_reason": stop_reason,
                    "stop_sequence": Value::Null
                },
                "usage": map_chat_usage(self.usage.as_ref())
            }),
        )?;
        push_anthropic_event(&mut events, "message_stop", json!({"type": "message_stop"}))?;
        self.finished = true;
        Ok(events)
    }
}
