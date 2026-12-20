use super::*;
use crate::tests::sse_values;

#[test]
fn cached_usage_excludes_cached_input_and_saturates() {
    for (input, cached, expected) in [(100, 60, 40), (100, 0, 100), (10, 20, 0)] {
        let usage = gemini_interaction_usage_to_anthropic(&json!({
            "total_input_tokens":input,"total_cached_tokens":cached,
            "total_output_tokens":7,"total_thought_tokens":3
        }), 999);
        assert_eq!(usage["input_tokens"], expected);
        assert_eq!(usage["cache_read_input_tokens"], cached);
        assert_eq!(usage["output_tokens"], 10);
    }
    assert_eq!(gemini_interaction_usage_to_anthropic(&json!({}), 42)["input_tokens"], 42);
}

#[test]
fn transcript_continues_after_cache_markers_move_but_not_payload_changes() {
    let system = json!([{"type":"text","text":"system","cache_control":{"type":"ephemeral"}}]);
    let history = vec![
        json!({"role":"user","cache_control":{"type":"ephemeral"},"content":[
            {"type":"tool_result","tool_use_id":"old","content":[
                {"type":"text","text":"result","cache_control":{"type":"ephemeral"}}
            ],"cache_control":{"type":"ephemeral"}},
            {"type":"text","text":"question","cache_control":{"type":"ephemeral"}}
        ]}),
        json!({"role":"assistant","content":[{"type":"text","text":"answer"}]}),
    ];
    let state = InteractionContinuationState::default();
    let key = interaction_transcript_cache_key("profile", Some(&system), &history);
    write_interaction_continuation_cache(&state).transcripts.insert(key, "previous".into());
    let mut next = json!({"system":[{"type":"text","text":"system"}], "messages":[
        {"role":"user","content":[
            {"type":"tool_result","tool_use_id":"old","content":[{"type":"text","text":"result"}]},
            {"type":"text","text":"question"}
        ]},
        history[1],
        {"role":"user","content":[{"type":"text","text":"next","cache_control":{"type":"ephemeral"}}]}
    ]});
    let continuation = interaction_continuation_for_request("profile", &next,
        next["messages"].as_array().unwrap(), &state).unwrap();
    assert_eq!(continuation.previous_id, "previous");
    assert_eq!(continuation.kind, "transcript");
    next["messages"][0]["content"][1]["text"] = json!("changed");
    assert!(interaction_continuation_for_request("profile", &next,
        next["messages"].as_array().unwrap(), &state).is_none());

    let mut tool = json!({"role":"assistant","content":[{"type":"tool_use",
        "id":"call","name":"test","input":{"cache_control":"payload"}}]});
    let before = interaction_transcript_cache_key("profile", None, &[tool.clone()]);
    tool["content"][0]["input"]["cache_control"] = json!("different payload");
    assert_ne!(before, interaction_transcript_cache_key("profile", None, &[tool]));
}

#[test]
fn thinking_defaults_and_legacy_levels_are_valid() {
    let options = GeminiOptions::default();
    for (model, expected) in [("gemini-4-neon", "high"), ("gemini-4-hydrogen", "high"),
        ("gemini-4-carbon", "medium"), ("gemini-4-argon", "medium"),
        ("gemini-3-pro-preview", "high")] {
        assert_eq!(interaction_thinking_level(&Value::Null, &options, model, None).as_deref(), Some(expected));
    }
    for request in [json!({"output_config":{"effort":"medium"}}),
        json!({"thinking":{"budget_tokens":4096}})] {
        assert_eq!(interaction_thinking_level(&request, &options, "gemini-3-pro-preview", None).as_deref(), Some("high"));
    }
    assert_eq!(interaction_thinking_level(&json!({"thinking":{"type":"disabled"}}),
        &options, "gemini-2.5-flash", None).as_deref(), Some("low"));
    assert_eq!(normalize_gemini_thinking_level("none", "gemini-2.0-flash"), Some("minimal"));
    for protocol in ["gemini", "gemini-interactions"] {
        let config = json!({"protocol":protocol,"model":"gemini-4-neon",
            "base_url":"https://example.test/v1beta","api_key":"test"});
        let profile = parse_profile("test".into(), config.as_object().unwrap(),
            "127.0.0.1:18787".parse().unwrap(), None).unwrap().unwrap();
        assert_eq!(selected_level(&profile).as_deref(), Some("default"));
        let mut body = json!({"generationConfig":{"maxOutputTokens":16},
            "generation_config":{"max_output_tokens":16}});
        profile.apply_reasoning_effort(body.as_object_mut().unwrap());
        if protocol == "gemini" {
            assert_eq!(body["generationConfig"]["thinkingConfig"]["thinkingLevel"], "HIGH");
            assert_eq!(body["generationConfig"]["maxOutputTokens"], 16);
        } else {
            assert_eq!(body["generation_config"]["thinking_level"], "high");
            assert_eq!(body["generation_config"]["max_output_tokens"], 16);
        }
    }
}

#[tokio::test]
async fn continuation_limit_is_reported_as_truncation_in_json_and_sse() {
    let interaction = json!({"id":"segment","status":"requires_continuation",
        "steps":[{"type":"model_output","content":[{"type":"text","text":"partial"}]}],
        "usage":{"total_input_tokens":100,"total_cached_tokens":60,"total_output_tokens":10}});
    let translated = translate_gemini_interactions_response_for_request(
        &interaction, "gemini-4-carbon", None, None, true).unwrap();
    assert_eq!(translated.message["stop_reason"], "max_tokens");
    assert_eq!(translated.message["usage"]["input_tokens"], 40);
    assert!(gemini_terminal_status("requires_continuation"));
    assert_eq!(interaction_stop_reason("requires_continuation", true), "max_tokens");
    let mut translator = GeminiInteractionsStreamTranslator::new("gemini-4-carbon".into(),
        "test".into(), json!({}), Arc::default(), 0, false);
    translator.process_payload(&json!({"event_type":"interaction.completed","interaction":interaction}).to_string()).unwrap();
    let values = sse_values(translator.finish().unwrap()).await;
    let delta = values.iter().find(|event| event["type"] == "message_delta").unwrap();
    assert_eq!(delta["delta"]["stop_reason"], "max_tokens");
    assert_eq!(delta["usage"]["input_tokens"], 40);
}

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
