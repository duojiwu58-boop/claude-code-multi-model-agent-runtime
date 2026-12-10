pub(super) fn build_responses_request(
    profile: &ProviderProfile,
    request: &Value,
    stream: bool,
    for_count_tokens: bool,
) -> Result<Value, String> {
    validate_unsupported_top_level_fields(request, true)?;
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

    if !for_count_tokens {
        profile.apply_reasoning_effort(&mut body);
        body.insert("stream".into(), json!(stream));
        body.insert("store".into(), json!(false));
        // Also request encrypted reasoning from older compatible Responses APIs.
        body.insert("include".into(), json!(["reasoning.encrypted_content"]));
        if let Some(max_tokens) = request.get("max_tokens") {
            if !max_tokens.is_null() {
                let limit = max_tokens
                    .as_u64()
                    .filter(|v| *v > 0)
                    .ok_or_else(|| "Field 'max_tokens' must be a positive integer".to_string())?;
                body.insert("max_output_tokens".into(), json!(limit));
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
    }

    Ok(Value::Object(body))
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
            let mut tool_outputs = Vec::new();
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
                        tool_outputs.push(json!({
                            "type": "function_call_output",
                            "call_id": call_id,
                            "output": output
                        }));
                    }
                    other => {
                        return Err(format!(
                            "Unsupported user content block type '{other}' for OpenAI Responses"
                        ))
                    }
                }
            }
            if tool_outputs.is_empty() && user_parts.is_empty() {
                return Err("User message contains no content blocks".to_string());
            }
            input_items.extend(tool_outputs);
            if !user_parts.is_empty() {
                input_items.push(json!({
                    "type": "message",
                    "role": "user",
                    "content": user_parts
                }));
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
            let mut message_parts = Vec::new();
            let mut function_calls = Vec::new();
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
                        function_calls.push(json!({
                            "type": "function_call",
                            "call_id": call_id,
                            "name": name,
                            "arguments": arguments
                        }));
                    }
                    other => {
                        return Err(format!(
                            "Unsupported assistant content block type '{other}' for OpenAI Responses"
                        ))
                    }
                }
            }
            if message_parts.is_empty() && function_calls.is_empty() {
                if blocks.iter().any(|block| matches!(block["type"].as_str(), Some("thinking" | "redacted_thinking"))) {
                    return Ok(());
                }
                return Err("Assistant message contains no supported content blocks".to_string());
            }
            if !message_parts.is_empty() {
                input_items.push(json!({
                    "type": "message",
                    "role": "assistant",
                    "content": message_parts
                }));
            }
            input_items.extend(function_calls);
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

