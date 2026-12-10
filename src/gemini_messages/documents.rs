#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GeminiDocumentKind {
    Paginated,
    Spreadsheet,
    PlainText,
}

fn gemini_document_mime_from_extension(ext: &str) -> Option<&'static str> {
    match ext.to_ascii_lowercase().as_str() {
        "pdf" => Some("application/pdf"),
        "docx" => Some("application/vnd.openxmlformats-officedocument.wordprocessingml.document"),
        "doc" => Some("application/msword"),
        "dotx" => Some("application/vnd.openxmlformats-officedocument.wordprocessingml.template"),
        "odt" => Some("application/vnd.oasis.opendocument.text"),
        "pptx" => Some("application/vnd.openxmlformats-officedocument.presentationml.presentation"),
        "ppt" => Some("application/vnd.ms-powerpoint"),
        "odp" => Some("application/vnd.oasis.opendocument.presentation"),
        "xlsx" => Some("application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"),
        "xls" => Some("application/vnd.ms-excel"),
        "ods" => Some("application/vnd.oasis.opendocument.spreadsheet"),
        "txt" => Some("text/plain"),
        "md" | "markdown" => Some("text/markdown"),
        "csv" => Some("text/csv"),
        "html" | "htm" => Some("text/html"),
        "xml" => Some("text/xml"),
        "json" => Some("application/json"),
        _ => None,
    }
}

fn gemini_document_mime_from_path_or_url(path_or_url: &str) -> Option<&'static str> {
    let candidate = if let Ok(parsed) = url::Url::parse(path_or_url) {
        parsed.path().to_string()
    } else {
        path_or_url
            .split(['?', '#'])
            .next()
            .unwrap_or(path_or_url)
            .to_string()
    };
    let ext = Path::new(&candidate).extension()?.to_str()?;
    gemini_document_mime_from_extension(ext)
}

fn gemini_document_kind_for_mime(mime_type: &str) -> Option<GeminiDocumentKind> {
    let base = mime_type
        .split(';')
        .next()
        .unwrap_or(mime_type)
        .trim()
        .to_ascii_lowercase();
    match base.as_str() {
        "application/pdf"
        | "application/vnd.openxmlformats-officedocument.wordprocessingml.document"
        | "application/msword"
        | "application/vnd.openxmlformats-officedocument.wordprocessingml.template"
        | "application/vnd.oasis.opendocument.text"
        | "application/vnd.openxmlformats-officedocument.presentationml.presentation"
        | "application/vnd.ms-powerpoint"
        | "application/vnd.oasis.opendocument.presentation" => Some(GeminiDocumentKind::Paginated),
        "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"
        | "application/vnd.ms-excel"
        | "application/vnd.oasis.opendocument.spreadsheet" => Some(GeminiDocumentKind::Spreadsheet),
        "application/json" | "application/xml" => Some(GeminiDocumentKind::PlainText),
        value if value.starts_with("text/") => Some(GeminiDocumentKind::PlainText),
        _ => None,
    }
}

fn validate_gemini_media_resolution(value: &str) -> Result<&'static str, String> {
    match value.trim().to_ascii_lowercase().as_str() {
        "low" => Ok("low"),
        "medium" => Ok("medium"),
        "high" => Ok("high"),
        "ultra_high" => Ok("ultra_high"),
        other => Err(format!(
            "Unsupported Gemini document resolution '{other}' (expected low, medium, high, or ultra_high)"
        )),
    }
}

fn is_valid_a1_ref_part(part: &str) -> bool {
    if part.is_empty() || part.len() > 24 {
        return false;
    }
    let bytes = part.as_bytes();
    let mut index = 0;
    if bytes.get(index) == Some(&b'$') {
        index += 1;
    }
    let col_start = index;
    while index < bytes.len() && bytes[index].is_ascii_alphabetic() {
        index += 1;
    }
    let col_len = index - col_start;
    if col_len > 3 {
        return false;
    }
    if bytes.get(index) == Some(&b'$') {
        index += 1;
    }
    let row_start = index;
    while index < bytes.len() && bytes[index].is_ascii_digit() {
        index += 1;
    }
    let row_len = index - row_start;
    if index != bytes.len() || (col_len == 0 && row_len == 0) {
        return false;
    }
    if row_len > 0 && part[row_start..].parse::<u64>().ok().unwrap_or(0) == 0 {
        return false;
    }
    true
}

