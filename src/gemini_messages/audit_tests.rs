use super::*;
use crate::tests::sse_values;

#[tokio::test]
async fn repaired_tool_arguments_match_the_client_and_cached_content() {
    for (initial, delta, stop) in [
        (json!("{\"path\":"), json!("\"a\",}"), Value::Null),
        (json!({}), json!("{\"path\":\"a\""), Value::Null),
        (json!({}), Value::Null, json!({"path":"a"})),
        (json!({}), Value::Null, json!({})),
    ] {
        let mut translator = GeminiInteractionsStreamTranslator::new("gemini-4".into(),
            "test.json".into(), json!({"messages":[]}), Default::default(), 0, false);
        assert!(translator.process_payload(&json!({"event_type":"interaction.created", "error":null,
            "interaction":{"id":"i1","status":"in_progress"}}).to_string()).is_ok());
        assert!(translator.process_payload(&json!({"event_type":"step.start","index":0,
            "step":{"type":"function_call","id":"call1","name":"read","arguments":initial}}).to_string()).unwrap().is_empty());
        if !delta.is_null() {
            assert!(translator.process_payload(&json!({"event_type":"step.delta","index":0,
                "delta":{"type":"arguments_delta","arguments":delta}}).to_string()).unwrap().is_empty());
        }
        translator.process_payload(&json!({"event_type":"step.stop","index":0,"step":{"arguments":stop}}).to_string()).unwrap();
        translator.process_payload(&json!({"event_type":"interaction.completed","interaction":{"id":"i1","status":"completed"}}).to_string()).unwrap();
        let values = sse_values(translator.finish().unwrap()).await;
        let args: String = values.iter().filter_map(|event| event.pointer("/delta/partial_json").and_then(Value::as_str)).collect();
        let parsed: Value = serde_json::from_str(&args).unwrap();
        assert_eq!(parsed, translator.assistant_content[0]["input"]);
        assert!(translator.process_payload(r#"{"event_type":"error","error":{"message":"failure"}}"#).is_err());
    }
}

#[tokio::test]
async fn concurrent_continuations_persist_all_completed_requests() {
    let directory = env::temp_dir().join(format!("bridge-cache-test-{}", Uuid::new_v4()));
    fs::create_dir(&directory).unwrap();
    let state = continuations(&directory.join("bridge-state.json"));
    // Hold only the disk writer lock. Completing requests must still update the
    // memory cache without waiting for disk access on this single-thread runtime.
    let writer = state.read().unwrap().persistence_writer.clone();
    let guard = writer.lock().unwrap();
    for index in 0..32 {
        remember_interaction_continuation(&state, "profile", &json!({"messages":[{"role":"user","content":index.to_string()}]}),
            &format!("interaction-{index}"), &[], &[(format!("call-{index}"), "read".into())]);
    }
    assert_eq!(state.read().unwrap().transcripts.len(), 32);
    assert!(!directory.join("interaction-continuations.json").exists());
    drop(guard);
    tokio::time::timeout(Duration::from_secs(10), async {
        while Arc::strong_count(&state) != 1 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }).await.unwrap();
    let persisted = load_interaction_continuation_cache(&directory.join("interaction-continuations.json"));
    assert_eq!(persisted.calls.len(), 32);
    assert_eq!(persisted.transcripts.len(), 32);
    fs::remove_file(directory.join("interaction-continuations.json")).unwrap();
    fs::remove_dir(directory).unwrap();
}

#[test]
fn tool_loop_hashing_preserves_repeat_and_reset_semantics() {
    let mut messages = vec![];
    for index in 0..3 {
        messages.push(json!({"role":"assistant","content":[{"type":"tool_use","id":index.to_string(),
            "name":"read","input":{"b":2,"a":1}}]}));
        messages.push(json!({"role":"user","content":[{"type":"tool_result","tool_use_id":index.to_string(),
            "content":{"nested":["same", {"z":0,"a":1}]}}]}));
    }
    let repeated = repeated_interaction_tool_loop(&messages).unwrap();
    assert_eq!(repeated.repeats, 3);
    assert_eq!(repeated.names, ["read"]);
    messages[5]["content"][0]["is_error"] = json!(true);
    assert!(repeated_interaction_tool_loop(&messages).is_none());
    messages[5]["content"][0]["is_error"] = json!(false);
    messages.push(json!({"role":"user","content":"New task"}));
    assert!(repeated_interaction_tool_loop(&messages).is_none());
}

#[test]
fn token_count_includes_history_system_and_navigation_instructions() {
    let profile = InteractionProfile {
        saved_thinking_level: None, model: "gemini-4".into(), file_name:"test".into(),
        upstream_url:"https://example.test/v1beta/interactions".into(),
        count_url:Url::parse("https://example.test/v1beta/models/gemini-4:countTokens").unwrap(),
        context_window:None, credential_header:"x-goog-api-key", credential_value:"test".into(),
        client:Client::new(), options:Arc::new(GeminiOptions::default()),
    };
    let request = json!({"system":"Root instruction", "messages":[
        {"role":"system","content":"History instruction"}, {"role":"user","content":"Read source"}],
        "tools":[{"name":"Read","input_schema":{"type":"object","properties":{}}}]});
    let actual = translate_gemini_interactions_request(&request, &profile, &Default::default()).unwrap();
    let count = gemini_count_tokens_request(&request, &profile).unwrap();
    let system = count.pointer("/generateContentRequest/systemInstruction/parts/0/text").unwrap();
    assert_eq!(system, &actual["system_instruction"]);
    assert!(system.as_str().unwrap().contains("History instruction"));
    assert!(system.as_str().unwrap().contains(INTERACTION_SOURCE_NAVIGATION_COACH_INSTRUCTION));
}
