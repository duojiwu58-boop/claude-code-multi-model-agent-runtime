// Map a validated Interactions document to the GenerateContent Part consumed
// by countTokens. Metadata belongs beside fileData/inlineData, not inside it.
// https://aistudio.google.com/api-reference/caching (Part)
fn gemini_count_document_part(document: &Value) -> Option<Value> {
    let mime = document
        .get("mime_type")
        .cloned()
        .unwrap_or_else(|| json!("application/pdf"));
    let mut part = if let Some(data) = document.get("data") {
        json!({"inlineData": {"mimeType": mime, "data": data}})
    } else {
        let uri = document.get("uri")?;
        json!({"fileData": {"mimeType": mime, "fileUri": uri}})
    };
    if let Some(resolution) = document.get("resolution").and_then(Value::as_str) {
        part["mediaResolution"] = json!({
            "level": format!("MEDIA_RESOLUTION_{}", resolution.to_ascii_uppercase())
        });
    }
    for (source, target, fields) in [
        (
            "page_options",
            "documentMetadata",
            &[("start_page", "startPage"), ("end_page", "endPage")][..],
        ),
        (
            "spreadsheet_options",
            "spreadsheetMetadata",
            &[
                ("sheet_index", "sheetIndex"),
                ("visible_cells", "visibleCells"),
            ][..],
        ),
    ] {
        if let Some(options) = document.get("processing").and_then(|p| p.get(source)) {
            let mut metadata = Map::new();
            for (from, to) in fields {
                if let Some(value) = options.get(*from) {
                    metadata.insert((*to).to_string(), value.clone());
                }
            }
            if let Some(layers) = options.get("content_layers").and_then(Value::as_array) {
                metadata.insert(
                    "contentLayers".to_string(),
                    Value::Array(
                        layers
                            .iter()
                            .filter_map(Value::as_str)
                            .map(|s| json!(s.to_ascii_uppercase()))
                            .collect(),
                    ),
                );
            }
            part[target] = Value::Object(metadata);
        }
    }
    Some(part)
}

fn gemini_count_token_parts(
    content: &Value,
    tool_names: &HashMap<String, String>,
    max_tool_result_chars: Option<u64>,
) -> Result<Vec<Value>, String> {
    let Some(parts) = content.as_array() else {
        return Ok(content
            .as_str()
            .filter(|text| !text.is_empty())
            .map(|text| vec![json!({"text": text})])
            .unwrap_or_default());
    };
    let mut translated = Vec::new();
    for part in parts {
        match part.get("type").and_then(Value::as_str) {
            Some("text") => {
                if let Some(text) = part.get("text").and_then(Value::as_str) {
                    translated.push(json!({"text": text}));
                }
            }
            Some("document") => {
                if let Some(document) = interaction_content_from_anthropic_checked(part)? {
                    if let Some(count_part) = gemini_count_document_part(&document) {
                        translated.push(count_part);
                    }
                }
            }
            Some("image") => {
                let Some(source) = part.get("source") else {
                    continue;
                };
                let mime = source
                    .get("media_type")
                    .cloned()
                    .unwrap_or_else(|| json!("application/octet-stream"));
                match source.get("type").and_then(Value::as_str) {
                    Some("base64") => translated.push(json!({"inlineData": {
                        "mimeType": mime, "data": source.get("data").cloned().unwrap_or(Value::Null)
                    }})),
                    Some("url") => translated.push(json!({"fileData": {
                        "mimeType": mime, "fileUri": source.get("url").cloned().unwrap_or(Value::Null)
                    }})),
                    _ => {}
                }
            }
            Some("tool_use") => {
                let Some(name) = part.get("name").and_then(Value::as_str) else {
                    continue;
                };
                translated.push(json!({
                    "functionCall": {
                        "name": name,
                        "args": part.get("input").cloned().unwrap_or_else(|| json!({}))
                    }
                }));
            }
            Some("tool_result") => {
                let call_id = part
                    .get("tool_use_id")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let name = tool_names
                    .get(call_id)
                    .map(String::as_str)
                    .unwrap_or("unknown_function");
                if document_tool_name_is(name)
                    && part.get("is_error").and_then(Value::as_bool) != Some(true)
                {
                    if let Some((summary_text, doc_block)) = expand_document_slice_tool_result(
                        part.get("content").unwrap_or(&Value::Null),
                    ) {
                        translated.push(json!({
                            "functionResponse": {
                                "name": name,
                                "response": {
                                    "result": summary_text.get("text").cloned().unwrap_or_else(|| json!("")),
                                    "is_error": false
                                }
                            }
                        }));
                        if let Some(count_part) = gemini_count_document_part(&doc_block) {
                            translated.push(count_part);
                        }
                        continue;
                    }
                }
                let translated_result = interaction_tool_result_value_checked(
                    part.get("content").unwrap_or(&Value::Null),
                    max_tool_result_chars,
                    false,
                )?;
                translated.push(json!({
                    "functionResponse": {
                        "name": name,
                        "response": {
                            "result": translated_result.result,
                            "is_error": part.get("is_error").and_then(Value::as_bool).unwrap_or(false)
                        }
                    }
                }));
                for document in translated_result.documents {
                    if let Some(count_part) = gemini_count_document_part(&document) {
                        translated.push(count_part);
                    }
                }
            }
            _ => {}
        }
    }
    Ok(translated)
}