pub(super) fn translate_responses_response(
    model: &str,
    upstream: &Value,
) -> Result<Value, String> {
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

    let mut content = Vec::new();
    let mut has_tool_use = false;
    let mut saw_refusal = false;

    if let Some(output) = upstream.get("output").and_then(Value::as_array) {
        for item in output {
            match item.get("type").and_then(Value::as_str) {
                Some("message") => {
                    if let Some(parts) = item.get("content").and_then(Value::as_array) {
                        for part in parts {
                            match part.get("type").and_then(Value::as_str) {
                                Some("output_text" | "text") => {
                                    if let Some(text) =
                                        part.get("text").and_then(Value::as_str).filter(|s| !s.is_empty())
                                    {
                                        content.push(json!({"type": "text", "text": text}));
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
                                        content.push(json!({"type": "text", "text": text}));
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                }
                Some("function_call") => {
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
                        .ok_or_else(|| {
                            "Upstream Responses function_call item is missing 'name'".to_string()
                        })?;
                    let args_raw = item
                        .get("arguments")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    let input = parse_tool_arguments_object(args_raw)?;
                    has_tool_use = true;
                    content.push(json!({
                        "type": "tool_use",
                        "id": call_id,
                        "name": name,
                        "input": input
                    }));
                }
                _ => {}
            }
        }
    } else if let Some(text) = upstream
        .get("output_text")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        content.push(json!({"type": "text", "text": text}));
    }

    let stop_reason = if status == Some("incomplete") && incomplete_reason == Some("max_output_tokens") {
        "max_tokens"
    } else if (status == Some("incomplete") && incomplete_reason == Some("content_filter"))
        || saw_refusal
    {
        "refusal"
    } else if has_tool_use {
        "tool_use"
    } else {
        "end_turn"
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
        .unwrap_or(model);

    Ok(json!({
        "id": id,
        "type": "message",
        "role": "assistant",
        "model": response_model,
        "content": content,
        "stop_reason": stop_reason,
        "stop_sequence": Value::Null,
        "usage": map_responses_usage(upstream.get("usage"))
    }))
}

struct OpenResponsesTextBlock {
    anthropic_index: usize,
    closed: bool,
    text: String,
}

struct OpenResponsesToolBlock {
    anthropic_index: usize,
    item_id: Option<String>,
    accumulated_args: String,
    emitted_delta: bool,
    closed: bool,
}

impl OpenResponsesToolBlock {
    fn finish(&mut self, final_args: Option<&str>, events: &mut Vec<Event>) -> Result<(), String> {
        if let Some(args) = final_args {
            // Some providers send the remaining arguments only in the final item.
            let suffix = args.strip_prefix(&self.accumulated_args)
                .ok_or("Final tool arguments disagree with previously streamed arguments")?;
            if !suffix.is_empty() {
                if self.closed {
                    return Err("Tool arguments changed after the call ended".into());
                }
                append_bounded_arguments(&mut self.accumulated_args, suffix)?;
                self.emitted_delta = true;
                push_anthropic_event(events, "content_block_delta", json!({
                    "type": "content_block_delta", "index": self.anthropic_index,
                    "delta": {"type": "input_json_delta", "partial_json": suffix}
                }))?;
            }
        }
        if self.closed {
            return Ok(());
        }
        // Validate at the terminal response event, which distinguishes a malformed
        // completed call from a call truncated by max_output_tokens.
        if !self.emitted_delta {
            push_anthropic_event(events, "content_block_delta", json!({
                "type": "content_block_delta", "index": self.anthropic_index,
                "delta": {"type": "input_json_delta", "partial_json": "{}"}
            }))?;
        }
        push_anthropic_event(events, "content_block_stop", json!({
            "type": "content_block_stop", "index": self.anthropic_index
        }))?;
        self.closed = true;
        Ok(())
    }
}

pub(super) struct ResponsesStreamTranslator {
    replay: Option<ResponsesReplay>,
    message_id: String,
    model: String,
    next_content_index: usize,
    text_blocks: IndexMap<(usize, usize), OpenResponsesTextBlock>,
    tool_blocks: IndexMap<usize, OpenResponsesToolBlock>,
    has_tool_use: bool,
    saw_refusal: bool,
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
            next_content_index: 0,
            text_blocks: IndexMap::new(),
            tool_blocks: IndexMap::new(),
            has_tool_use: false,
            saw_refusal: false,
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
                        self.open_tool_block(output_index, item, &mut events)?;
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
                            self.ensure_text_block(output_index, content_index, &mut events)?;
                            if let Some(text) =
                                part.get("text").and_then(Value::as_str).filter(|s| !s.is_empty())
                            {
                                self.append_text(output_index, content_index, text, &mut events)?;
                            }
                        }
                        Some("refusal") => {
                            self.saw_refusal = true;
                            if let Some(text) = part.get("refusal").and_then(Value::as_str) {
                                self.append_text(output_index, content_index, text, &mut events)?;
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
                let final_text = event.get("text").or_else(|| event.get("refusal"))
                    .or_else(|| event.pointer("/part/text"))
                    .or_else(|| event.pointer("/part/refusal"))
                    .and_then(Value::as_str);
                if let Some(text) = final_text {
                    let previous = self.text_blocks.get(&(output_index, content_index))
                        .map(|block| block.text.as_str()).unwrap_or("");
                    let suffix = text.strip_prefix(previous)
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
                    if block.closed {
                        return Err("Tool arguments changed after the call ended".into());
                    }
                    append_bounded_arguments(&mut block.accumulated_args, delta)?;
                    block.emitted_delta = true;
                    push_anthropic_event(
                        &mut events,
                        "content_block_delta",
                        json!({
                            "type": "content_block_delta",
                            "index": block.anthropic_index,
                            "delta": {
                                "type": "input_json_delta",
                                "partial_json": delta
                            }
                        }),
                    )?;
                }
            }
            "response.function_call_arguments.done" => {
                let output_index = self.resolve_tool_output_index(&event)?;
                let event_args = event.get("arguments").and_then(Value::as_str);
                if let Some(block) = self.tool_blocks.get_mut(&output_index) {
                    block.finish(event_args, &mut events)?;
                }
            }
            "response.output_item.done" => {
                let output_index = event
                    .get("output_index")
                    .and_then(Value::as_u64)
                    .and_then(|v| usize::try_from(v).ok())
                    .unwrap_or(0);
                if let Some(item) = event.get("item") {
                    if item.get("type").and_then(Value::as_str) == Some("function_call")
                        && !self.tool_blocks.contains_key(&output_index)
                    {
                        self.open_tool_block(output_index, item, &mut events)?;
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
                if let Some(block) = self.tool_blocks.get_mut(&output_index) {
                    let args = event.pointer("/item/arguments").and_then(Value::as_str);
                    block.finish(args, &mut events)?;
                }
            }
            "response.completed" => {
                if let Some(usage) = event.pointer("/response/usage").filter(|v| v.is_object()) {
                    self.usage = Some(usage.clone());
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
                let reason = event
                    .pointer("/response/incomplete_details/reason")
                    .and_then(Value::as_str);
                match reason {
                    Some("max_output_tokens") => {
                        self.close_all_open_blocks(&mut events, true)?;
                        self.emit_terminal_stop("max_tokens", &mut events)?;
                    }
                    Some("content_filter") => {
                        self.close_all_open_blocks(&mut events, false)?;
                        self.emit_terminal_stop("refusal", &mut events)?;
                    }
                    other => {
                        self.errored = true;
                        let detail = other.unwrap_or("unspecified reason");
                        return Err(format!("Upstream OpenAI Responses stream incomplete: {detail}"));
                    }
                }
            }
            "response.failed" | "error" => {
                self.errored = true;
                let msg = event
                    .pointer("/response/error/message")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .unwrap_or_else(|| safe_error_message(&event));
                return Err(msg);
            }
            _ => {}
        }

        if let Some(replay) = &mut self.replay {
            replay.observe_stream(&event, event_type, &self.model);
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
        self.text_blocks.get_mut(&(output_index, content_index))
            .unwrap().text.push_str(text);
        push_anthropic_event(events, "content_block_delta", json!({
            "type": "content_block_delta", "index": idx,
            "delta": {"type": "text_delta", "text": text}
        }))
    }

    fn open_tool_block(
        &mut self,
        output_index: usize,
        item: &Value,
        events: &mut Vec<Event>,
    ) -> Result<(), String> {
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
        let idx = self.next_content_index;
        self.next_content_index += 1;
        self.has_tool_use = true;

        push_anthropic_event(
            events,
            "content_block_start",
            json!({
                "type": "content_block_start",
                "index": idx,
                "content_block": {
                    "type": "tool_use",
                    "id": call_id,
                    "name": name,
                    "input": {}
                }
            }),
        )?;

        let mut accumulated_args = String::new();
        let mut emitted_delta = false;
        if !initial_args.is_empty() {
            append_bounded_arguments(&mut accumulated_args, initial_args)?;
            emitted_delta = true;
            push_anthropic_event(
                events,
                "content_block_delta",
                json!({
                    "type": "content_block_delta",
                    "index": idx,
                    "delta": {
                        "type": "input_json_delta",
                        "partial_json": initial_args
                    }
                }),
            )?;
        }

        self.tool_blocks.insert(
            output_index,
            OpenResponsesToolBlock {
                anthropic_index: idx,
                item_id,
                accumulated_args,
                emitted_delta,
                closed: false,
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

    fn close_all_open_blocks(&mut self, events: &mut Vec<Event>, truncated: bool) -> Result<(), String> {
        let mut to_close: Vec<usize> = Vec::new();
        for block in self.text_blocks.values_mut() {
            if !block.closed {
                block.closed = true;
                to_close.push(block.anthropic_index);
            }
        }
        for block in self.tool_blocks.values_mut() {
            if !truncated {
                parse_tool_arguments_object(&block.accumulated_args)?;
            }
            if !block.closed {
                if !block.emitted_delta {
                    push_anthropic_event(
                        events,
                        "content_block_delta",
                        json!({
                            "type": "content_block_delta",
                            "index": block.anthropic_index,
                            "delta": {
                                "type": "input_json_delta",
                                "partial_json": "{}"
                            }
                        }),
                    )?;
                    block.emitted_delta = true;
                }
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
        Ok(())
    }

    fn emit_terminal_stop(
        &mut self,
        stop_reason: &str,
        events: &mut Vec<Event>,
    ) -> Result<(), String> {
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
