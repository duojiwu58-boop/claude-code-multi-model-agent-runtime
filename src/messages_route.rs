//! Apply the selected route only to Messages requests. Keep native payloads
//! (including image data, signed thinking, and tool arguments) opaque.
use super::*;
use serde_json::value::{to_raw_value, RawValue};
use std::collections::BTreeMap;

fn find_sentence_end_after_prefix(rest: &str) -> Option<usize> {
    let bytes = rest.as_bytes();
    for (idx, &b) in bytes.iter().enumerate() {
        if b == b'\n' || b == b'\r' {
            return None;
        }
        if b == b'.' {
            let next = bytes.get(idx + 1).copied();
            if next.is_none() || matches!(next, Some(b' ' | b'\t' | b'\r' | b'\n')) {
                return Some(idx + 1);
            }
        }
    }
    None
}

fn is_known_claude_model_name(candidate: &str) -> bool {
    let trimmed = candidate.trim();
    if trimmed.is_empty() || trimmed.len() > 80 {
        return false;
    }
    let mut parts = trimmed.split_whitespace();
    let Some(first) = parts.next() else {
        return false;
    };
    let first_lower = first.to_ascii_lowercase();
    if !matches!(first_lower.as_str(), "claude" | "opus" | "sonnet" | "haiku") {
        return false;
    }
    trimmed.chars().all(|ch| {
        ch.is_ascii_alphanumeric()
            || matches!(ch, ' ' | '.' | '-' | '_' | '(' | ')' | '/')
    })
}

fn match_client_model_declaration(rest: &str) -> Option<usize> {
    const POWERED_PREFIX: &str = "You are powered by the model named ";
    const EXACT_PREFIX: &str = "The exact model ID is ";

    if let Some(after) = rest.strip_prefix(POWERED_PREFIX) {
        let end_rel = find_sentence_end_after_prefix(after)?;
        let candidate = &after[..end_rel - 1];
        if is_known_claude_model_name(candidate) {
            return Some(POWERED_PREFIX.len() + end_rel);
        }
        return None;
    }

    if let Some(after) = rest.strip_prefix(EXACT_PREFIX) {
        if let Some(end_rel) = find_sentence_end_after_prefix(after) {
            let id = &after[..end_rel - 1];
            if id.len() > "claude-".len()
                && id.len() <= 96
                && id[.."claude-".len()].eq_ignore_ascii_case("claude-")
                && id
                    .chars()
                    .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '.' | '_' | ':'))
            {
                return Some(EXACT_PREFIX.len() + end_rel);
            }
        }
        return None;
    }

    None
}

fn normalize_identity_label(identity: &str) -> String {
    identity
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(200)
        .collect()
}

// Only correct the client's own declarations at the start of system lines.
// Quoted examples, fenced code blocks, conversation history and tool output belong to the caller.
fn correct_client_declarations(text: &mut String, label: &str) {
    const CLI: &str = "You are Claude Code, Anthropic's official CLI for Claude";
    const SDK: &str = "You are a Claude agent, built on Anthropic's Claude Agent SDK";
    let mut updated = String::new();
    let mut fence_char: Option<(char, usize)> = None;
    for line in text.split_inclusive('\n') {
        let trimmed_start = line.trim_start_matches([' ', '\t']);
        if let Some((fc, flen)) = fence_char {
            let count = trimmed_start.chars().take_while(|c| *c == fc).count();
            if count >= flen && trimmed_start[count..].trim().is_empty() {
                fence_char = None;
            }
            updated.push_str(line);
            continue;
        }
        if let Some(first) = trimmed_start.chars().next().filter(|c| *c == '`' || *c == '~') {
            let count = trimmed_start.chars().take_while(|c| *c == first).count();
            if count >= 3 {
                fence_char = Some((first, count));
                updated.push_str(line);
                continue;
            }
        }
        let mut rest = line;
        if let Some(tail) = line.strip_prefix(CLI).or_else(|| line.strip_prefix(SDK)) {
            updated.push_str(&format!(
                "You are {label}, operating in the Claude Code client"
            ));
            rest = tail;
        } else {
            // Split strictly at sentence boundaries (preserving version numbers like 5.5
            // and never swallowing text after tabs, multiple spaces, or CRLF).
            let mut matched = false;
            while let Some(consumed) = match_client_model_declaration(rest) {
                matched = true;
                rest = &rest[consumed..];
                // Peek ahead across horizontal whitespace to merge adjacent declarations
                // ("You are powered by... The exact model ID is...") without losing the
                // original separator before non-declaration text.
                let ws_len = rest
                    .bytes()
                    .take_while(|b| *b == b' ' || *b == b'\t')
                    .count();
                if ws_len > 0 && match_client_model_declaration(&rest[ws_len..]).is_some() {
                    rest = &rest[ws_len..];
                } else {
                    break;
                }
            }
            if matched {
                updated.push_str(&format!("Your upstream model is {label}."));
            }
        }
        updated.push_str(rest);
    }
    *text = updated;
}