fn is_valid_a1_cell_range(value: &str) -> bool {
    let trimmed = value.trim();
    if trimmed.is_empty() || trimmed.len() > 64 {
        return false;
    }
    let mut parts = trimmed.split(':');
    let Some(first) = parts.next() else {
        return false;
    };
    let Some(second) = parts.next() else {
        return is_valid_a1_ref_part(first)
            && first.bytes().any(|b| b.is_ascii_alphabetic())
            && first.bytes().any(|b| b.is_ascii_digit());
    };
    if parts.next().is_some() {
        return false;
    }
    if !is_valid_a1_ref_part(first) || !is_valid_a1_ref_part(second) {
        return false;
    }
    let first_has_col = first.bytes().any(|b| b.is_ascii_alphabetic());
    let first_has_row = first.bytes().any(|b| b.is_ascii_digit());
    let second_has_col = second.bytes().any(|b| b.is_ascii_alphabetic());
    let second_has_row = second.bytes().any(|b| b.is_ascii_digit());
    (first_has_col == second_has_col) && (first_has_row == second_has_row)
}

fn validate_gemini_page_options(options: &Value, mime_type: &str) -> Result<Value, String> {
    if gemini_document_kind_for_mime(mime_type) != Some(GeminiDocumentKind::Paginated) {
        return Err(format!(
            "Gemini page_options is only valid for paginated documents (PDF, Word, PowerPoint, ODT, ODP), not '{mime_type}'"
        ));
    }
    let object = options
        .as_object()
        .ok_or_else(|| "Gemini processing.page_options must be a JSON object".to_string())?;
    let mut normalized = Map::new();
    let start_page = match object.get("start_page") {
        Some(value) if !value.is_null() => {
            let page = value.as_u64().filter(|page| *page >= 1).ok_or_else(|| {
                "Gemini page_options.start_page must be an integer >= 1".to_string()
            })?;
            normalized.insert("start_page".to_string(), json!(page));
            Some(page)
        }
        _ => None,
    };
    let end_page = match object.get("end_page") {
        Some(value) if !value.is_null() => {
            let page = value.as_u64().filter(|page| *page >= 1).ok_or_else(|| {
                "Gemini page_options.end_page must be an integer >= 1".to_string()
            })?;
            normalized.insert("end_page".to_string(), json!(page));
            Some(page)
        }
        _ => None,
    };
    if let (Some(start), Some(end)) = (start_page, end_page) {
        if end < start {
            return Err(format!(
                "Gemini page_options.end_page ({end}) must be >= start_page ({start})"
            ));
        }
    }
    if let Some(layers) = object
        .get("content_layers")
        .filter(|value| !value.is_null())
    {
        let layers = layers
            .as_array()
            .ok_or_else(|| "Gemini page_options.content_layers must be an array".to_string())?;
        if layers.is_empty() {
            return Err("Gemini page_options.content_layers must not be empty".to_string());
        }
        let mut normalized_layers = Vec::with_capacity(layers.len());
        for layer in layers {
            let layer = layer.as_str().ok_or_else(|| {
                "Gemini page_options.content_layers entries must be strings".to_string()
            })?;
            let canonical = match layer.trim().to_ascii_lowercase().as_str() {
                "page_image" => "page_image",
                "page_text" => "page_text",
                other => {
                    return Err(format!(
                        "Unsupported Gemini page_options.content_layers value '{other}' (expected page_image or page_text)"
                    ))
                }
            };
            if !normalized_layers
                .iter()
                .any(|existing| existing == canonical)
            {
                normalized_layers.push(canonical.to_string());
            }
        }
        normalized.insert("content_layers".to_string(), json!(normalized_layers));
    }
    if normalized.is_empty() {
        return Err(
            "Gemini page_options must specify at least one of start_page, end_page, or content_layers"
                .to_string(),
        );
    }
    Ok(Value::Object(normalized))
}

