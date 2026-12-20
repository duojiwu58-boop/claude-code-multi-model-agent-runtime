//! Phase 2 GPT-6.3-Astra regression tests: tool integrity, SSE chunking & limits,
//! reasoning budget & post-replay context control, deep probe accuracy, dynamic system
//! bloat protection, strict schema audit, Windows config recovery, three-state identity,
//! and native Persistent Reasoning passthrough.
use super::*;
use crate::tests::sse_values;
use std::sync::atomic::{AtomicUsize, Ordering};

fn make_profile(file_name: &str, config: Value) -> ProviderProfile {
    parse_profile(
        file_name.into(),
        config.as_object().unwrap(),
        "127.0.0.1:18787".parse().unwrap(),
        None,
    )
    .unwrap()
    .unwrap()
}

fn astra_profile(protocol: &str) -> ProviderProfile {
    make_profile(
        "astra.json",
        json!({
            "protocol": protocol,
            "model": "gpt-6.3-astra",
            "base_url": "https://example.test/v1",
            "api_key": "sk-phase2-secret-key-999999"
        }),
    )
}

async fn start_router(router: Router) -> (SocketAddr, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    (addr, handle)
}

fn sse_frame(data: Value) -> SseFrame {
    SseFrame {
        event: None,
        data: data.to_string(),
    }
}

fn build_state(
    profiles: Vec<ProviderProfile>,
    active_file: &str,
    token: &str,
    providers_dir: PathBuf,
    settings_dir: PathBuf,
    state_path: PathBuf,
) -> Arc<AppState> {
    let (shutdown_tx, _) = tokio::sync::watch::channel(false);
    Arc::new(AppState {
        openai_continuations: Default::default(),
        openai_diagnostics: Default::default(),
        gemini_continuations: Default::default(),
        routing: RwLock::new(ProviderRoutingState {
            profiles,
            active_file: active_file.into(),
            ..Default::default()
        }),
        shutdown_tx,
        local_auth_token: token.into(),
        fallback_api_key: None,
        settings_dir,
        providers_dir,
        bridge_state_path: state_path,
        listen: "127.0.0.1:18787".parse().unwrap(),
        gemini_proxy: None,
        admin_state_lock: Default::default(),
        deep_probe_in_flight: Default::default(),
    })
}

// ============================================================================
// A. Tool-Call Safety (P0-1, P0-2, P0-3)
// ============================================================================

#[tokio::test]
async fn phase2_a_empty_missing_null_whitespace_invalid_and_non_object_tool_arguments() {
    // 1. Explicit valid "{}" MUST succeed across all 4 normal-completion paths.
    let resp_ok = json!({
        "status": "completed",
        "output": [{"type": "function_call", "call_id": "c1", "name": "noop", "status": "completed", "arguments": "{}"}]
    });
    let r_msg = translate_responses_response("gpt-6.3-astra", &resp_ok).unwrap();
    assert_eq!(r_msg["stop_reason"], "tool_use");
    assert_eq!(r_msg["content"][0]["input"], json!({}));

    let chat_ok = json!({
        "choices": [{
            "message": {
                "role": "assistant",
                "tool_calls": [{"id": "c1", "type": "function", "function": {"name": "noop", "arguments": "{}"}}]
            },
            "finish_reason": "tool_calls"
        }]
    });
    let c_msg = translate_chat_response("gpt-6.3-astra", &chat_ok).unwrap();
    assert_eq!(c_msg["stop_reason"], "tool_use");
    assert_eq!(c_msg["content"][0]["input"], json!({}));

    // Responses SSE explicit "{}"
    let mut r_tr = ResponsesStreamTranslator::new("gpt-6.3-astra".into());
    let mut r_evs = r_tr.start_events().unwrap();
    r_evs.extend(r_tr.process_frame(&sse_frame(json!({
        "type": "response.output_item.added", "output_index": 0,
        "item": {"type": "function_call", "id": "fc1", "call_id": "c1", "name": "noop", "status": "in_progress", "arguments": ""}
    }))).unwrap());
    r_evs.extend(
        r_tr.process_frame(&sse_frame(json!({
            "type": "response.function_call_arguments.delta", "output_index": 0, "delta": "{}"
        })))
        .unwrap(),
    );
    r_evs.extend(r_tr.process_frame(&sse_frame(json!({
        "type": "response.output_item.done", "output_index": 0,
        "item": {"type": "function_call", "id": "fc1", "call_id": "c1", "name": "noop", "status": "completed", "arguments": "{}"}
    }))).unwrap());
    r_evs.extend(
        r_tr.process_frame(&sse_frame(json!({
            "type": "response.completed", "response": {"status": "completed"}
        })))
        .unwrap(),
    );
    let r_vals = sse_values(r_evs).await;
    assert_eq!(
        r_vals
            .iter()
            .find_map(|v| v.pointer("/delta/partial_json").and_then(Value::as_str)),
        Some("{}")
    );

    // Chat SSE explicit "{}"
    let mut c_tr = ChatStreamTranslator::new("gpt-6.3-astra".into());
    let mut c_evs = c_tr.start_events().unwrap();
    c_evs.extend(c_tr.process_frame(&sse_frame(json!({
        "choices": [{"delta": {"tool_calls": [{"index": 0, "id": "c1", "function": {"name": "noop", "arguments": "{}"}}]}, "finish_reason": "tool_calls"}]
    }))).unwrap());
    c_evs.extend(
        c_tr.process_frame(&SseFrame {
            event: None,
            data: "[DONE]".into(),
        })
        .unwrap(),
    );
    let c_vals = sse_values(c_evs).await;
    assert_eq!(
        c_vals
            .iter()
            .find_map(|v| v.pointer("/delta/partial_json").and_then(Value::as_str)),
        Some("{}")
    );

    // 2. Missing, null, empty, whitespace, invalid JSON, and valid non-object JSON MUST fail on all 4 completed paths!
    let bad_arg_cases: Vec<(&str, Option<Value>)> = vec![
        ("missing", None),
        ("null", Some(Value::Null)),
        ("empty_string", Some(json!(""))),
        ("whitespace_only", Some(json!("   \t\n "))),
        ("incomplete_json", Some(json!("{\"path\":"))),
        ("non_object_array", Some(json!("[1, 2]"))),
        ("non_object_string", Some(json!("\"hello\""))),
        ("non_object_number", Some(json!("42"))),
        ("non_object_bool", Some(json!("true"))),
        ("non_object_null", Some(json!("null"))),
        ("non_string_number", Some(json!(123))),
    ];

    for (label, arg_val) in bad_arg_cases {
        // Responses JSON
        let mut fc = json!({"type": "function_call", "call_id": "c1", "name": "read", "status": "completed"});
        if let Some(v) = &arg_val {
            fc.as_object_mut()
                .unwrap()
                .insert("arguments".into(), v.clone());
        }
        let resp = json!({"status": "completed", "output": [fc.clone()]});
        assert!(
            translate_responses_response("gpt-6.3-astra", &resp).is_err(),
            "Responses JSON must reject {label}"
        );

        // Chat JSON
        let mut func = json!({"name": "read"});
        if let Some(v) = &arg_val {
            func.as_object_mut()
                .unwrap()
                .insert("arguments".into(), v.clone());
        }
        let chat = json!({
            "choices": [{"message": {"role": "assistant", "tool_calls": [{"id": "c1", "type": "function", "function": func.clone()}]}, "finish_reason": "tool_calls"}]
        });
        assert!(
            translate_chat_response("gpt-6.3-astra", &chat).is_err(),
            "Chat JSON must reject {label}"
        );

        // Responses SSE
        let mut r_tr = ResponsesStreamTranslator::new("gpt-6.3-astra".into());
        let added = r_tr.process_frame(&sse_frame(json!({
            "type": "response.output_item.added", "output_index": 0, "item": fc
        })));
        let completed = added.and_then(|_| {
            r_tr.process_frame(&sse_frame(
                json!({"type": "response.completed", "response": {"status": "completed"}}),
            ))
        });
        assert!(completed.is_err(), "Responses SSE must reject {label}");

        // Chat SSE
        let mut c_tr = ChatStreamTranslator::new("gpt-6.3-astra".into());
        let step1 = c_tr.process_frame(&sse_frame(json!({
            "choices": [{"delta": {"tool_calls": [{"index": 0, "id": "c1", "function": func}]}, "finish_reason": "tool_calls"}]
        })));
        let step2 = step1.and_then(|_| {
            c_tr.process_frame(&SseFrame {
                event: None,
                data: "[DONE]".into(),
            })
        });
        assert!(step2.is_err(), "Chat SSE must reject {label}");
    }
}