fn gemini_count_tokens_request(
    request: &Value,
    profile: &InteractionProfile,
) -> Result<Value, String> {
    let messages = request
        .get("messages")
        .and_then(Value::as_array)
        .ok_or_else(|| "Missing required array field 'messages'".to_string())?;
    let tool_names = interaction_tool_names_from_messages(messages);
    let mut contents = Vec::new();
    for message in messages {
        let role = match message.get("role").and_then(Value::as_str) {
            Some("user") => "user",
            Some("assistant") => "model",
            _ => continue,
        };
        let parts = gemini_count_token_parts(
            message.get("content").unwrap_or(&Value::Null),
            &tool_names,
            profile.options.max_tool_result_chars,
        )?;
        if !parts.is_empty() {
            contents.push(json!({"role": role, "parts": parts}));
        }
    }
    if contents.is_empty() {
        return Err("Gemini token count request produced no supported contents".to_string());
    }

    let model = normalized_gemini_model_name(&profile.model);
    let mut generate = Map::new();
    generate.insert("model".to_string(), json!(format!("models/{model}")));
    generate.insert("contents".to_string(), Value::Array(contents));
    let system = interaction_system_instruction(
        request,
        messages,
        interaction_messages_have_tool_history(messages)
            && !interaction_history_supports_native_replay(messages),
        repeated_interaction_tool_loop(messages).is_some(),
    );
    if !system.is_empty() {
        generate.insert(
            "systemInstruction".to_string(),
            json!({"parts": [{"text": system}]}),
        );
    }
    let functions: Vec<Value> = translated_interaction_tools(request, &profile.options)?
        .into_iter()
        .filter(|tool| tool.get("type").and_then(Value::as_str) == Some("function"))
        .map(|tool| {
            let mut function = Map::new();
            for field in ["name", "description"] {
                if let Some(value) = tool.get(field) {
                    function.insert(field.to_string(), value.clone());
                }
            }
            if let Some(parameters) = tool.get("parameters") {
                function.insert("parameters".to_string(), parameters.clone());
            }
            Value::Object(function)
        })
        .collect();
    if !functions.is_empty() {
        generate.insert(
            "tools".to_string(),
            json!([{"functionDeclarations": functions}]),
        );
    }
    if let Some(format) = interaction_response_format(request)? {
        generate.insert(
            "generationConfig".to_string(),
            json!({
                "responseMimeType": "application/json",
                "responseJsonSchema": format.get("schema").cloned().unwrap_or_else(|| json!({}))
            }),
        );
    }
    Ok(json!({"generateContentRequest": generate}))
}