fn validate_gemini_spreadsheet_options(options: &Value, mime_type: &str) -> Result<Value, String> {
    if gemini_document_kind_for_mime(mime_type) != Some(GeminiDocumentKind::Spreadsheet) {
        return Err(format!(
            "Gemini spreadsheet_options is only valid for spreadsheets (.xlsx, .xls, .ods), not '{mime_type}'"
        ));
    }
    let object = options
        .as_object()
        .ok_or_else(|| "Gemini processing.spreadsheet_options must be a JSON object".to_string())?;
    let mut normalized = Map::new();
    if let Some(value) = object.get("sheet_index").filter(|value| !value.is_null()) {
        let index = value.as_u64().filter(|index| *index >= 1).ok_or_else(|| {
            "Gemini spreadsheet_options.sheet_index must be an integer >= 1".to_string()
        })?;
        normalized.insert("sheet_index".to_string(), json!(index));
    }
    if let Some(value) = object.get("visible_cells").filter(|value| !value.is_null()) {
        let range = value
            .as_str()
            .map(str::trim)
            .filter(|range| is_valid_a1_cell_range(range))
            .ok_or_else(|| {
                "Gemini spreadsheet_options.visible_cells must be a valid A1 cell or range (for example 'A1:G40' or 'B5')"
                    .to_string()
            })?;
        normalized.insert("visible_cells".to_string(), json!(range));
    }
    if let Some(layers) = object
        .get("content_layers")
        .filter(|value| !value.is_null())
    {
        let layers = layers.as_array().ok_or_else(|| {
            "Gemini spreadsheet_options.content_layers must be an array".to_string()
        })?;
        if layers.is_empty() {
            return Err("Gemini spreadsheet_options.content_layers must not be empty".to_string());
        }
        let mut normalized_layers = Vec::with_capacity(layers.len());
        for layer in layers {
            let layer = layer.as_str().ok_or_else(|| {
                "Gemini spreadsheet_options.content_layers entries must be strings".to_string()
            })?;
            let canonical = match layer.trim().to_ascii_lowercase().as_str() {
                "data" => "data",
                "formulas" => "formulas",
                "visual" => "visual",
                other => {
                    return Err(format!(
                        "Unsupported Gemini spreadsheet_options.content_layers value '{other}' (expected data, formulas, or visual)"
                    ))
                }
            };
            if !normalized_layers
                .iter()
                .any(|existing| existing == canonical)
            {
                normalized_layers.push(canonical.to_string());
            }
        }
        normalized.insert("content_layers".to_string(), json!(normalized_layers));
    }
    if normalized.is_empty() {
        return Err(
            "Gemini spreadsheet_options must specify at least one of sheet_index, visible_cells, or content_layers"
                .to_string(),
        );
    }
    Ok(Value::Object(normalized))
}

fn build_gemini_document_processing(
    mime_type: &str,
    raw_processing: Option<&Value>,
    raw_page_options: Option<&Value>,
    raw_spreadsheet_options: Option<&Value>,
) -> Result<Option<Value>, String> {
    let mut page_options = raw_page_options.filter(|value| !value.is_null());
    let mut spreadsheet_options = raw_spreadsheet_options.filter(|value| !value.is_null());
    let mut explicit_static = false;

    if let Some(processing) = raw_processing.filter(|value| !value.is_null()) {
        if let Some(mode) = processing.as_str() {
            if !mode.eq_ignore_ascii_case("static") {
                return Err(format!(
                    "Unsupported Gemini document processing mode '{mode}' (expected 'static')"
                ));
            }
            explicit_static = true;
        } else if let Some(object) = processing.as_object() {
            if let Some(kind) = object.get("type").and_then(Value::as_str) {
                if !kind.eq_ignore_ascii_case("static") {
                    return Err(format!(
                        "Unsupported Gemini document processing.type '{kind}' (expected 'static')"
                    ));
                }
            } else if object.get("type").is_some_and(|value| !value.is_null()) {
                return Err("Gemini document processing.type must be 'static'".to_string());
            }
            explicit_static = true;
            if page_options.is_none() {
                page_options = object.get("page_options").filter(|value| !value.is_null());
            }
            if spreadsheet_options.is_none() {
                spreadsheet_options = object
                    .get("spreadsheet_options")
                    .filter(|value| !value.is_null());
            }
        } else {
            return Err("Gemini document processing must be an object or 'static'".to_string());
        }
    }

    if page_options.is_some() && spreadsheet_options.is_some() {
        return Err(
            "Gemini document processing cannot set both page_options and spreadsheet_options"
                .to_string(),
        );
    }

    let mut result = Map::new();
    if let Some(options) = page_options {
        result.insert("type".to_string(), json!("static"));
        result.insert(
            "page_options".to_string(),
            validate_gemini_page_options(options, mime_type)?,
        );
        return Ok(Some(Value::Object(result)));
    }
    if let Some(options) = spreadsheet_options {
        result.insert("type".to_string(), json!("static"));
        result.insert(
            "spreadsheet_options".to_string(),
            validate_gemini_spreadsheet_options(options, mime_type)?,
        );
        return Ok(Some(Value::Object(result)));
    }
    if explicit_static {
        return Ok(Some(json!({"type": "static"})));
    }
    Ok(None)
}