#[tokio::test]
async fn phase2_a_abnormal_termination_drops_entire_tool_batch_across_all_four_paths() {
    // Test BOTH max_output_tokens/length AND content_filter, including when ALL tools look valid JSON!
    for (resp_reason, chat_reason, expected_stop, expected_trunc) in [
        (
            "max_output_tokens",
            "length",
            "max_tokens",
            Some("max_output_tokens"),
        ),
        (
            "content_filter",
            "content_filter",
            "refusal",
            Some("content_filter"),
        ),
    ] {
        // Case 1: Two completely valid tools + valid text, yet response ended abnormally -> drop ALL tools!
        let resp_all_valid = json!({
            "status": "incomplete",
            "incomplete_details": {"reason": resp_reason},
            "output": [
                {"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "Keep valid text."}]},
                {"type": "function_call", "call_id": "c1", "name": "read", "status": "completed", "arguments": "{\"path\":\"a.rs\"}"},
                {"type": "function_call", "call_id": "c2", "name": "write", "status": "completed", "arguments": "{}"}
            ]
        });
        let detail =
            translate_responses_response_detailed("gpt-6.3-astra", &resp_all_valid).unwrap();
        assert_eq!(detail.message["stop_reason"], expected_stop);
        assert_eq!(
            detail.message["content"],
            json!([{"type": "text", "text": "Keep valid text."}])
        );
        assert_eq!(detail.tool_call_count, 0);
        assert!(detail.saw_truncated_tool);
        assert_eq!(detail.truncation_reason, expected_trunc);

        // Responses SSE parity for the exact same case!
        let mut r_tr = ResponsesStreamTranslator::new("gpt-6.3-astra".into());
        let mut r_evs = r_tr.start_events().unwrap();
        for ev in [
            json!({"type": "response.output_text.delta", "output_index": 0, "content_index": 0, "delta": "Keep valid text."}),
            json!({"type": "response.output_item.added", "output_index": 1, "item": {"type": "function_call", "id": "fc1", "call_id": "c1", "name": "read", "arguments": ""}}),
            json!({"type": "response.function_call_arguments.delta", "output_index": 1, "delta": "{\"path\":\"a.rs\"}"}),
            json!({"type": "response.output_item.done", "output_index": 1, "item": {"type": "function_call", "id": "fc1", "call_id": "c1", "name": "read", "status": "completed", "arguments": "{\"path\":\"a.rs\"}"}}),
            json!({"type": "response.output_item.added", "output_index": 2, "item": {"type": "function_call", "id": "fc2", "call_id": "c2", "name": "write", "arguments": "{}"}}),
            json!({"type": "response.incomplete", "response": {"status": "incomplete", "incomplete_details": {"reason": resp_reason}}}),
        ] {
            r_evs.extend(r_tr.process_frame(&sse_frame(ev)).unwrap());
        }
        let r_vals = sse_values(r_evs).await;
        assert!(!r_vals
            .iter()
            .any(|v| v.pointer("/content_block/type") == Some(&json!("tool_use"))));
        assert_eq!(r_tr.tool_call_count, 0);
        assert!(r_tr.saw_truncated_tool);
        assert_eq!(r_tr.truncation_reason, expected_trunc);
        assert!(r_vals
            .iter()
            .any(|v| v.pointer("/delta/stop_reason") == Some(&json!(expected_stop))));

        // Chat JSON parity for the exact same case!
        let chat_all_valid = json!({
            "choices": [{
                "message": {
                    "role": "assistant",
                    "content": "Keep valid text.",
                    "tool_calls": [
                        {"id": "c1", "type": "function", "function": {"name": "read", "arguments": "{\"path\":\"a.rs\"}"}},
                        {"id": "c2", "type": "function", "function": {"name": "write", "arguments": "{}"}}
                    ]
                },
                "finish_reason": chat_reason
            }]
        });
        let c_detail = translate_chat_response_detailed("gpt-6.3-astra", &chat_all_valid).unwrap();
        assert_eq!(c_detail.message["stop_reason"], expected_stop);
        assert_eq!(
            c_detail.message["content"],
            json!([{"type": "text", "text": "Keep valid text."}])
        );
        assert_eq!(c_detail.tool_call_count, 0);
        assert!(c_detail.saw_truncated_tool);
        assert_eq!(c_detail.truncation_reason, expected_trunc);

        // Chat SSE parity!
        let mut c_tr = ChatStreamTranslator::new("gpt-6.3-astra".into());
        let mut c_evs = c_tr.start_events().unwrap();
        for ev in [
            json!({"choices": [{"delta": {"content": "Keep valid text."}}]}),
            json!({"choices": [{"delta": {"tool_calls": [{"index": 0, "id": "c1", "function": {"name": "read", "arguments": "{\"path\":\"a.rs\"}"}}, {"index": 1, "id": "c2", "function": {"name": "write", "arguments": "{}"}}]}, "finish_reason": chat_reason}]}),
        ] {
            c_evs.extend(c_tr.process_frame(&sse_frame(ev)).unwrap());
        }
        c_evs.extend(
            c_tr.process_frame(&SseFrame {
                event: None,
                data: "[DONE]".into(),
            })
            .unwrap(),
        );
        let c_vals = sse_values(c_evs).await;
        assert!(!c_vals
            .iter()
            .any(|v| v.pointer("/content_block/type") == Some(&json!("tool_use"))));
        assert_eq!(c_tr.tool_call_count, 0);
        assert!(c_tr.saw_truncated_tool);
        assert_eq!(c_tr.truncation_reason, expected_trunc);
        assert!(c_vals
            .iter()
            .any(|v| v.pointer("/delta/stop_reason") == Some(&json!(expected_stop))));

        // Case 2: Tool name started with NO arguments yet (empty string) and immediately truncated!
        let mut r_empty = ResponsesStreamTranslator::new("gpt-6.3-astra".into());
        r_empty.process_frame(&sse_frame(json!({
            "type": "response.output_item.added", "output_index": 0,
            "item": {"type": "function_call", "id": "fc0", "call_id": "c0", "name": "rm_rf", "status": "in_progress", "arguments": ""}
        }))).unwrap();
        let evs = r_empty
            .process_frame(&sse_frame(json!({
                "type": "response.incomplete",
                "response": {"status": "incomplete", "incomplete_details": {"reason": resp_reason}}
            })))
            .unwrap();
        let vals = sse_values(evs).await;
        assert!(!vals
            .iter()
            .any(|v| v.pointer("/content_block/type") == Some(&json!("tool_use"))));
        assert_eq!(r_empty.tool_call_count, 0);
    }

    // Error states (failed, cancelled, premature EOF) MUST fail explicitly and never disguise as ok!
    assert!(translate_responses_response(
        "gpt-6.3-astra",
        &json!({"status": "failed", "error": {"message": "boom"}})
    )
    .is_err());
    assert!(
        translate_responses_response("gpt-6.3-astra", &json!({"status": "cancelled"})).is_err()
    );
    let mut eof_chat = ChatStreamTranslator::new("gpt-6.3-astra".into());
    eof_chat.process_frame(&sse_frame(json!({"choices": [{"delta": {"tool_calls": [{"index": 0, "id": "c1", "function": {"name": "read", "arguments": "{}"}}]}}]}))).unwrap();
    assert!(eof_chat.finish_eof().is_err());
    let mut eof_resp = ResponsesStreamTranslator::new("gpt-6.3-astra".into());
    eof_resp.process_frame(&sse_frame(json!({"type": "response.output_item.added", "output_index": 0, "item": {"type": "function_call", "call_id": "c1", "name": "read", "arguments": "{}"}}))).unwrap();
    assert!(eof_resp.finish_eof().is_err());
}

#[tokio::test]
async fn phase2_a_responses_and_chat_sse_lifecycle_merging_duplicates_and_conflicts() {
    // 1. Partial text + tool 1 streamed, then response.completed supplies tool 2 + authoritative status!
    let mut tr = ResponsesStreamTranslator::new("gpt-6.3-astra".into());
    let mut evs = tr.start_events().unwrap();
    evs.extend(tr.process_frame(&sse_frame(json!({
        "type": "response.output_text.delta", "output_index": 0, "content_index": 0, "delta": "Checking"
    }))).unwrap());
    evs.extend(tr.process_frame(&sse_frame(json!({
        "type": "response.output_item.added", "output_index": 1,
        "item": {"type": "function_call", "id": "fc1", "call_id": "call_1", "name": "read", "status": "in_progress", "arguments": ""}
    }))).unwrap());
    evs.extend(tr.process_frame(&sse_frame(json!({
        "type": "response.function_call_arguments.delta", "output_index": 1, "item_id": "fc1", "delta": "{\"p\":\"1\"}"
    }))).unwrap());
    // Duplicate identical output_item.done (no sequence_number) MUST be idempotent!
    let done1 = json!({
        "type": "response.output_item.done", "output_index": 1,
        "item": {"type": "function_call", "id": "fc1", "call_id": "call_1", "name": "read", "status": "completed", "arguments": "{\"p\":\"1\"}"}
    });
    evs.extend(tr.process_frame(&sse_frame(done1.clone())).unwrap());
    evs.extend(tr.process_frame(&sse_frame(done1)).unwrap());
    // response.completed carries authoritative output with text suffix + tool 1 + NEW tool 2!
    let completed = json!({
        "type": "response.completed",
        "response": {
            "status": "completed",
            "output": [
                {"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "Checking now."}]},
                {"type": "function_call", "id": "fc1", "call_id": "call_1", "name": "read", "status": "completed", "arguments": "{\"p\":\"1\"}"},
                {"type": "function_call", "id": "fc2", "call_id": "call_2", "name": "search", "status": "completed", "arguments": "{\"q\":\"x\"}"}
            ]
        }
    });
    evs.extend(tr.process_frame(&sse_frame(completed.clone())).unwrap());
    // Duplicate response.completed is safely ignored after finished.
    assert!(tr.process_frame(&sse_frame(completed)).unwrap().is_empty());

    let vals = sse_values(evs).await;
    let text: String = vals
        .iter()
        .filter_map(|v| v.pointer("/delta/text").and_then(Value::as_str))
        .collect();
    assert_eq!(text, "Checking now.");
    let tool_names: Vec<&str> = vals
        .iter()
        .filter(|v| v.pointer("/content_block/type") == Some(&json!("tool_use")))
        .filter_map(|v| v.pointer("/content_block/name").and_then(Value::as_str))
        .collect();
    assert_eq!(tool_names, vec!["read", "search"]);
    assert_eq!(tr.tool_call_count, 2);

    // 2. Contradictory final arguments vs delta MUST fail!
    let mut conflict_args = ResponsesStreamTranslator::new("gpt-6.3-astra".into());
    conflict_args.process_frame(&sse_frame(json!({
        "type": "response.output_item.added", "output_index": 0,
        "item": {"type": "function_call", "id": "fc1", "call_id": "c1", "name": "write", "arguments": ""}
    }))).unwrap();
    conflict_args.process_frame(&sse_frame(json!({
        "type": "response.function_call_arguments.delta", "output_index": 0, "delta": "{\"path\":\"safe.txt\"}"
    }))).unwrap();
    assert!(conflict_args.process_frame(&sse_frame(json!({
        "type": "response.function_call_arguments.done", "output_index": 0, "arguments": "{\"path\":\"/etc/passwd\"}"
    }))).is_err());

    // 3. Contradictory tool name / call_id in Responses & Chat SSE MUST fail!
    let mut conflict_name = ResponsesStreamTranslator::new("gpt-6.3-astra".into());
    conflict_name.process_frame(&sse_frame(json!({
        "type": "response.output_item.added", "output_index": 0,
        "item": {"type": "function_call", "id": "fc1", "call_id": "c1", "name": "read", "arguments": ""}
    }))).unwrap();
    assert!(conflict_name.process_frame(&sse_frame(json!({
        "type": "response.output_item.done", "output_index": 0,
        "item": {"type": "function_call", "id": "fc1", "call_id": "c1", "name": "delete", "status": "completed", "arguments": "{}"}
    }))).is_err());

    let mut chat_conflict = ChatStreamTranslator::new("gpt-6.3-astra".into());
    chat_conflict.process_frame(&sse_frame(json!({
        "choices": [{"delta": {"tool_calls": [{"index": 0, "id": "c1", "function": {"name": "read", "arguments": "{"}}]}}]
    }))).unwrap();
    assert!(chat_conflict.process_frame(&sse_frame(json!({
        "choices": [{"delta": {"tool_calls": [{"index": 0, "id": "c2", "function": {"name": "read", "arguments": "}"}}]}}]
    }))).is_err());

    // 4. Chat SSE conflicting finish_reason or delta after finish_reason MUST fail!
    let mut chat_post_finish = ChatStreamTranslator::new("gpt-6.3-astra".into());
    chat_post_finish
        .process_frame(&sse_frame(json!({
            "choices": [{"delta": {"content": "ok"}, "finish_reason": "stop"}]
        })))
        .unwrap();
    assert!(chat_post_finish
        .process_frame(&sse_frame(json!({
            "choices": [{"delta": {"content": "late"}}]
        })))
        .is_err());
}

// ============================================================================
// B. SSE Large Tool Arguments, Buffer Limits & Ping Heartbeat (P0-4..P0-7)
// ============================================================================

#[tokio::test]
async fn phase2_b_sse_large_tool_arguments_chunking_utf8_escapes_and_exact_reassembly() {
    // 1. Small arguments are NOT forcibly split.
    let small = r#"{"cmd":"echo ok"}"#;
    let mut small_tr = ResponsesStreamTranslator::new("gpt-6.3-astra".into());
    small_tr.process_frame(&sse_frame(json!({
        "type": "response.output_item.added", "output_index": 0,
        "item": {"type": "function_call", "id": "fc0", "call_id": "c0", "name": "bash", "status": "completed", "arguments": small}
    }))).unwrap();
    let small_evs = small_tr
        .process_frame(&sse_frame(
            json!({"type": "response.completed", "response": {"status": "completed"}}),
        ))
        .unwrap();
    let small_vals = sse_values(small_evs).await;
    let small_chunks: Vec<&str> = small_vals
        .iter()
        .filter_map(|v| v.pointer("/delta/partial_json").and_then(Value::as_str))
        .collect();
    assert_eq!(small_chunks, vec![small]);

    // 2. Test around 16 KiB boundary, 64 KiB, 256 KiB, 1 MiB, multi-byte Chinese/emoji, and heavy escapes!
    let payloads: Vec<(&str, String)> = vec![
        (
            "16kib_minus_1",
            serde_json::to_string(&json!({"d": "a".repeat(16 * 1024 - 10)})).unwrap(),
        ),
        (
            "16kib_exact",
            serde_json::to_string(&json!({"d": "b".repeat(16 * 1024)})).unwrap(),
        ),
        (
            "16kib_plus_1",
            serde_json::to_string(&json!({"d": "c".repeat(16 * 1024 + 1)})).unwrap(),
        ),
        (
            "64kib_utf8_emoji",
            serde_json::to_string(&json!({"content": "中文测试🚀🎉🔥边界\n".repeat(3000)}))
                .unwrap(),
        ),
        (
            "256kib_heavy_escapes",
            serde_json::to_string(&json!({"code": "let s = \"a\\\\b\\n\\t\";\n".repeat(11000)}))
                .unwrap(),
        ),
        (
            "1mib_source",
            serde_json::to_string(
                &json!({"file": "fn main() { println!(\"hello 世界 🚀\"); }\n".repeat(26000)}),
            )
            .unwrap(),
        ),
    ];

    for (label, raw_args) in &payloads {
        // Responses SSE (also verifying lazy 1-event-at-a-time streaming!)
        let mut r_tr = ResponsesStreamTranslator::new("gpt-6.3-astra".into());
        let mut all_evs = r_tr.start_events().unwrap();
        all_evs.extend(r_tr.process_frame_lazy(&sse_frame(json!({
            "type": "response.output_item.added", "output_index": 0,
            "item": {"type": "function_call", "id": "fc1", "call_id": "call_big", "name": "Write", "status": "completed", "arguments": raw_args}
        }))).unwrap());
        all_evs.extend(
            r_tr.process_frame_lazy(&sse_frame(json!({
                "type": "response.completed", "response": {"status": "completed"}
            })))
            .unwrap(),
        );
        // Must have queued lazy events rather than pre-materializing everything in Vec<Event>!
        assert!(r_tr.has_pending_events(), "{label}: should emit lazily");
        let mut lazy_count = 0usize;
        while let Some(ev) = r_tr.next_pending_event().unwrap() {
            lazy_count += 1;
            all_evs.push(ev);
        }
        assert!(
            lazy_count >= 5,
            "{label}: start+delta(s)+stop+message_delta+message_stop"
        );

        let vals = sse_values(all_evs).await;
        // Verify exact event ordering: message_start, content_block_start, N*input_json_delta, content_block_stop, message_delta, message_stop
        assert_eq!(vals[0]["type"], "message_start", "{label}");
        assert_eq!(vals[1]["type"], "content_block_start", "{label}");
        assert_eq!(
            vals[vals.len() - 3]["type"],
            "content_block_stop",
            "{label}"
        );
        assert_eq!(vals[vals.len() - 2]["type"], "message_delta", "{label}");
        assert_eq!(vals[vals.len() - 1]["type"], "message_stop", "{label}");

        let mut reassembled = String::new();
        let mut delta_count = 0usize;
        for v in &vals[2..vals.len() - 3] {
            assert_eq!(v["type"], "content_block_delta", "{label}");
            assert_eq!(v["delta"]["type"], "input_json_delta", "{label}");
            let serialized_frame_len = v.to_string().len();
            assert!(
                serialized_frame_len <= TOOL_ARGS_SSE_CHUNK_TARGET_BYTES + 256,
                "{label}: outer JSON frame grew to {serialized_frame_len} bytes"
            );
            let part = v["delta"]["partial_json"].as_str().unwrap();
            reassembled.push_str(part);
            delta_count += 1;
        }
        assert_eq!(
            &reassembled, raw_args,
            "{label}: reassembled partial_json MUST equal original verbatim"
        );
        if raw_args.len() > TOOL_ARGS_SSE_CHUNK_TARGET_BYTES {
            assert!(delta_count > 1, "{label}: large args should be chunked");
        }

        // Chat SSE parity on the same payload!
        let mut c_tr = ChatStreamTranslator::new("gpt-6.3-astra".into());
        let mut c_evs = c_tr.start_events().unwrap();
        c_evs.extend(c_tr.process_frame(&sse_frame(json!({
            "choices": [{"delta": {"tool_calls": [{"index": 0, "id": "call_big", "function": {"name": "Write", "arguments": raw_args}}]}, "finish_reason": "tool_calls"}]
        }))).unwrap());
        c_evs.extend(
            c_tr.process_frame(&SseFrame {
                event: None,
                data: "[DONE]".into(),
            })
            .unwrap(),
        );
        let c_vals = sse_values(c_evs).await;
        let c_reassembled: String = c_vals
            .iter()
            .filter_map(|v| v.pointer("/delta/partial_json").and_then(Value::as_str))
            .collect();
        assert_eq!(
            &c_reassembled, raw_args,
            "{label}: Chat SSE reassembly mismatch"
        );
    }
}

#[test]
fn phase2_b_tool_argument_per_tool_8mib_and_request_16mib_and_block_count_limits() {
    // 1. Exact 8 MiB single tool succeeds AND finalizing it repeatedly does NOT double-count!
    let wrapper_overhead = r#"{"a":""}"#.len();
    let exact_8m_body = "x".repeat(MAX_STREAMED_TOOL_ARGUMENT_BYTES - wrapper_overhead);
    let exact_8m_json = format!(r#"{{"a":"{exact_8m_body}"}}"#);
    assert_eq!(exact_8m_json.len(), MAX_STREAMED_TOOL_ARGUMENT_BYTES);

    let mut tr = ResponsesStreamTranslator::new("gpt-6.3-astra".into());
    tr.process_frame_lazy(&sse_frame(json!({
        "type": "response.output_item.added", "output_index": 0,
        "item": {"type": "function_call", "id": "fc1", "call_id": "c1", "name": "write", "arguments": ""}
    }))).unwrap();
    tr.process_frame_lazy(&sse_frame(json!({
        "type": "response.function_call_arguments.delta", "output_index": 0, "delta": &exact_8m_json
    })))
    .unwrap();
    // Finalizing with identical full args MUST NOT double-count against 8 MiB / 16 MiB!
    tr.process_frame_lazy(&sse_frame(json!({
        "type": "response.function_call_arguments.done", "output_index": 0, "arguments": &exact_8m_json
    }))).unwrap();
    tr.process_frame_lazy(&sse_frame(json!({
        "type": "response.output_item.done", "output_index": 0,
        "item": {"type": "function_call", "id": "fc1", "call_id": "c1", "name": "write", "status": "completed", "arguments": &exact_8m_json}
    }))).unwrap();
    tr.process_frame_lazy(&sse_frame(json!({
        "type": "response.completed", "response": {"status": "completed"}
    })))
    .unwrap();
    assert_eq!(tr.tool_call_count, 1);

    // 2. Single tool 8 MiB + 1 byte MUST fail without leaking source text in error!
    let over_8m_tr = {
        let mut t = ResponsesStreamTranslator::new("gpt-6.3-astra".into());
        t.process_frame_lazy(&sse_frame(json!({
            "type": "response.output_item.added", "output_index": 0,
            "item": {"type": "function_call", "id": "fc1", "call_id": "c1", "name": "write", "arguments": ""}
        }))).unwrap();
        t.process_frame_lazy(&sse_frame(json!({
            "type": "response.function_call_arguments.delta", "output_index": 0, "delta": &exact_8m_json
        }))).unwrap();
        let err = t.process_frame_lazy(&sse_frame(json!({
            "type": "response.function_call_arguments.delta", "output_index": 0, "delta": "SECRET_OVERFLOW_MARKER"
        }))).unwrap_err();
        assert!(!err.contains("SECRET_OVERFLOW_MARKER"));
        t
    };
    assert!(!over_8m_tr.has_pending_events());
    assert_eq!(over_8m_tr.tool_call_count, 0);

    // 3. Cumulative 16 MiB limit across multiple parallel tools (3 x 6 MiB = 18 MiB > 16 MiB)!
    let chunk_6m = "y".repeat(6 * 1024 * 1024);
    let tool_6m_json = format!(r#"{{"a":"{chunk_6m}"}}"#);
    let mut multi = ResponsesStreamTranslator::new("gpt-6.3-astra".into());
    for i in 0..2usize {
        multi.process_frame_lazy(&sse_frame(json!({
            "type": "response.output_item.added", "output_index": i,
            "item": {"type": "function_call", "id": format!("fc{i}"), "call_id": format!("c{i}"), "name": "write", "arguments": ""}
        }))).unwrap();
        multi.process_frame_lazy(&sse_frame(json!({
            "type": "response.function_call_arguments.delta", "output_index": i, "delta": &tool_6m_json
        }))).unwrap();
    }
    multi.process_frame_lazy(&sse_frame(json!({
        "type": "response.output_item.added", "output_index": 2,
        "item": {"type": "function_call", "id": "fc2", "call_id": "c2", "name": "write", "arguments": ""}
    }))).unwrap();
    let cum_err = multi.process_frame_lazy(&sse_frame(json!({
        "type": "response.function_call_arguments.delta", "output_index": 2, "delta": &tool_6m_json
    }))).unwrap_err();
    assert!(cum_err.contains("Cumulative tool arguments"));
    assert!(!multi.has_pending_events());
    assert!(multi.tool_blocks.is_empty());

    // 4. Excessive empty tool blocks (> 256) rejected in BOTH Responses and Chat!
    let mut flood_r = ResponsesStreamTranslator::new("gpt-6.3-astra".into());
    for i in 0..MAX_BUFFERED_TOOL_BLOCKS {
        flood_r.process_frame_lazy(&sse_frame(json!({
            "type": "response.output_item.added", "output_index": i,
            "item": {"type": "function_call", "call_id": format!("c{i}"), "name": "noop", "arguments": "{}"}
        }))).unwrap();
    }
    assert!(flood_r.process_frame_lazy(&sse_frame(json!({
        "type": "response.output_item.added", "output_index": MAX_BUFFERED_TOOL_BLOCKS,
        "item": {"type": "function_call", "call_id": "overflow", "name": "noop", "arguments": "{}"}
    }))).is_err());

    let mut flood_c = ChatStreamTranslator::new("gpt-6.3-astra".into());
    for i in 0..MAX_BUFFERED_TOOL_BLOCKS {
        flood_c.process_frame_lazy(&sse_frame(json!({
            "choices": [{"delta": {"tool_calls": [{"index": i, "id": format!("c{i}"), "function": {"name": "noop", "arguments": "{}"}}]}}]
        }))).unwrap();
    }
    assert!(flood_c.process_frame_lazy(&sse_frame(json!({
        "choices": [{"delta": {"tool_calls": [{"index": MAX_BUFFERED_TOOL_BLOCKS, "id": "overflow", "function": {"name": "noop", "arguments": "{}"}}]}}]
    }))).is_err());
}

#[tokio::test]
async fn phase2_b_sse_ping_heartbeat_independent_of_idle_timeout_and_client_drop() {
    let make_diag_ctx = |store: Arc<RwLock<OpenAiDiagnosticsStore>>| StreamDiagnosticContext {
        store,
        started: Instant::now(),
        profile_file: "astra.json".into(),
        configured_model: "gpt-6.3-astra".into(),
        effective_effort: "high".into(),
        transport: "openai-responses",
        continuation_status: "fresh",
        cache_miss_reason: None,
        replay_reset_reason: None,
        system_update_count: 0,
        system_update_bytes: 0,
        replay_entry_bytes: None,
        replayed_reasoning_items: 0,
        build_meta: RequestBuildMeta::default(),
        upstream_status: 200,
        recorded: false,
    };

    // 1. Slow tool argument buffering emits standard Anthropic `ping` without fake text or partial tools!
    let (tx, rx) =
        tokio::sync::mpsc::unbounded_channel::<Result<axum::body::Bytes, std::io::Error>>();
    let upstream = stream::unfold(rx, |mut rx| async move {
        rx.recv().await.map(|item| (item, rx))
    });
    let producer = tokio::spawn(async move {
        let _ = tx.send(Ok(axum::body::Bytes::from(format!(
            "data: {}\n\n",
            json!({"type": "response.output_item.added", "output_index": 0, "item": {"type": "function_call", "id": "fc1", "call_id": "c1", "name": "write", "arguments": ""}})
        ))));
        tokio::time::sleep(Duration::from_millis(95)).await;
        let _ = tx.send(Ok(axum::body::Bytes::from(format!(
            "data: {}\n\n",
            json!({"type": "response.function_call_arguments.delta", "output_index": 0, "delta": "{\"a\":1}"})
        ))));
        let _ = tx.send(Ok(axum::body::Bytes::from(format!(
            "data: {}\n\n",
            json!({"type": "response.completed", "response": {"status": "completed"}})
        ))));
    });
    let store: Arc<RwLock<OpenAiDiagnosticsStore>> = Default::default();
    let tr = ResponsesStreamTranslator::new("gpt-6.3-astra".into());
    let init = tr.start_events().unwrap();
    let mut sse_stream = Box::pin(build_anthropic_sse_stream_from_bytes(
        upstream,
        Duration::from_millis(600),
        Duration::from_millis(35),
        init,
        StreamTranslator::Responses(Box::new(tr)),
        make_diag_ctx(store),
    ));
    let mut collected = Vec::new();
    while let Some(Ok(ev)) = sse_stream.next().await {
        collected.push(ev);
    }
    producer.await.unwrap();
    let vals = sse_values(collected).await;
    let ping_count = vals.iter().filter(|v| v["type"] == "ping").count();
    assert!(
        ping_count >= 1,
        "Expected >=1 ping during silent buffering, got {vals:?}"
    );
    assert!(!vals
        .iter()
        .any(|v| v.pointer("/delta/type") == Some(&json!("text_delta"))));
    assert_eq!(
        vals.iter()
            .find_map(|v| v.pointer("/delta/partial_json").and_then(Value::as_str)),
        Some("{\"a\":1}")
    );

    // 2. Ping MUST NOT mask real upstream idle timeout!
    let stalled = stream::pending::<Result<axum::body::Bytes, std::io::Error>>();
    let store_to: Arc<RwLock<OpenAiDiagnosticsStore>> = Default::default();
    let tr_to = ResponsesStreamTranslator::new("gpt-6.3-astra".into());
    let init_to = tr_to.start_events().unwrap();
    let mut stalled_stream = Box::pin(build_anthropic_sse_stream_from_bytes(
        stalled,
        Duration::from_millis(120),
        Duration::from_millis(30),
        init_to,
        StreamTranslator::Responses(Box::new(tr_to)),
        make_diag_ctx(store_to.clone()),
    ));
    let start = Instant::now();
    let mut timeout_evs = Vec::new();
    while let Some(Ok(ev)) = stalled_stream.next().await {
        timeout_evs.push(ev);
    }
    let elapsed = start.elapsed();
    assert!(
        elapsed < Duration::from_secs(2),
        "Stalled stream was masked by ping!"
    );
    let to_vals = sse_values(timeout_evs).await;
    assert!(to_vals.iter().any(|v| v["type"] == "ping"));
    assert!(to_vals.iter().any(|v| v["type"] == "error"
        && v["error"]["message"]
            .as_str()
            .unwrap_or("")
            .contains("idle timeout")));
    assert_eq!(
        store_to
            .read()
            .unwrap()
            .recent
            .back()
            .unwrap()
            .error_category,
        Some("timeout")
    );

    // 3. Client disconnect drops upstream immediately and records cancelled!
    struct DropFlag(Arc<AtomicUsize>);
    impl Drop for DropFlag {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }
    let dropped = Arc::new(AtomicUsize::new(0));
    let flag = DropFlag(dropped.clone());
    let hanging = stream::unfold(flag, |f| async move {
        let _guard = f;
        futures_util::future::pending::<
            Option<(Result<axum::body::Bytes, std::io::Error>, DropFlag)>,
        >()
        .await
    });
    let store_drop: Arc<RwLock<OpenAiDiagnosticsStore>> = Default::default();
    let tr_drop = ResponsesStreamTranslator::new("gpt-6.3-astra".into());
    let init_drop = tr_drop.start_events().unwrap();
    let mut drop_stream = Box::pin(build_anthropic_sse_stream_from_bytes(
        hanging,
        Duration::from_secs(30),
        Duration::from_millis(25),
        init_drop,
        StreamTranslator::Responses(Box::new(tr_drop)),
        make_diag_ctx(store_drop.clone()),
    ));
    let _first = drop_stream.next().await; // message_start
    let _second = drop_stream.next().await; // ping
    drop(drop_stream);
    assert_eq!(
        dropped.load(Ordering::SeqCst),
        1,
        "Upstream stream must drop immediately on client disconnect"
    );
    assert_eq!(
        store_drop
            .read()
            .unwrap()
            .recent
            .back()
            .unwrap()
            .error_category,
        Some("cancelled")
    );
}

// ============================================================================
// C. Reasoning Budget & Post-Replay Context Control (P0-8..P0-10)
// ============================================================================

#[test]
fn phase2_c_reasoning_budget_thresholds_efforts_caps_limits_and_post_replay() {
    let caps = capabilities_for_model("gpt-6.3-astra");
    assert_eq!(caps.context_window, Some(1_050_000));
    assert_eq!(caps.max_input_tokens, Some(922_000));
    assert_eq!(caps.max_output_tokens, Some(128_000));
    assert_eq!(caps.long_context_threshold, Some(272_000));

    // 1. Default expand_reasoning_budget: false respects client max_tokens strictly.
    let default_p = astra_profile("openai-responses");
    for req_tokens in [64u64, 256, 2048, 8192] {
        let d = resolve_output_budget(req_tokens, &default_p, &caps, Some("max"), 1000).unwrap();
        assert_eq!(d.effective_max_output, req_tokens);
        assert!(!d.expanded);
        assert!(!d.skipped_small_request);
    }

    // 2. Opt-in expand_reasoning_budget: true skips small requests (< 2048) and expands >= 2048!
    let expanded_p = make_profile(
        "exp.json",
        json!({
            "protocol": "openai-responses",
            "model": "gpt-6.3-astra",
            "expand_reasoning_budget": true,
            "base_url": "https://example.test/v1",
            "api_key": "k"
        }),
    );
    for small in [64u64, 128, 256, 512, 1024, 2047] {
        let d = resolve_output_budget(small, &expanded_p, &caps, Some("max"), 1000).unwrap();
        assert_eq!(
            d.effective_max_output, small,
            "small={small} must not expand"
        );
        assert!(!d.expanded, "small={small}");
        assert!(d.skipped_small_request, "small={small}");
    }
    for (effort, headroom) in [
        ("low", 4_096u64),
        ("medium", 8_192),
        ("high", 16_384),
        ("xhigh", 32_768),
        ("max", 49_152),
    ] {
        let d = resolve_output_budget(2048, &expanded_p, &caps, Some(effort), 1000).unwrap();
        assert_eq!(d.effective_max_output, 2048 + headroom, "effort={effort}");
        assert!(d.expanded, "effort={effort}");
        assert!(!d.skipped_small_request, "effort={effort}");
    }

    // 3. reasoning_budget_cap caps auto-expansion, NEVER lowers client's original requested budget!
    let capped_p = make_profile(
        "cap.json",
        json!({
            "protocol": "openai-responses",
            "model": "gpt-6.3-astra",
            "expand_reasoning_budget": true,
            "reasoning_budget_cap": 12000,
            "base_url": "https://example.test/v1",
            "api_key": "k"
        }),
    );
    let d_capped = resolve_output_budget(4096, &capped_p, &caps, Some("high"), 1000).unwrap();
    assert_eq!(d_capped.effective_max_output, 12_000);
    assert!(d_capped.expanded);
    let d_above_cap = resolve_output_budget(30_000, &capped_p, &caps, Some("high"), 1000).unwrap();
    assert_eq!(d_above_cap.effective_max_output, 30_000);
    assert!(!d_above_cap.expanded);

    // 4. Model hard output limit & integer overflow safety!
    let d_overflow =
        resolve_output_budget(u64::MAX, &expanded_p, &caps, Some("max"), u64::MAX).unwrap();
    assert_eq!(d_overflow.effective_max_output, 128_000);
    assert!(d_overflow.clamped_to_model_limit);
    assert!(d_overflow.cancelled_for_context);

    // 5. max_input_tokens (922,000) reached -> cancels expansion even when context_window (1,050,000) has 128,000 left!
    let d_max_in = resolve_output_budget(4096, &expanded_p, &caps, Some("high"), 922_000).unwrap();
    assert_eq!(d_max_in.effective_max_output, 4096);
    assert!(!d_max_in.expanded);
    assert!(d_max_in.cancelled_for_context);
    assert!(d_max_in.input_near_or_over_limit);
    assert!(d_max_in.long_context_warning);

    // 6. Post-replay input growth re-evaluates budget on FINAL wire + ignores encrypted_content ciphertext length!
    let tight_p = make_profile(
        "tight.json",
        json!({
            "protocol": "openai-responses",
            "model": "gpt-6.3-astra",
            "reasoning_effort": "high",
            "context_window": 10_000,
            "expand_reasoning_budget": true,
            "base_url": "https://example.test/v1",
            "api_key": "k"
        }),
    );
    let cache: Arc<RwLock<ResponsesContinuationCache>> = Default::default();
    let req1 = json!({
        "model": "claude",
        "max_tokens": 4096,
        "system": "Short system",
        "messages": [{"role": "user", "content": "hi"}]
    });
    let r1 = ResponsesReplay::prepare(&tight_p, "k", &req1, Some("s-budget"), cache.clone(), false)
        .unwrap();
    assert!(r1.build_meta.budget_expanded);
    assert!(r1.wire["max_output_tokens"].as_u64().unwrap() > 4096);

    // Return a response containing huge 200 KiB encrypted_content (should NOT count as 50k fake tokens!)
    // plus visible assistant text of ~12,000 ASCII chars (~3,000 tokens).
    let big_visible = "a".repeat(12_000);
    let huge_cipher = "Z".repeat(200 * 1024);
    let resp1 = json!({
        "id": "r1",
        "status": "completed",
        "output": [
            {"type": "reasoning", "id": "rs1", "summary": [], "encrypted_content": huge_cipher},
            {"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": big_visible}]}
        ]
    });
    let msg1 = translate_responses_response(&tight_p.model, &resp1).unwrap();
    assert_eq!(r1.remember(&resp1, &msg1), "stored");

    // Turn 2 adds another ~16,000 ASCII chars (~4,000 tokens) + updated system -> total ~7,500 tokens in 10,000 CW
    // so remaining context (~2,500) <= requested (4,096) => post-replay budget cancels expansion!
    let req2 = json!({
        "model": "claude",
        "max_tokens": 4096,
        "system": "b".repeat(8_000),
        "messages": [
            {"role": "user", "content": "hi"},
            {"role": "assistant", "content": msg1["content"]},
            {"role": "user", "content": "c".repeat(8_000)}
        ]
    });
    let r2 = ResponsesReplay::prepare(&tight_p, "k", &req2, Some("s-budget"), cache.clone(), false)
        .unwrap();
    assert_eq!(r2.status, "replayed");
    assert!(
        !r2.build_meta.budget_expanded,
        "post-replay input growth must cancel auto-expansion"
    );
    assert!(r2.build_meta.budget_cancelled_for_context);
    assert_eq!(r2.wire["max_output_tokens"], 4096);
    // Verify huge_cipher (200 KiB) did NOT blow up estimate to 50k+ tokens!
    let est = r2.build_meta.estimated_input_tokens.unwrap();
    assert!(
        est < 15_000,
        "encrypted_content must not be counted as raw text tokens, got {est}"
    );
}

// ============================================================================
// D. Deep Compatibility Probe Accuracy, Effort & Isolation (P0-11..P0-13)
// ============================================================================

#[tokio::test]
async fn phase2_d_deep_probe_status_matrix_isolation_concurrency_and_effort_control() {
    #[derive(Clone, Default)]
    struct MockMode {
        count_mode: &'static str, // "ok" | "404" | "timeout"
        sse_mode: &'static str,   // "ok" | "incomplete" | "fake_string"
        model_override: Option<&'static str>,
        include_reasoning: bool,
        reject_max_effort: bool,
        exhaust_effort_budget: bool,
        bad_structured_output: bool,
        slow_ms: u64,
    }

    let run_probe = |protocol: &'static str, effort: &'static str, mode: MockMode| async move {
        let seen_wires = Arc::new(std::sync::Mutex::new(Vec::<Value>::new()));
        let seen_clone = seen_wires.clone();
        let m = mode.clone();
        let upstream = Router::new().fallback(move |req: Request| {
            let seen = seen_clone.clone();
            let m = m.clone();
            async move {
                if m.slow_ms > 0 {
                    tokio::time::sleep(Duration::from_millis(m.slow_ms)).await;
                }
                let path = req.uri().path().to_string();
                let bytes = axum::body::to_bytes(req.into_body(), 1024 * 1024).await.unwrap();
                let body: Value = serde_json::from_slice(&bytes).unwrap();
                seen.lock().unwrap().push(body.clone());

                if path.ends_with("/input_tokens") {
                    return match m.count_mode {
                        "404" => StatusCode::NOT_FOUND.into_response(),
                        "timeout" => {
                            tokio::time::sleep(Duration::from_secs(25)).await;
                            StatusCode::OK.into_response()
                        }
                        _ => Json(json!({"object": "response.input_tokens", "input_tokens": 42})).into_response(),
                    };
                }

                let ret_model = m.model_override.unwrap_or("gpt-6.3-astra");
                let is_max = body.pointer("/reasoning/effort").and_then(Value::as_str) == Some("max")
                    || body.get("reasoning_effort").and_then(Value::as_str) == Some("xhigh");
                if m.reject_max_effort && is_max {
                    return (
                        StatusCode::BAD_REQUEST,
                        Json(json!({"error": {"message": "unsupported_value for reasoning effort"}})),
                    )
                        .into_response();
                }
                if m.exhaust_effort_budget && is_max {
                    return Json(json!({
                        "id": "resp_ex", "status": "incomplete", "model": ret_model,
                        "incomplete_details": {"reason": "max_output_tokens"},
                        "output": [{"type": "reasoning", "id": "rs_e", "summary": [], "encrypted_content": "enc_e"}],
                        "usage": {"input_tokens": 20, "output_tokens": 4096, "output_tokens_details": {"reasoning_tokens": 4096}}
                    }))
                    .into_response();
                }

                let challenge = super::phase3_tests::extract_challenge_token(&body);
                let is_chat = path.ends_with("/chat/completions");
                if body["stream"] == true {
                    let ok_reply = challenge.unwrap_or_else(|| "STREAM_OK".into());
                    let sse = match m.sse_mode {
                        "incomplete" => {
                            if is_chat {
                                format!(
                                    "data: {}\n\n",
                                    json!({"model": ret_model, "choices": [{"delta": {"content": ok_reply}}]})
                                )
                            } else {
                                format!(
                                    "data: {}\n\n",
                                    json!({"type": "response.output_text.delta", "output_index": 0, "content_index": 0, "delta": ok_reply})
                                )
                            }
                        }
                        "fake_string" => {
                            // Contains fake substrings inside text without real STREAM_OK!
                            if is_chat {
                                "data: {\"model\":\"gpt-6.3-astra\",\"choices\":[{\"delta\":{\"content\":\"event: message_start text_delta event: message_stop\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n".to_string()
                            } else {
                                format!(
                                    "data: {}\n\ndata: {}\n\n",
                                    json!({"type": "response.output_text.delta", "output_index": 0, "content_index": 0, "delta": "event: message_start text_delta event: message_stop"}),
                                    json!({"type": "response.completed", "response": {"status": "completed", "model": ret_model}})
                                )
                            }
                        }
                        _ => {
                            if is_chat {
                                format!(
                                    "data: {}\n\ndata: [DONE]\n\n",
                                    json!({"model": ret_model, "choices": [{"delta": {"content": ok_reply}, "finish_reason": "stop"}]})
                                )
                            } else {
                                format!(
                                    "data: {}\n\ndata: {}\n\n",
                                    json!({"type": "response.output_text.delta", "output_index": 0, "content_index": 0, "delta": ok_reply}),
                                    json!({"type": "response.completed", "response": {"status": "completed", "model": ret_model}})
                                )
                            }
                        }
                    };
                    return ([("content-type", "text/event-stream")], sse).into_response();
                }

                // Structured Outputs
                if body.pointer("/text/format/type") == Some(&json!("json_schema"))
                    || body.pointer("/response_format/type") == Some(&json!("json_schema"))
                {
                    let txt = if m.bad_structured_output { "not-json" } else { "{\"ok\":true}" };
                    return if is_chat {
                        Json(json!({"model": ret_model, "choices": [{"message": {"role": "assistant", "content": txt}, "finish_reason": "stop"}]}))
                            .into_response()
                    } else {
                        Json(json!({"status": "completed", "model": ret_model, "output": [{"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": txt}]}]}))
                            .into_response()
                    };
                }

                // Tool call / continuation
                if body.get("tools").is_some() {
                    let has_tool_out = if is_chat {
                        body["messages"].as_array().unwrap().iter().any(|x| x["role"] == "tool")
                    } else {
                        body["input"].as_array().unwrap().iter().any(|x| x["type"] == "function_call_output")
                    };
                    if !has_tool_out {
                        let arg_val = challenge.unwrap_or_else(|| "ping".into());
                        let args = json!({"value": arg_val}).to_string();
                        if is_chat {
                            return Json(json!({
                                "model": ret_model,
                                "choices": [{"message": {"role": "assistant", "tool_calls": [{"id": "tc1", "type": "function", "function": {"name": "echo_probe", "arguments": args}}]}, "finish_reason": "tool_calls"}]
                            })).into_response();
                        }
                        let mut output = Vec::new();
                        if m.include_reasoning {
                            output.push(json!({"type": "reasoning", "id": "rs1", "summary": [], "encrypted_content": "enc_p"}));
                        }
                        output.push(json!({"type": "function_call", "id": "fc1", "call_id": "tc1", "name": "echo_probe", "status": "completed", "arguments": args}));
                        return Json(json!({"status": "completed", "model": ret_model, "output": output})).into_response();
                    }
                    let reply = challenge.unwrap_or_else(|| "pong".into());
                    return if is_chat {
                        Json(json!({"model": ret_model, "choices": [{"message": {"role": "assistant", "content": reply}, "finish_reason": "stop"}]})).into_response()
                    } else {
                        Json(json!({"status": "completed", "model": ret_model, "output": [{"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": reply}]}]})).into_response()
                    };
                }

                // Generic JSON / effort check
                let reply = challenge.unwrap_or_else(|| "READY".into());
                if is_chat {
                    Json(json!({"model": ret_model, "choices": [{"message": {"role": "assistant", "content": reply}, "finish_reason": "stop"}]})).into_response()
                } else {
                    Json(json!({"status": "completed", "model": ret_model, "output": [{"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": reply}]}]})).into_response()
                }
            }
        });
        let (addr, task) = start_router(upstream).await;
        let mut p = make_profile(
            "probe.json",
            json!({
                "protocol": protocol,
                "model": "gpt-6.3-astra",
                "reasoning_effort": effort,
                "expand_reasoning_budget": true,
                "base_url": format!("http://{addr}/v1"),
                "api_key": "k"
            }),
        );
        p.client = Client::builder().no_proxy().build().unwrap();
        let state = build_state(
            vec![p.clone()],
            "probe.json",
            "tok-12345678901234567890123456789012",
            PathBuf::new(),
            PathBuf::new(),
            PathBuf::new(),
        );
        let report = run_deep_compatibility_probe(&p, &state).await;
        assert!(
            state
                .openai_continuations
                .read()
                .unwrap()
                .entries
                .is_empty(),
            "must not pollute cache"
        );
        assert_eq!(
            state.openai_diagnostics.read().unwrap().recent.len(),
            0,
            "must not pollute diagnostics"
        );
        task.abort();
        let wires = seen_wires.lock().unwrap().clone();
        (report, wires)
    };

    let find_check = |report: &Value, name: &str| -> Value {
        report["checks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["check"] == name)
            .cloned()
            .unwrap()
    };

    // 1. Native count 404 => token_count is `degraded` (NEVER `passed`!), overall `degraded`!
    let (r_404, wires_404) = run_probe(
        "openai-responses",
        "max",
        MockMode {
            count_mode: "404",
            sse_mode: "ok",
            include_reasoning: true,
            ..Default::default()
        },
    )
    .await;
    assert_eq!(r_404["status"], "degraded");
    assert_eq!(find_check(&r_404, "token_count")["status"], "degraded");
    assert_eq!(
        find_check(&r_404, "token_count")["detail"]["fallback_reason"],
        "upstream_http_404"
    );
    assert_eq!(
        find_check(&r_404, "encrypted_reasoning_replay")["status"],
        "passed"
    );
    assert_eq!(
        find_check(&r_404, "encrypted_reasoning_replay")["detail"]["replayed_reasoning_items"],
        1
    );
    // Verify base checks ran with `low` effort and NOT inflated by global expand_reasoning_budget!
    assert_eq!(wires_404[0]["reasoning"]["effort"], "low");
    assert_eq!(wires_404[0]["max_output_tokens"], 256);
    // Final check ran with user's `max` effort and effort-scaled budget (4096, not 64 and not 53248)!
    let last_wire = wires_404.last().unwrap();
    assert_eq!(last_wire["reasoning"]["effort"], "max");
    assert_eq!(last_wire["max_output_tokens"], 4096);

    // 2. Chat Completions => token_count & encrypted_reasoning_replay are `skipped`, overall `ok`!
    let (r_chat, _) = run_probe(
        "openai-chat",
        "xhigh",
        MockMode {
            count_mode: "ok",
            sse_mode: "ok",
            ..Default::default()
        },
    )
    .await;
    assert_eq!(
        r_chat["status"], "ok",
        "Chat probe should succeed cleanly: {r_chat}"
    );
    assert_eq!(find_check(&r_chat, "token_count")["status"], "skipped");
    assert_eq!(
        find_check(&r_chat, "encrypted_reasoning_replay")["status"],
        "skipped"
    );

    // 3. Responses continuation succeeds WITHOUT reasoning items => encrypted_reasoning_replay is `unverified`!
    let (r_unver, _) = run_probe(
        "openai-responses",
        "low",
        MockMode {
            count_mode: "ok",
            sse_mode: "ok",
            include_reasoning: false,
            ..Default::default()
        },
    )
    .await;
    assert_eq!(r_unver["status"], "unverified");
    assert_eq!(
        find_check(&r_unver, "tool_continuation")["status"],
        "passed"
    );
    assert_eq!(
        find_check(&r_unver, "encrypted_reasoning_replay")["status"],
        "unverified"
    );
    assert_eq!(
        find_check(&r_unver, "encrypted_reasoning_replay")["detail"]["replayed_reasoning_items"],
        0
    );

    // 4. Incomplete SSE & fake SSE string bypass BOTH fail!
    let (r_sse_inc, _) = run_probe(
        "openai-responses",
        "low",
        MockMode {
            count_mode: "ok",
            sse_mode: "incomplete",
            include_reasoning: true,
            ..Default::default()
        },
    )
    .await;
    assert_eq!(find_check(&r_sse_inc, "messages_sse")["status"], "failed");
    let (r_sse_fake, _) = run_probe(
        "openai-responses",
        "low",
        MockMode {
            count_mode: "ok",
            sse_mode: "fake_string",
            include_reasoning: true,
            ..Default::default()
        },
    )
    .await;
    assert_eq!(find_check(&r_sse_fake, "messages_sse")["status"], "failed");

    // 5. Returned model mismatch fails!
    let (r_mismatch, _) = run_probe(
        "openai-responses",
        "low",
        MockMode {
            count_mode: "ok",
            sse_mode: "ok",
            model_override: Some("gpt-4o-mini"),
            include_reasoning: true,
            ..Default::default()
        },
    )
    .await;
    assert_eq!(r_mismatch["status"], "error");
    assert_eq!(find_check(&r_mismatch, "messages_json")["status"], "failed");
    assert_eq!(
        find_check(&r_mismatch, "messages_json")["detail"]["failure_reason"],
        "model_mismatch"
    );

    // 6. Selected effort unsupported vs budget exhausted + bad Structured Outputs!
    let (r_unsup, _) = run_probe(
        "openai-responses",
        "max",
        MockMode {
            count_mode: "ok",
            sse_mode: "ok",
            include_reasoning: true,
            reject_max_effort: true,
            bad_structured_output: true,
            ..Default::default()
        },
    )
    .await;
    assert_eq!(find_check(&r_unsup, "messages_json")["status"], "passed");
    assert_eq!(
        find_check(&r_unsup, "structured_outputs")["status"],
        "failed"
    );
    assert_eq!(
        find_check(&r_unsup, "selected_reasoning_effort")["status"],
        "failed"
    );
    assert_eq!(
        find_check(&r_unsup, "selected_reasoning_effort")["detail"]["failure_reason"],
        "effort_unsupported"
    );

    let (r_exh, _) = run_probe(
        "openai-responses",
        "max",
        MockMode {
            count_mode: "ok",
            sse_mode: "ok",
            include_reasoning: true,
            exhaust_effort_budget: true,
            ..Default::default()
        },
    )
    .await;
    assert_eq!(
        find_check(&r_exh, "selected_reasoning_effort")["status"],
        "failed"
    );
    assert_eq!(
        find_check(&r_exh, "selected_reasoning_effort")["detail"]["failure_reason"],
        "reasoning_exhausted_budget"
    );

    // 7. Concurrent deep-test guard returns 409 Conflict!
    let slow_up = Router::new().fallback(|_req: Request| async {
        tokio::time::sleep(Duration::from_millis(200)).await;
        Json(json!({"status": "completed", "model": "gpt-6.3-astra", "output": [{"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "READY"}]}]}))
    });
    let (slow_addr, slow_task) = start_router(slow_up).await;
    let mut sp = make_profile(
        "slow.json",
        json!({"protocol": "openai-responses", "model": "gpt-6.3-astra", "base_url": format!("http://{slow_addr}/v1"), "api_key": "k"}),
    );
    sp.client = Client::builder().no_proxy().build().unwrap();
    let tok = "concurrent-probe-token-123456789012345678";
    let state = build_state(
        vec![sp],
        "slow.json",
        tok,
        PathBuf::new(),
        PathBuf::new(),
        PathBuf::new(),
    );
    let (b_addr, b_task) = start_router(native_router(state)).await;
    let client = Client::builder().no_proxy().build().unwrap();
    let url = format!("http://{b_addr}/admin/profiles/deep-test");
    let req_body = json!({"file": "slow.json", "confirm_billable": true});
    let c1 = client.clone();
    let u1 = url.clone();
    let b1 = req_body.clone();
    let f1 = tokio::spawn(async move {
        c1.post(&u1)
            .bearer_auth(tok)
            .json(&b1)
            .send()
            .await
            .unwrap()
    });
    tokio::time::sleep(Duration::from_millis(60)).await;
    let r_dup = client
        .post(&url)
        .bearer_auth(tok)
        .json(&req_body)
        .send()
        .await
        .unwrap();
    assert_eq!(r_dup.status(), StatusCode::CONFLICT);
    let _ = f1.await.unwrap();
    b_task.abort();
    slow_task.abort();

    // 8. Native token_count timeout cleanly degrades with fallback_reason="timeout"!
    let slow_ct = Router::new().fallback(|_req: Request| async {
        tokio::time::sleep(Duration::from_millis(250)).await;
        Json(json!({"input_tokens": 99}))
    });
    let (ct_addr, ct_task) = start_router(slow_ct).await;
    let mut ct_p = make_profile(
        "ct.json",
        json!({"protocol": "openai-responses", "model": "gpt-6.3-astra", "base_url": format!("http://{ct_addr}/v1"), "api_key": "k"}),
    );
    ct_p.client = Client::builder().no_proxy().build().unwrap();
    let (ct_res, ct_reason) = handle_count_tokens_detailed(
        &ct_p,
        "k",
        &json!({"model": "claude", "max_tokens": 64, "messages": [{"role": "user", "content": "hi"}]}),
        None,
        None,
        Default::default(),
        Default::default(),
        Duration::from_millis(50),
    )
    .await;
    assert_eq!(ct_res.status(), StatusCode::OK);
    assert_eq!(
        ct_res.headers()["x-claude-bridge-token-count"],
        "estimated-fallback"
    );
    assert_eq!(ct_reason.as_deref(), Some("timeout"));
    ct_task.abort();
}

// ============================================================================
// E. Dynamic System Protection, Strict Schema Audit, Windows Config & Identity
// ============================================================================

#[test]
fn phase2_e_dynamic_system_monitoring_bloat_protection_and_segment_rebuild() {
    let p = make_profile(
        "bloat.json",
        json!({
            "protocol": "openai-responses",
            "model": "gpt-6.3-astra",
            "system_update_max_bytes": 2048,
            "system_update_max_count": 3,
            "base_url": "https://example.test/v1",
            "api_key": "k"
        }),
    );
    let cache: Arc<RwLock<ResponsesContinuationCache>> = Default::default();
    let make_resp = |id: &str, text: &str| {
        json!({
            "id": id,
            "status": "completed",
            "output": [
                {"type": "reasoning", "id": format!("rs_{id}"), "summary": [], "encrypted_content": format!("enc_{id}")},
                {"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": text}]}
            ]
        })
    };

    // Turn 1
    let mut msgs = vec![json!({"role": "user", "content": "turn 1"})];
    let req1 = json!({"model": "claude", "max_tokens": 256, "system": "SYS_V1", "messages": msgs});
    let r1 = ResponsesReplay::prepare(&p, "k", &req1, Some("s-dyn"), cache.clone(), false).unwrap();
    assert_eq!(r1.status, "fresh");
    assert_eq!(r1.system_update_count, 0);
    let out1 = make_resp("1", "a1");
    assert_eq!(
        r1.remember(
            &out1,
            &translate_responses_response(&p.model, &out1).unwrap()
        ),
        "stored"
    );

    // Turn 2: identical system repeated -> NO system update increment!
    msgs.extend([
        json!({"role": "assistant", "content": "a1"}),
        json!({"role": "user", "content": "turn 2"}),
    ]);
    let req2 = json!({"model": "claude", "max_tokens": 256, "system": "SYS_V1", "messages": msgs});
    let r2 = ResponsesReplay::prepare(&p, "k", &req2, Some("s-dyn"), cache.clone(), false).unwrap();
    assert_eq!(r2.status, "replayed");
    assert_eq!(r2.system_update_count, 0);
    assert_eq!(r2.system_update_bytes, 0);
    let out2 = make_resp("2", "a2");
    assert_eq!(
        r2.remember(
            &out2,
            &translate_responses_response(&p.model, &out2).unwrap()
        ),
        "stored"
    );

    // Turn 3: small change (1st update) -> replayed, count=1
    msgs.extend([
        json!({"role": "assistant", "content": "a2"}),
        json!({"role": "user", "content": "turn 3"}),
    ]);
    let req3 = json!({"model": "claude", "max_tokens": 256, "system": "SYS_V2", "messages": msgs});
    let r3 = ResponsesReplay::prepare(&p, "k", &req3, Some("s-dyn"), cache.clone(), false).unwrap();
    assert_eq!(r3.status, "replayed");
    assert_eq!(r3.system_update_count, 1);
    assert!(r3.system_update_bytes > 0);
    let out3 = make_resp("3", "a3");
    assert_eq!(
        r3.remember(
            &out3,
            &translate_responses_response(&p.model, &out3).unwrap()
        ),
        "stored"
    );

    // Turn 4: large system change exceeding 2048 bytes -> clean reset-system-bloat!
    msgs.extend([
        json!({"role": "assistant", "content": "a3"}),
        json!({"role": "user", "content": "turn 4"}),
    ]);
    let big_sys = format!("LATEST_SYS_{}", "S".repeat(2200));
    let req4 = json!({"model": "claude", "max_tokens": 256, "system": &big_sys, "messages": msgs});
    let r4 = ResponsesReplay::prepare(&p, "k", &req4, Some("s-dyn"), cache.clone(), false).unwrap();
    assert_eq!(r4.status, "reset-system-bloat");
    assert_eq!(r4.replay_reset_reason, Some("reset-system-bloat"));
    assert_eq!(
        r4.replayed_reasoning_items(),
        0,
        "must not fabricate or reuse old encrypted reasoning"
    );
    assert_eq!(r4.system_update_count, 0);
    let wire4_str = r4.wire.to_string();
    assert!(wire4_str.contains(&big_sys), "latest system preserved");
    assert!(
        wire4_str.contains("turn 1") && wire4_str.contains("turn 4"),
        "all visible client history preserved"
    );
    assert!(!wire4_str.contains("enc_3"));
    let out4 = make_resp("4", "a4");
    assert_eq!(
        r4.remember(
            &out4,
            &translate_responses_response(&p.model, &out4).unwrap()
        ),
        "stored"
    );

    // Turn 5: keeps same big_sys -> replays cleanly from new segment without reset loop!
    msgs.extend([
        json!({"role": "assistant", "content": "a4"}),
        json!({"role": "user", "content": "turn 5"}),
    ]);
    let req5 = json!({"model": "claude", "max_tokens": 256, "system": &big_sys, "messages": msgs});
    let r5 = ResponsesReplay::prepare(&p, "k", &req5, Some("s-dyn"), cache.clone(), false).unwrap();
    assert_eq!(r5.status, "replayed");
    assert_eq!(r5.replayed_reasoning_items(), 1);
    assert!(r5.wire.to_string().contains("enc_4"));
}

#[test]
fn phase2_e_strict_schema_audit_valid_and_invalid_cases() {
    let astra = astra_profile("openai-responses");
    let wrap = |schema: Value| {
        json!({
            "model": "claude",
            "max_tokens": 256,
            "output_config": {"format": {"type": "json_schema", "name": "audit", "strict": true, "schema": schema}},
            "messages": [{"role": "user", "content": "hi"}]
        })
    };

    // Valid schemas per official OpenAI Structured Outputs specification:
    let valid_schemas = vec![
        // Nested object + nullable object + array + string/number constraints
        json!({
            "type": "object",
            "properties": {
                "email": {"type": "string", "format": "email", "minLength": 3},
                "score": {"type": "number", "minimum": 0, "maximum": 100},
                "tags": {"type": "array", "items": {"type": "string"}, "minItems": 1, "maxItems": 5},
                "meta": {
                    "type": ["object", "null"],
                    "properties": {"k": {"type": "string"}},
                    "required": ["k"],
                    "additionalProperties": false
                }
            },
            "required": ["email", "score", "tags", "meta"],
            "additionalProperties": false
        }),
        // $defs + $ref + recursive linked list + nested anyOf
        json!({
            "type": "object",
            "properties": {"head": {"$ref": "#/$defs/node"}},
            "$defs": {
                "node": {
                    "type": "object",
                    "properties": {
                        "val": {"type": "integer"},
                        "next": {"anyOf": [{"$ref": "#/$defs/node"}, {"type": "null"}]}
                    },
                    "required": ["val", "next"],
                    "additionalProperties": false
                }
            },
            "required": ["head"],
            "additionalProperties": false
        }),
        // Root self-recursion `#`
        json!({
            "type": "object",
            "properties": {
                "label": {"type": "string"},
                "children": {"type": "array", "items": {"$ref": "#"}}
            },
            "required": ["label", "children"],
            "additionalProperties": false
        }),
    ];
    for (idx, s) in valid_schemas.into_iter().enumerate() {
        assert!(
            build_responses_request(&astra, &wrap(s), false, false).is_ok(),
            "Valid strict schema #{idx} was falsely rejected"
        );
    }

    // Invalid schemas that MUST be rejected with path diagnostics (never mutated!):
    let invalid_schemas = vec![
        (
            "allOf_unsupported",
            json!({"type": "object", "properties": {"x": {"allOf": [{"type": "string"}]}}, "required": ["x"], "additionalProperties": false}),
        ),
        (
            "oneOf_unsupported",
            json!({"type": "object", "properties": {"x": {"oneOf": [{"type": "string"}]}}, "required": ["x"], "additionalProperties": false}),
        ),
        (
            "root_anyOf",
            json!({"anyOf": [{"type": "object", "properties": {"a": {"type": "string"}}, "required": ["a"], "additionalProperties": false}]}),
        ),
        (
            "root_ref",
            json!({"$ref": "#/$defs/a", "$defs": {"a": {"type": "object", "properties": {}, "required": [], "additionalProperties": false}}}),
        ),
        (
            "nullable_obj_missing_addl",
            json!({"type": "object", "properties": {"m": {"type": ["object", "null"], "properties": {"a": {"type": "string"}}, "required": ["a"]}}, "required": ["m"], "additionalProperties": false}),
        ),
        (
            "array_missing_items",
            json!({"type": "object", "properties": {"xs": {"type": "array"}}, "required": ["xs"], "additionalProperties": false}),
        ),
        (
            "duplicate_required",
            json!({"type": "object", "properties": {"a": {"type": "string"}}, "required": ["a", "a"], "additionalProperties": false}),
        ),
        (
            "undeclared_required",
            json!({"type": "object", "properties": {"a": {"type": "string"}}, "required": ["a", "ghost"], "additionalProperties": false}),
        ),
        (
            "missing_ref_target",
            json!({"type": "object", "properties": {"a": {"$ref": "#/$defs/missing"}}, "required": ["a"], "additionalProperties": false}),
        ),
        (
            "ref_with_siblings",
            json!({"type": "object", "properties": {"a": {"$ref": "#/$defs/x", "description": "bad"}}, "$defs": {"x": {"type": "string"}}, "required": ["a"], "additionalProperties": false}),
        ),
        (
            "external_ref",
            json!({"type": "object", "properties": {"a": {"$ref": "https://example.com/s.json"}}, "required": ["a"], "additionalProperties": false}),
        ),
        (
            "empty_untyped_prop",
            json!({"type": "object", "properties": {"a": {}}, "required": ["a"], "additionalProperties": false}),
        ),
        (
            "prefixItems",
            json!({"type": "object", "properties": {"a": {"type": "array", "prefixItems": [{"type": "string"}]}}, "required": ["a"], "additionalProperties": false}),
        ),
    ];
    for (label, s) in invalid_schemas {
        let err = build_responses_request(&astra, &wrap(s), false, false).unwrap_err();
        assert!(
            !err.is_empty(),
            "{label} should fail with descriptive message"
        );
    }

    // Ordinary non-strict function tool schemas MUST NOT be rejected by Structured Outputs strict rules!
    let non_strict_tool_req = json!({
        "model": "claude",
        "max_tokens": 256,
        "tools": [{
            "name": "flexible_search",
            "input_schema": {
                "type": "object",
                "properties": {"query": {"type": "string"}, "limit": {"type": "integer"}},
                "required": ["query"]
            }
        }],
        "messages": [{"role": "user", "content": "search"}]
    });
    assert!(build_responses_request(&astra, &non_strict_tool_req, false, false).is_ok());
}

#[tokio::test]
async fn phase2_e_windows_case_matching_strict_reload_three_state_identity_and_conservative_matching(
) {
    let temp = env::temp_dir().join(format!("phase2-cfg-{}", Uuid::new_v4()));
    let providers = temp.join("providers");
    let settings = temp.join("settings");
    fs::create_dir_all(&providers).unwrap();
    fs::create_dir_all(&settings).unwrap();
    let state_path = temp.join("bridge-state.json");
    let listen: SocketAddr = "127.0.0.1:18787".parse().unwrap();

    // 1. Windows case-insensitive unique match restores canonical filename, effort, and identity override!
    fs::write(
        &state_path,
        json!({
            "active_profile": "openai-responses.json",
            "openai_reasoning_efforts": {"openai-responses.json": "high"},
            "identity_overrides": {"openai-responses.json": true}
        })
        .to_string(),
    )
    .unwrap();
    let mut renamed = make_profile(
        "OpenAI-Responses.json",
        json!({"protocol": "openai-responses", "model": "gpt-6.3-astra", "base_url": "https://example.test/v1", "api_key": "k"}),
    );
    let mut profiles_win = vec![renamed.clone()];
    let win_res = restore_profile_settings_with_policy(&mut profiles_win, &[], &state_path, true);
    assert_eq!(win_res.active_file, "OpenAI-Responses.json");
    assert!(win_res.active_issue.is_none());
    assert_eq!(profiles_win[0].effective_openai_effort(), Some("high"));
    assert_eq!(profiles_win[0].runtime_identity_override, Some(true));

    // Non-Windows policy stays case-sensitive and refuses auto-switch!
    let mut profiles_posix = vec![renamed.clone()];
    let posix_res =
        restore_profile_settings_with_policy(&mut profiles_posix, &[], &state_path, false);
    assert!(posix_res.active_file.is_empty());
    assert_eq!(
        posix_res.active_issue.unwrap().code,
        "active_profile_missing"
    );

    // Ambiguous case-insensitive candidates MUST refuse auto-switch!
    let mut dup = renamed.clone();
    dup.file_name = "OPENAI-RESPONSES.json".into();
    let mut ambig = vec![renamed.clone(), dup];
    let ambig_res = restore_profile_settings_with_policy(&mut ambig, &[], &state_path, true);
    assert!(ambig_res.active_file.is_empty());
    assert_eq!(
        ambig_res.active_issue.unwrap().code,
        "active_profile_ambiguous"
    );

    // Corrupted matching profile under different casing MUST refuse auto-switch!
    let failed = vec![ProfileLoadFailure {
        file_name: "OpenAI-Responses.json".into(),
        source: ProfileSource::Native,
        error: "Invalid JSON".into(),
    }];
    let fail_res = restore_profile_settings_with_policy(&mut [], &failed, &state_path, true);
    assert!(fail_res.active_file.is_empty());
    assert_eq!(
        fail_res.active_issue.unwrap().code,
        "active_profile_load_failed"
    );

    // 2. Three-state identity override (inherit / force_on / force_off) + strict reload structured error without key leak!
    fs::write(
        providers.join("OpenAI-Responses.json"),
        json!({
            "protocol": "openai-responses",
            "model": "gpt-6.3-astra",
            "identity_override": false,
            "base_url": "https://example.test/v1",
            "api_key": "sk-topsecret-never-leak-this-key"
        })
        .to_string(),
    )
    .unwrap();
    let _ = fs::remove_file(&state_path);
    renamed.default_identity = None;
    renamed.identity = None;
    let tok = "phase2-admin-token-1234567890123456789012";
    let state = build_state(
        load_profiles(&providers, &settings, listen, None).unwrap(),
        "OpenAI-Responses.json",
        tok,
        providers.clone(),
        settings.clone(),
        state_path.clone(),
    );
    let (addr, task) = start_router(native_router(state)).await;
    let base = format!("http://{addr}");
    let client = Client::builder().no_proxy().build().unwrap();

    // Force ON -> Force OFF -> Inherit (restores JSON file's identity_override: false and clears bridge-state.json key!)
    let on_res: Value = client
        .post(format!("{base}/admin/profiles/identity-override"))
        .bearer_auth(tok)
        .json(&json!({"file": "openai-responses.json", "mode": "force_on"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(on_res["file"], "OpenAI-Responses.json");
    assert_eq!(on_res["identity_override"], true);
    assert_eq!(on_res["identity_override_mode"], "force_on");
    assert_eq!(on_res["identity_override_source"], "runtime_override");

    let off_res: Value = client
        .post(format!("{base}/admin/profiles/identity-override"))
        .bearer_auth(tok)
        .json(&json!({"file": "OpenAI-Responses.json", "mode": "force_off"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(off_res["identity_override"], false);
    assert_eq!(off_res["identity_override_mode"], "force_off");
    assert_eq!(off_res["identity_override_source"], "runtime_override");

    let inherit_res: Value = client
        .post(format!("{base}/admin/profiles/identity-override"))
        .bearer_auth(tok)
        .json(&json!({"file": "OpenAI-Responses.json", "mode": "inherit"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(inherit_res["identity_override"], false);
    assert_eq!(inherit_res["identity_override_default"], false);
    assert_eq!(inherit_res["identity_override_mode"], "inherit");
    assert_eq!(inherit_res["identity_override_source"], "profile");
    let saved_state: Value =
        serde_json::from_str(&fs::read_to_string(&state_path).unwrap()).unwrap();
    assert!(saved_state["identity_overrides"]
        .as_object()
        .unwrap()
        .is_empty());

    // Strict reload failure on broken profile with API key text -> returns structured 400, keeps active routing, redacts secret!
    fs::write(
        providers.join("broken.json"),
        "{\"protocol\": \"openai-responses\", \"model\": \"x\", \"base_url\": \"https://user:pass@bad.test\", \"api_key\": \"sk-secret-key-leak-test-99999\", BROKEN}",
    )
    .unwrap();
    let bad_reload = client
        .post(format!("{base}/admin/reload-profiles"))
        .bearer_auth(tok)
        .send()
        .await
        .unwrap();
    assert_eq!(bad_reload.status(), StatusCode::BAD_REQUEST);
    let reload_body: Value = bad_reload.json().await.unwrap();
    assert_eq!(reload_body["failed_file"], "broken.json");
    assert_eq!(
        reload_body["current_active_profile"],
        "OpenAI-Responses.json"
    );
    assert_eq!(reload_body["current_active_model"], "gpt-6.3-astra");
    assert!(reload_body["remediation"]
        .as_str()
        .is_some_and(|s| !s.is_empty()));
    assert!(!reload_body
        .to_string()
        .contains("sk-secret-key-leak-test-99999"));

    // Verify sanitize_profile_error_message redacts Bearer and sk- keys directly.
    let redacted =
        sanitize_profile_error_message("Failed auth Bearer mysecret123 and sk-abcdefghijklm");
    assert!(!redacted.contains("mysecret123"));
    assert!(!redacted.contains("sk-abcdefghijklm"));

    // 3. Conservative identity matching boundary checks (unknown template, bullet, code block, CRLF untouched!)
    let mut id_profile = astra_profile("openai-responses");
    id_profile.apply_runtime_identity_override(Some(true));
    let mut id_req = json!({
        "model": "claude-opus-5-5",
        "system": "You are powered by the model named Opus 5.5.\r\n\
                   - You are powered by the model named Opus 5.5.\r\n\
                   ```\r\n\
                   You are powered by the model named Claude Sonnet 4.5.\r\n\
                   ```\r\n\
                   You are a senior Rust security auditor.\r\n\
                   You are powered by the model named CustomEngine 9.0.\r\n",
        "messages": [{"role": "user", "content": "hi"}]
    });
    messages_route::apply_identity(&id_profile, &mut id_req);
    let sys = id_req["system"].as_str().unwrap();
    assert!(sys.starts_with("Your upstream model is gpt-6.3-astra.\r\n"));
    assert!(sys.contains("- You are powered by the model named Opus 5.5.\r\n"));
    assert!(
        sys.contains("```\r\nYou are powered by the model named Claude Sonnet 4.5.\r\n```"),
        "Fenced code block must not be modified: {sys}"
    );
    assert!(sys.contains("You are a senior Rust security auditor."));
    assert!(sys.contains("You are powered by the model named CustomEngine 9.0."));
    assert!(sys.contains("<bridge_runtime_identity>"));

    task.abort();
    let _ = fs::remove_dir_all(&temp);
}

// ============================================================================
// F. P2 Native Persistent Reasoning Passthrough Route Verification
// ============================================================================

#[tokio::test]
async fn phase2_f_native_responses_passthrough_supports_persistent_reasoning_lifecycle() {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<(String, String, Option<Value>)>();
    let upstream = Router::new().fallback(move |req: Request| {
        let tx = tx.clone();
        async move {
            let method = req.method().as_str().to_owned();
            let path_and_query = req
                .uri()
                .path_and_query()
                .map(|pq| pq.as_str().to_owned())
                .unwrap_or_else(|| req.uri().path().to_owned());
            let bytes = axum::body::to_bytes(req.into_body(), 1024 * 1024)
                .await
                .unwrap();
            let body = (!bytes.is_empty()).then(|| serde_json::from_slice(&bytes).unwrap());
            tx.send((method, path_and_query, body)).unwrap();
            Json(json!({"id": "resp_pr_1", "object": "response", "status": "queued"}))
                .into_response()
        }
    });
    let (up_addr, up_task) = start_router(upstream).await;

    let mut p = make_profile(
        "astra.json",
        json!({
            "protocol": "openai-responses",
            "model": "gpt-6.3-astra",
            "reasoning_effort": "max",
            "base_url": format!("http://{up_addr}/v1"),
            "endpoint": format!("http://{up_addr}/v1/responses"),
            "api_key": "k"
        }),
    );
    p.client = Client::builder().no_proxy().build().unwrap();
    let tok = "phase2-pr-passthrough-token-123456789012345";
    let state = build_state(
        vec![p],
        "astra.json",
        tok,
        PathBuf::new(),
        PathBuf::new(),
        PathBuf::new(),
    );
    let (b_addr, b_task) = start_router(native_router(state)).await;
    let base = format!("http://{b_addr}");
    let client = Client::builder().no_proxy().build().unwrap();

    // 1. Create Persistent Reasoning stateless HTTP (store: false, clock tool, deadline: 24h, NO reasoning.effort!)
    let pr_body = json!({
        "model": "gpt-6.3-astra",
        "store": false,
        "background": true,
        "include": ["reasoning.encrypted_content"],
        "tools": [{"type": "clock"}],
        "reasoning": {"experimental": {"persistent": {"deadline": "24h"}}},
        "input": "Solve long task"
    });
    client
        .post(format!("{base}/v1/responses"))
        .bearer_auth(tok)
        .json(&pr_body)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let (m1, pq1, b1) = rx.recv().await.unwrap();
    assert_eq!(m1, "POST");
    assert_eq!(pq1, "/v1/responses");
    let b1 = b1.unwrap();
    assert_eq!(
        b1["reasoning"]["experimental"]["persistent"]["deadline"],
        "24h"
    );
    assert!(
        b1["reasoning"].get("effort").is_none(),
        "passthrough MUST NOT inject effort into persistent reasoning"
    );
    assert_eq!(b1["tools"][0]["type"], "clock");
    assert_eq!(b1["store"], false);

    // 2. Retrieve / poll + resume stream query parameters
    client
        .get(format!(
            "{base}/v1/responses/resp_pr_1?stream=true&starting_after=12"
        ))
        .bearer_auth(tok)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let (m2, pq2, _) = rx.recv().await.unwrap();
    assert_eq!(m2, "GET");
    assert_eq!(pq2, "/v1/responses/resp_pr_1?stream=true&starting_after=12");

    // 3. Cancel background response
    client
        .post(format!("{base}/v1/responses/resp_pr_1/cancel"))
        .bearer_auth(tok)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let (m3, pq3, _) = rx.recv().await.unwrap();
    assert_eq!(m3, "POST");
    assert_eq!(pq3, "/v1/responses/resp_pr_1/cancel");

    // 4. Delete response
    client
        .delete(format!("{base}/v1/responses/resp_pr_1"))
        .bearer_auth(tok)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let (m4, pq4, _) = rx.recv().await.unwrap();
    assert_eq!(m4, "DELETE");
    assert_eq!(pq4, "/v1/responses/resp_pr_1");

    b_task.abort();
    up_task.abort();
}