fn anthropic_token_count_response(input_tokens: usize, source: &'static str) -> Response {
    let mut response = Json(json!({"input_tokens": input_tokens})).into_response();
    response.headers_mut().insert(
        "x-claude-bridge-token-count",
        HeaderValue::from_static(source),
    );
    response
}

fn estimate_anthropic_input_tokens(request: &Value) -> usize {
    // Claude Code uses this value for proactive context management. The
    // OpenAI-compatible Gemini endpoint has no tokenizer route, so estimate
    // ASCII at roughly four bytes per token and non-ASCII UTF-8 at two bytes
    // per token. Walk the existing Value tree instead of allocating another
    // complete serialized copy of a potentially very large conversation.
    let (ascii_bytes, non_ascii_bytes) = count_serialized_json_bytes(request);
    (ascii_bytes.div_ceil(4) + non_ascii_bytes.div_ceil(2)).max(1)
}

fn count_serialized_json_bytes(value: &Value) -> (usize, usize) {
    fn add_json_string(value: &str, ascii_bytes: &mut usize, non_ascii_bytes: &mut usize) {
        *ascii_bytes += 2;
        for character in value.chars() {
            if character.is_ascii() {
                *ascii_bytes += match character {
                    '"' | '\\' | '\u{0008}' | '\t' | '\n' | '\u{000C}' | '\r' => 2,
                    '\u{0000}'..='\u{001F}' => 6,
                    _ => 1,
                };
            } else {
                *non_ascii_bytes += character.len_utf8();
            }
        }
    }

    fn visit(value: &Value, ascii_bytes: &mut usize, non_ascii_bytes: &mut usize) {
        match value {
            Value::Null => *ascii_bytes += 4,
            Value::Bool(true) => *ascii_bytes += 4,
            Value::Bool(false) => *ascii_bytes += 5,
            Value::Number(number) => *ascii_bytes += number.to_string().len(),
            Value::String(text) => add_json_string(text, ascii_bytes, non_ascii_bytes),
            Value::Array(items) => {
                *ascii_bytes += 2 + items.len().saturating_sub(1);
                for item in items {
                    visit(item, ascii_bytes, non_ascii_bytes);
                }
            }
            Value::Object(object) => {
                *ascii_bytes += 2 + object.len().saturating_sub(1) + object.len();
                for (key, item) in object {
                    add_json_string(key, ascii_bytes, non_ascii_bytes);
                    visit(item, ascii_bytes, non_ascii_bytes);
                }
            }
        }
    }

    let mut ascii_bytes = 0;
    let mut non_ascii_bytes = 0;
    visit(value, &mut ascii_bytes, &mut non_ascii_bytes);
    (ascii_bytes, non_ascii_bytes)
}

fn anthropic_error(status: StatusCode, error_type: &str, message: &str) -> Response {
    (
        status,
        Json(json!({
            "type": "error",
            "error": {
                "type": error_type,
                "message": message
            }
        })),
    )
        .into_response()
}

fn openai_error_contract(status: StatusCode, message: &str) -> (StatusCode, &'static str) {
    let status_error = match status.as_u16() {
        401 => Some("authentication_error"),
        403 => Some("permission_error"),
        404 => Some("not_found_error"),
        429 => Some("rate_limit_error"),
        529 => Some("overloaded_error"),
        _ => None,
    };
    if let Some(error_type) = status_error {
        return (status, error_type);
    }

    let lower = message.to_ascii_lowercase();
    let context_limit = [
        "context length",
        "context_length",
        "context window",
        "maximum context",
        "max context",
        "prompt is too long",
        "prompt too long",
        "too many tokens",
        "token limit",
        "input is too long",
    ]
    .iter()
    .any(|marker| lower.contains(marker));
    if context_limit {
        let status = if status.is_client_error() {
            status
        } else {
            StatusCode::BAD_REQUEST
        };
        return (status, "invalid_request_error");
    }

    let error_type = match status.as_u16() {
        400..=499 => "invalid_request_error",
        _ => "api_error",
    };
    (status, error_type)
}