fn correct_system_value_in_place(system: &mut Value, label: &str) {
    match system {
        Value::String(text) => correct_client_declarations(text, label),
        Value::Array(blocks) => {
            for block in blocks.iter_mut() {
                if block["type"] == "text" {
                    if let Some(Value::String(text)) = block.get_mut("text") {
                        correct_client_declarations(text, label);
                    }
                }
            }
        }
        _ => {}
    }
}

fn add_identity(system: &mut Value, identity: &str) {
    let label = normalize_identity_label(identity);
    let note = format!(
        "<bridge_runtime_identity>\nYou are {label}, the model serving this request. \
         Claude Code is the client application. When asked who you are or which model you are, \
         identify yourself as {label}. Earlier replies may refer to a different route.\n</bridge_runtime_identity>"
    );
    match system {
        Value::Null => *system = Value::String(note),
        Value::String(text) => {
            correct_client_declarations(text, &label);
            text.push_str("\n\n");
            text.push_str(&note);
        }
        Value::Array(blocks) => {
            for block in blocks.iter_mut() {
                if block["type"] == "text" {
                    if let Some(Value::String(text)) = block.get_mut("text") {
                        correct_client_declarations(text, &label);
                    }
                }
            }
            blocks.push(json!({"type":"text","text":note}));
        }
        _ => {} // Leave validation of invalid system types to the provider.
    }
}

pub(super) fn apply_identity(profile: &ProviderProfile, request: &mut Value) {
    if let (Some(label), Some(object)) = (&profile.identity, request.as_object_mut()) {
        let normalized = normalize_identity_label(label);
        add_identity(object.entry("system").or_insert(Value::Null), &normalized);
        // Also correct explicit client-generated model declarations inside historical
        // role:system messages, without touching user/assistant messages or tool data.
        if let Some(messages) = object.get_mut("messages").and_then(Value::as_array_mut) {
            for msg in messages.iter_mut() {
                if msg.get("role").and_then(Value::as_str) == Some("system") {
                    if let Some(content) = msg.get_mut("content") {
                        correct_system_value_in_place(content, &normalized);
                    }
                }
            }
        }
    }
}

fn rewrite(
    profile: &ProviderProfile,
    body: &[u8],
    apply_effort: bool,
) -> serde_json::Result<Vec<u8>> {
    let mut fields: BTreeMap<String, &RawValue> = serde_json::from_slice(body)?;
    let model = to_raw_value(&profile.model)?;
    fields.insert("model".into(), &model);
    let updated_system;
    if let Some(label) = &profile.identity {
        let mut system = fields
            .get("system")
            .map(|v| serde_json::from_str(v.get()))
            .transpose()?
            .unwrap_or(Value::Null);
        add_identity(&mut system, label);
        updated_system = to_raw_value(&system)?;
        fields.insert("system".into(), &updated_system);
    }
    let updated_thinking;
    let updated_output_config;
    if apply_effort {
        if let Some(effort) = profile.effective_deepseek_effort() {
            let mut effort_fields = Map::new();
            for key in ["thinking", "output_config"] {
                if let Some(raw) = fields.get(key) {
                    effort_fields.insert(key.into(), serde_json::from_str(raw.get())?);
                }
            }
            apply_deepseek_effort_to_map(&mut effort_fields, effort);
            if let Some(thinking) = effort_fields.get("thinking") {
                updated_thinking = to_raw_value(thinking)?;
                fields.insert("thinking".into(), &updated_thinking);
            } else {
                fields.remove("thinking");
            }
            if let Some(output_config) = effort_fields.get("output_config") {
                updated_output_config = to_raw_value(output_config)?;
                fields.insert("output_config".into(), &updated_output_config);
            } else {
                fields.remove("output_config");
            }
            info!(
                provider = %profile.file_name,
                model = %profile.model,
                reasoning_effort = effort,
                "Applied DeepSeek Anthropic reasoning effort"
            );
        }
    }
    serde_json::to_vec(&fields)
}

