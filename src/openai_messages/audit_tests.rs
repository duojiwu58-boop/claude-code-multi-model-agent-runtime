use super::*;
use crate::tests::sse_values;

fn process(translator: &mut ResponsesStreamTranslator, event: Value) -> Result<Vec<Event>, String> {
    translator.process_frame(&SseFrame { event: None, data: event.to_string() })
}

#[test]
fn assistant_thinking_is_omitted_without_losing_text_or_tools() {
    let thinking = json!([
        {"type":"thinking","thinking":"private","signature":"opaque"},
        {"type":"redacted_thinking","data":"opaque"}
    ]);
    let mut chat = Vec::new();
    let mut responses = Vec::new();
    translate_assistant_message_for_chat(&thinking, &mut chat).unwrap();
    translate_assistant_message_for_responses(&thinking, &mut responses).unwrap();
    assert!(chat.is_empty() && responses.is_empty());
    let mut content = thinking.as_array().unwrap().clone();
    content.extend([
        json!({"type":"text","text":"Reading"}),
        json!({"type":"tool_use","id":"call1","name":"read","input":{"path":"a"}})
    ]);
    translate_assistant_message_for_chat(&json!(content), &mut chat).unwrap();
    translate_assistant_message_for_responses(&json!(content), &mut responses).unwrap();
    assert_eq!(chat[0]["content"], "Reading");
    assert_eq!(chat[0]["tool_calls"][0]["id"], "call1");
    assert_eq!(responses[0]["content"][0]["text"], "Reading");
    assert_eq!(responses[1]["call_id"], "call1");
    assert!(translate_assistant_message_for_chat(&json!([]), &mut chat).is_err());
    assert!(translate_assistant_message_for_responses(&json!([{"type":"unknown"}]), &mut responses).is_err());
}

#[test]
fn empty_user_message_cannot_reuse_previous_tool_result() {
    let mut messages = vec![json!({"role":"tool", "content":"prior"})];
    assert!(translate_user_message_for_chat(&json!([]), &mut messages).is_err());
}

#[tokio::test]
async fn refusal_text_survives_added_done_and_delta_variants_without_duplicates() {
    for variant in ["added", "done", "delta", "part_done"] {
        let mut translator = ResponsesStreamTranslator::new("demo".into());
        let mut events = Vec::new();
        match variant {
            "added" => events.extend(process(&mut translator, json!({
                "type":"response.content_part.added", "part":{"type":"refusal","refusal":"Cannot comply"}
            })).unwrap()),
            "delta" => events.extend(process(&mut translator, json!({
                "type":"response.refusal.delta", "delta":"Cannot "
            })).unwrap()),
            _ => {}
        }
        let done = if variant == "part_done" {
            json!({"type":"response.content_part.done","part":{"type":"refusal","refusal":"Cannot comply"}})
        } else {
            json!({"type":"response.refusal.done","refusal":"Cannot comply"})
        };
        events.extend(process(&mut translator, done.clone()).unwrap());
        assert!(process(&mut translator, done).unwrap().is_empty());
        events.extend(process(&mut translator, json!({"type":"response.completed"})).unwrap());
        let values = sse_values(events).await;
        let text: String = values.iter().filter_map(|event| event.pointer("/delta/text").and_then(Value::as_str)).collect();
        assert_eq!(text, "Cannot comply", "{variant}");
        assert!(values.iter().any(|event| event.pointer("/delta/stop_reason") == Some(&json!("refusal"))));
    }
}

#[test]
fn text_delta_after_stop_is_rejected() {
    let mut translator = ResponsesStreamTranslator::new("demo".into());
    process(&mut translator, json!({"type":"response.output_text.delta","delta":"hello"})).unwrap();
    process(&mut translator, json!({"type":"response.output_text.done","text":"hello"})).unwrap();
    assert!(process(&mut translator, json!({"type":"response.output_text.delta","delta":"late"})).is_err());
}

#[tokio::test]
async fn truncated_tools_end_with_max_tokens_but_completed_malformed_tools_fail() {
    for send_done in [false, true] {
        for truncated in [false, true] {
            let mut translator = ResponsesStreamTranslator::new("demo".into());
            process(&mut translator, json!({"type":"response.output_item.added","output_index":0,
                "item":{"type":"function_call","id":"fc1","call_id":"call1","name":"read","arguments":""}})).unwrap();
            process(&mut translator, json!({"type":"response.function_call_arguments.delta","output_index":0,"delta":"{\"path\":"})).unwrap();
            if send_done {
                process(&mut translator, json!({"type":"response.function_call_arguments.done","output_index":0,"arguments":"{\"path\":"})).unwrap();
            }
            let result = process(&mut translator, if truncated {
                json!({"type":"response.incomplete","response":{"incomplete_details":{"reason":"max_output_tokens"}}})
            } else { json!({"type":"response.completed"}) });
            if truncated {
                let values = sse_values(result.unwrap()).await;
                assert!(values.iter().any(|event| event.pointer("/delta/stop_reason") == Some(&json!("max_tokens"))));
            } else { assert!(result.is_err()); }
        }
    }
}