fn normalize_gemini_file_uri(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Gemini file source requires a non-empty file_id or uri".to_string());
    }
    if let Some(rest) = trimmed.strip_prefix("files/") {
        if rest.is_empty()
            || !rest
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_'))
        {
            return Err(format!(
                "Invalid Gemini Files API resource name '{trimmed}'"
            ));
        }
        return Ok(format!(
            "https://generativelanguage.googleapis.com/v1beta/files/{rest}"
        ));
    }
    let parsed = url::Url::parse(trimmed)
        .map_err(|_| format!("Invalid Gemini document file URI '{trimmed}'"))?;
    if !matches!(parsed.scheme(), "https" | "http") || parsed.host_str().is_none() {
        return Err(format!("Invalid Gemini document file URI '{trimmed}'"));
    }
    Ok(trimmed.to_string())
}

fn is_trusted_gemini_files_uri(uri: &str) -> bool {
    let Ok(parsed) = url::Url::parse(uri) else {
        return false;
    };
    let path_ok =
        parsed.path().starts_with("/v1beta/files/") || parsed.path().starts_with("/v1/files/");
    if !path_ok {
        return false;
    }
    match (parsed.scheme(), parsed.host_str()) {
        ("https", Some(host)) if host.eq_ignore_ascii_case("generativelanguage.googleapis.com") => {
            true
        }
        #[cfg(test)]
        ("http" | "https", Some("127.0.0.1" | "localhost")) => true,
        _ => false,
    }
}

fn document_tool_name_is(name: &str) -> bool {
    computer_tool_name_is(name, "inspect_document")
}

fn document_result_envelope(content: &Value) -> Option<Value> {
    let try_parse = |text: &str| {
        serde_json::from_str::<Value>(text).ok().filter(|value| {
            value.get("protocol_version").and_then(Value::as_str) == Some(DOCUMENT_PROTOCOL_VERSION)
                && value.get("kind").and_then(Value::as_str) == Some("gemini_document_slice")
        })
    };
    if let Some(text) = content.as_str() {
        return try_parse(text);
    }
    content.as_array()?.iter().find_map(|part| {
        (part.get("type").and_then(Value::as_str) == Some("text"))
            .then(|| part.get("text").and_then(Value::as_str))
            .flatten()
            .and_then(try_parse)
    })
}

fn expand_document_slice_tool_result(content: &Value) -> Option<(Value, Value)> {
    let envelope = document_result_envelope(content)?;
    let raw_doc = envelope.get("document")?.as_object()?;
    if raw_doc.get("type").and_then(Value::as_str) != Some("document") {
        return None;
    }
    let uri = raw_doc.get("uri").and_then(Value::as_str)?;
    if !is_trusted_gemini_files_uri(uri) {
        return None;
    }
    let mime_type = raw_doc
        .get("mime_type")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())?;
    let mut document = Map::new();
    document.insert("type".to_string(), json!("document"));
    document.insert("uri".to_string(), json!(uri));
    document.insert("mime_type".to_string(), json!(mime_type));
    if let Some(resolution) = raw_doc.get("resolution").and_then(Value::as_str) {
        let validated = validate_gemini_media_resolution(resolution).ok()?;
        document.insert("resolution".to_string(), json!(validated));
    }
    if let Some(processing) =
        build_gemini_document_processing(mime_type, raw_doc.get("processing"), None, None).ok()?
    {
        document.insert("processing".to_string(), processing);
    }
    let mut summary = Map::new();
    for field in ["display_name", "bytes", "cached", "file_name"] {
        if let Some(value) = envelope.get(field) {
            summary.insert(field.to_string(), value.clone());
        }
    }
    summary.insert("mime_type".to_string(), json!(mime_type));
    if let Some(resolution) = document.get("resolution") {
        summary.insert("resolution".to_string(), resolution.clone());
    }
    if let Some(processing) = document.get("processing") {
        summary.insert("processing".to_string(), processing.clone());
    }
    let text_block = json!({"type": "text", "text": Value::Object(summary).to_string()});
    Some((text_block, Value::Object(document)))
}