pub(super) async fn prepare(profile: &ProviderProfile, req: Request) -> Result<Request, Response> {
    let (mut parts, body) = req.into_parts();
    if parts
        .headers
        .get_all("content-encoding")
        .iter()
        .any(|v| !v.as_bytes().eq_ignore_ascii_case(b"identity"))
    {
        return Err(relay_error(
            Protocol::Anthropic,
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "Expected uncompressed Messages JSON",
        ));
    }
    let bytes = axum::body::to_bytes(body, 64 * 1024 * 1024)
        .await
        .map_err(|_| {
            relay_error(
                Protocol::Anthropic,
                StatusCode::PAYLOAD_TOO_LARGE,
                "Cannot read Messages body within 64 MiB",
            )
        })?;
    let apply_effort = canonical_messages_path(parts.uri.path()) == Some("/v1/messages");
    let updated = rewrite(profile, &bytes, apply_effort).map_err(|_| {
        relay_error(
            Protocol::Anthropic,
            StatusCode::BAD_REQUEST,
            "Expected a JSON object Messages request",
        )
    })?;
    for header in ["content-length", "content-md5", "digest", "content-digest"] {
        parts.headers.remove(header);
    }
    Ok(Request::from_parts(parts, Body::from(updated)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn deepseek() -> Value {
        json!({"protocol":"anthropic","model":"deepseek-flash","base_url":"https://example.test","api_key":"test"})
    }

    fn profile(config: Value) -> ProviderProfile {
        parse_profile(
            "test.json".into(),
            config.as_object().unwrap(),
            "127.0.0.1:18787".parse().unwrap(),
            None,
        )
        .unwrap()
        .unwrap()
    }

    #[test]
    fn deepseek_routes_even_without_identity_or_with_override_disabled() {
        let mut config = deepseek();
        let p = profile(config.clone());
        assert!(p.route_messages);
        let body = br#"{"model":"claude-opus-5-5","messages":[]}"#;
        let result: Value = serde_json::from_slice(&rewrite(&p, body, true).unwrap()).unwrap();
        assert_eq!(result["model"], "deepseek-flash");
        assert!(result["system"]
            .as_str()
            .unwrap()
            .contains("deepseek-flash"));
        config["identity_override"] = json!(false);
        config["identity"] = json!("disabled");
        let p = profile(config);
        assert!(p.route_messages);
        let result: Value = serde_json::from_slice(&rewrite(&p, body, true).unwrap()).unwrap();
        assert_eq!(result, json!({"model":"deepseek-flash","messages":[]}));
    }

    #[test]
    fn deepseek_rewrite_applies_reasoning_effort_only_for_messages() {
        let mut config = deepseek();
        config["identity_override"] = json!(false);
        config["reasoning_effort"] = json!("max");
        let mut p = profile(config);
        assert_eq!(p.effective_deepseek_effort(), Some("max"));

        let input = json!({
            "model": "claude-opus-5-5",
            "thinking": {"type": "adaptive", "budget_tokens": 1024},
            "output_config": {"effort": "low", "format": {"type": "json_schema"}},
            "tool_choice": {"type": "tool", "name": "bash"},
            "messages": [{"role": "user", "content": "hi"}]
        });
        let raw = serde_json::to_vec(&input).unwrap();

        // /v1/messages applies effort, drops budget_tokens, keeps extra output_config keys and preserves tool_choice.
        let result: Value = serde_json::from_slice(&rewrite(&p, &raw, true).unwrap()).unwrap();
        assert_eq!(result["model"], "deepseek-flash");
        assert_eq!(result["thinking"], json!({"type": "enabled"}));
        assert_eq!(
            result["output_config"],
            json!({"effort": "max", "format": {"type": "json_schema"}})
        );
        assert_eq!(result["tool_choice"], input["tool_choice"]);

        // /v1/messages/count_tokens does not mutate thinking / output_config / tool_choice.
        let count_result: Value =
            serde_json::from_slice(&rewrite(&p, &raw, false).unwrap()).unwrap();
        assert_eq!(count_result["model"], "deepseek-flash");
        assert_eq!(count_result["thinking"], input["thinking"]);
        assert_eq!(count_result["output_config"], input["output_config"]);
        assert_eq!(count_result["tool_choice"], input["tool_choice"]);

        // Runtime override to "none" disables thinking and removes output_config.effort.
        p.reasoning_effort = Some("none".into());
        let none_input = json!({
            "model": "claude-opus-5-5",
            "output_config": {"effort": "high"},
            "tool_choice": {"type": "tool", "name": "bash"},
            "messages": []
        });
        let none_result: Value = serde_json::from_slice(
            &rewrite(&p, &serde_json::to_vec(&none_input).unwrap(), true).unwrap(),
        )
        .unwrap();
        assert_eq!(none_result["thinking"], json!({"type": "disabled"}));
        assert!(none_result.get("output_config").is_none());
        assert_eq!(none_result["tool_choice"], none_input["tool_choice"]);

        // Runtime override to "default" clears static config override and passes client fields through.
        p.reasoning_effort = Some("default".into());
        let default_result: Value =
            serde_json::from_slice(&rewrite(&p, &raw, true).unwrap()).unwrap();
        assert_eq!(default_result["thinking"], input["thinking"]);
        assert_eq!(default_result["output_config"], input["output_config"]);
        assert_eq!(default_result["tool_choice"], input["tool_choice"]);
    }

    #[test]
    fn corrects_system_declarations_without_touching_user_text_or_cache_controls() {
        let cli = "You are Claude Code, Anthropic's official CLI for Claude.";
        let model = "You are powered by the model named Claude Opus 5.5. The exact model ID is claude-opus-5-5. Keep this.";
        let p = profile(deepseek());
        for system in [
            json!(format!("{cli}\n{model}")),
            json!([
                {"type":"text","text":cli,"cache_control":{"type":"ephemeral"}},
                {"type":"text","text":model}
            ]),
        ] {
            let input = json!({"system":system,"messages":[{"role":"user","content":model}]});
            let actual: Value = serde_json::from_slice(
                &rewrite(&p, &serde_json::to_vec(&input).unwrap(), true).unwrap(),
            )
            .unwrap();
            let text = actual["system"].to_string();
            assert!(text.contains("deepseek-flash") && text.contains("Keep this."));
            assert!(!text.contains("claude-opus") && !text.contains("You are Claude Code"));
            assert_eq!(
                text.matches("Your upstream model is deepseek-flash.").count(),
                1
            );
            assert_eq!(actual["messages"], input["messages"]);
            if system.is_array() {
                assert_eq!(
                    actual["system"][0]["cache_control"],
                    system[0]["cache_control"]
                );
            }
        }
    }

    #[test]
    fn correct_client_declarations_merges_duplicate_model_sentences_and_skips_quotes() {
        let mut combined = "You are powered by the model named Claude Opus 5.5. The exact model ID is claude-opus-5-5. Keep this.\n\
\"You are powered by the model named Claude Opus 5.5. The exact model ID is claude-opus-5-5.\"\n\
You are powered by the model named Claude Opus 5.5. The exact model ID is claude-opus-5-5.\n"
            .to_string();
        correct_client_declarations(&mut combined, "deepseek-flash");
        assert_eq!(
            combined,
            "Your upstream model is deepseek-flash. Keep this.\n\
\"You are powered by the model named Claude Opus 5.5. The exact model ID is claude-opus-5-5.\"\n\
Your upstream model is deepseek-flash.\n"
        );
    }

    #[tokio::test]
    async fn prepare_applies_effort_for_trailing_slash_messages_but_not_count_tokens() {
        let mut config = deepseek();
        config["reasoning_effort"] = json!("max");
        let p = profile(config);
        let payload = json!({
            "model": "claude-opus-5-5",
            "tool_choice": {"type": "tool", "name": "get_weather"},
            "messages": [{"role": "user", "content": "hi"}]
        });

        let msg_req = Request::post("/v1/messages/?beta=true")
            .header("content-type", "application/json")
            .body(Body::from(payload.to_string()))
            .unwrap();
        let prepared_msg = prepare(&p, msg_req).await.unwrap();
        let msg_bytes = axum::body::to_bytes(prepared_msg.into_body(), 1024 * 1024)
            .await
            .unwrap();
        let msg_json: Value = serde_json::from_slice(&msg_bytes).unwrap();
        assert_eq!(msg_json["model"], "deepseek-flash");
        assert_eq!(msg_json["thinking"], json!({"type": "enabled"}));
        assert_eq!(msg_json["output_config"]["effort"], "max");
        assert_eq!(msg_json["tool_choice"], payload["tool_choice"]);

        let count_req = Request::post("/v1/messages/count_tokens/?beta=true")
            .header("content-type", "application/json")
            .body(Body::from(payload.to_string()))
            .unwrap();
        let prepared_count = prepare(&p, count_req).await.unwrap();
        let count_bytes = axum::body::to_bytes(prepared_count.into_body(), 1024 * 1024)
            .await
            .unwrap();
        let count_json: Value = serde_json::from_slice(&count_bytes).unwrap();
        assert_eq!(count_json["model"], "deepseek-flash");
        assert!(count_json.get("thinking").is_none());
        assert!(count_json.get("output_config").is_none());
        assert_eq!(count_json["tool_choice"], payload["tool_choice"]);
    }

    #[test]
    fn configured_identity_applies_to_adapters_without_rewriting_the_client_model() {
        for protocol in ["gemini-interactions", "openai-responses"] {
            let p = profile(
                json!({"protocol":protocol,"identity":"example model","model":"test","base_url":"https://example.test","api_key":"test"}),
            );
            assert!(!p.route_messages);
            let mut request = json!({"model":"client","system":"Keep this."});
            apply_identity(&p, &mut request);
            assert_eq!(request["model"], "client");
            assert!(request["system"]
                .as_str()
                .unwrap()
                .contains("example model"));
        }
    }
}
