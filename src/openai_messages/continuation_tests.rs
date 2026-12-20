use super::*;

fn profile() -> ProviderProfile {
    let config = json!({"protocol":"openai-responses", "model":"gpt-6.2-sol",
        "base_url":"https://example.test/v1", "api_key":"fixture-key"});
    let mut p = parse_profile(
        "replay.json".into(),
        config.as_object().unwrap(),
        "127.0.0.1:18787".parse().unwrap(),
        None,
    )
    .unwrap()
    .unwrap();
    p.reasoning_effort = Some("low".into());
    p
}

fn tool(name: &str) -> Value {
    json!({"name":name,"input_schema":{"type":"object","properties":{}}})
}

fn request() -> Value {
    json!({"model":"claude", "max_tokens":2048, "system":"Original developer instructions",
        "thinking":{"type":"adaptive"},
        "metadata":{"user_id":"user_fixture_account_a_session_fixture-session"}, "tools":[tool("read"),tool("search")],
        "messages":[{"role":"user", "content":"Inspect the code"}]})
}

#[test]
fn adaptive_thinking_uses_native_effort_for_both_openai_transports() {
    let mut p = profile();
    let request = request();
    let responses = build_responses_request(&p, &request, true, false).unwrap();
    assert_eq!(responses["reasoning"]["effort"], "low");
    assert!(responses.get("thinking").is_none());
    p.creation_path = "chat/completions";
    let chat = build_chat_request(&p, &request, true).unwrap();
    assert_eq!(chat["reasoning_effort"], "low");
    assert!(chat.get("thinking").is_none());
    p.reasoning_effort = None;
    assert!(build_chat_request(&p, &request, false).unwrap().get("reasoning_effort").is_none());
    let mut invalid = request.clone();
    invalid["thinking"] = json!({"type":"enabled", "budget_tokens":1024});
    assert!(build_chat_request(&p, &invalid, false).is_err());
    invalid["thinking"] = json!({"type":"adaptive", "budget_tokens":1024});
    assert!(build_chat_request(&p, &invalid, false).is_err());
}

#[test]
fn claude_in_history_system_messages_keep_their_position() {
    let mut p = profile();
    let mut first = request();
    first["messages"].as_array_mut().unwrap().push(json!({"role":"system","content":[
        {"type":"text","text":"Turn-scoped application guidance","cache_control":{"type":"ephemeral"}}
    ]}));
    let cache = Default::default();
    let replay = prepare(&p, &first, &cache);
    assert_eq!(replay.wire["input"][1]["role"], "user");
    assert_eq!(replay.wire["input"][2], developer_item("Turn-scoped application guidance"));
    remember(&replay, &output());
    let next = next_request(&first, &output());
    assert_eq!(prepare(&p, &next, &cache).status, "replayed");
    p.creation_path = "chat/completions";
    let chat = build_chat_request(&p, &first, false).unwrap();
    assert_eq!(chat["messages"][1]["role"], "user");
    assert_eq!(chat["messages"][2], json!({"role":"system","content":"Turn-scoped application guidance"}));
}

fn output() -> Value {
    json!({"id":"resp_fixture", "status":"completed", "output":[
        {"type":"reasoning", "id":"rs_fixture", "summary":[], "encrypted_content":"opaque-fixture"},
        {"type":"function_call", "id":"fc_fixture", "call_id":"call_fixture", "name":"read",
         "arguments":"{ \"z\": 2, \"a\": 1 }", "status":"completed"},
        {"type":"message", "id":"msg_fixture", "role":"assistant", "phase":"commentary", "status":"completed",
         "content":[{"type":"output_text","text":"Reading now","annotations":[]}]}
    ]})
}

fn next_request(first: &Value, response: &Value) -> Value {
    let message = translate_responses_response("gpt-6.2-sol", response).unwrap();
    let mut next = first.clone();
    let messages = next["messages"].as_array_mut().unwrap();
    messages.push(json!({"role":"assistant", "content":message["content"]}));
    messages.push(json!({"role":"user", "content":[
        {"type":"tool_result", "tool_use_id":"call_fixture", "content":"file contents"}]}));
    next
}

fn prepare(
    p: &ProviderProfile,
    request: &Value,
    cache: &Arc<RwLock<ResponsesContinuationCache>>,
) -> ResponsesReplay {
    ResponsesReplay::prepare(p, "fixture-key", request, None, cache.clone(), false).unwrap()
}

fn remember(replay: &ResponsesReplay, response: &Value) {
    replay.remember(
        response,
        &translate_responses_response("gpt-6.2-sol", response).unwrap(),
    );
}

#[test]
fn replay_keeps_opaque_items_raw_arguments_phase_and_order_across_three_turns() {
    let p = profile();
    let cache = Default::default();
    let first = request();
    let replay = prepare(&p, &first, &cache);
    assert!(replay.wire.get("instructions").is_none());
    assert_eq!(
        replay.wire["input"][0],
        developer_item("Original developer instructions")
    );
    assert_eq!(replay.wire["store"], false);
    assert_eq!(
        replay.wire["include"],
        json!(["reasoning.encrypted_content"])
    );
    remember(&replay, &output());
    let second = next_request(&first, &output());
    let replay2 = prepare(&p, &second, &cache);
    assert_eq!(replay2.status, "replayed");
    let mut prefix = replay.wire["input"].as_array().unwrap().clone();
    prefix.extend(output()["output"].as_array().unwrap().clone());
    assert_eq!(
        &replay2.wire["input"].as_array().unwrap()[..prefix.len()],
        prefix
    );
    assert_eq!(
        replay2.wire["input"][3]["arguments"],
        "{ \"z\": 2, \"a\": 1 }"
    );
    assert_eq!(replay2.wire["input"][4]["phase"], "commentary");
    assert_eq!(replay2.wire["input"][5]["type"], "function_call_output");
    let final_output = json!({"status":"completed", "output":[
        {"type":"reasoning","id":"rs2","encrypted_content":"opaque-2","summary":[]},
        {"type":"message","role":"assistant","phase":"final_answer","content":[{"type":"output_text","text":"Done"}]}
    ]});
    remember(&replay2, &final_output);
    let mut third = second.clone();
    third["messages"].as_array_mut().unwrap().extend([
        json!({"role":"assistant","content":"Done"}),
        json!({"role":"user","content":"Explain"}),
    ]);
    let replay3 = prepare(&p, &third, &cache);
    let mut expected = replay2.wire["input"].as_array().unwrap().clone();
    expected.extend(final_output["output"].as_array().unwrap().clone());
    assert_eq!(
        &replay3.wire["input"].as_array().unwrap()[..expected.len()],
        expected
    );
}

#[test]
fn settings_updates_append_and_replay_without_changing_original_prefix() {
    let mut p = profile();
    let cache = Default::default();
    let first = request();
    let replay = prepare(&p, &first, &cache);
    remember(&replay, &output());
    let mut second = next_request(&first, &output());
    second["system"] = json!("New instructions");
    second["tools"] = json!([tool("search"), tool("write")]);
    p.reasoning_effort = Some("high".into());
    let replay2 = prepare(&p, &second, &cache);
    assert_eq!(replay2.status, "replayed");
    assert_eq!(replay2.wire["tools"], replay.wire["tools"]);
    assert_eq!(replay2.wire["reasoning"], json!({"effort":"low"}));
    let input = replay2.wire["input"].as_array().unwrap();
    assert_eq!(input[0], replay.wire["input"][0]);
    assert_eq!(input[5]["role"], "developer");
    assert_eq!(
        input[6],
        json!({"type":"configuration_update","reasoning":{"effort":"high"}})
    );
    assert_eq!(input[7]["type"], "additional_tools");
    assert_eq!(input[7]["role"], "developer");
    assert_eq!(input[7]["tools"][0]["name"], "write");
    assert_eq!(
        replay2.wire["tool_choice"],
        json!({"type":"allowed_tools","mode":"auto",
        "tools":[{"type":"function","name":"search"},{"type":"function","name":"write"}]})
    );
    remember(&replay2, &output());
    let mut third = next_request(&second, &output());
    third["tools"] = json!([]);
    let replay3 = prepare(&p, &third, &cache);
    assert_eq!(replay3.wire["tool_choice"], "none");
    assert_eq!(replay3.wire["tools"], replay.wire["tools"]);
    assert_eq!(
        replay3.wire["input"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|v| v["type"] == "configuration_update")
            .count(),
        1
    );
    assert_eq!(
        replay3.wire["input"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|v| v["type"] == "additional_tools")
            .count(),
        1
    );
    assert_eq!(replay3.count_wire()["input"], replay3.wire["input"]);
    assert_eq!(replay3.count_wire()["tools"], replay3.wire["tools"]);
}

#[test]
fn edits_identity_changes_and_ambiguous_branches_never_reuse_incompatible_reasoning() {
    let p = profile();
    let cache = Default::default();
    let first = request();
    let replay = prepare(&p, &first, &cache);
    remember(&replay, &output());
    let second = next_request(&first, &output());
    for variant in ["history", "session", "model", "endpoint", "credential"] {
        let mut changed = second.clone();
        let mut provider = p.clone();
        let mut key = "fixture-key";
        match variant {
            "history" => changed["messages"][0]["content"] = json!("Edited earlier prompt"),
            "session" => changed["metadata"]["user_id"] = json!("different-session"),
            "model" => provider.model = "gpt-6.2-astra".into(),
            "endpoint" => provider.base_url = Url::parse("https://another.test/v1").unwrap(),
            "credential" => key = "other-key",
            _ => unreachable!(),
        }
        let result =
            ResponsesReplay::prepare(&provider, key, &changed, None, cache.clone(), false).unwrap();
        assert_ne!(result.status, "replayed", "{variant}");
        assert!(
            !result.wire.to_string().contains("opaque-fixture"),
            "{variant}"
        );
    }
    let mut branch = output();
    branch["output"][0]["encrypted_content"] = json!("different-opaque-state");
    remember(&replay, &branch);
    assert_eq!(prepare(&p, &second, &cache).status, "ambiguous-history");
}

#[test]
fn incompatible_settings_start_an_observable_new_segment() {
    let p = profile();
    let cache = Default::default();
    let first = request();
    remember(&prepare(&p, &first, &cache), &output());
    let second = next_request(&first, &output());
    let mut changed = second.clone();
    changed["tools"][0]["description"] = json!("Changed definition");
    assert_eq!(
        prepare(&p, &changed, &cache).status,
        "reset-tool-definition"
    );
    changed = second.clone();
    changed.as_object_mut().unwrap().remove("system");
    assert_eq!(prepare(&p, &changed, &cache).status, "reset-system-removed");
    let mut default_p = p.clone();
    default_p.reasoning_effort = None;
    let reset = prepare(&default_p, &second, &cache);
    assert_eq!(reset.status, "reset-reasoning-setting");
    assert!(reset.wire.get("reasoning").is_none());
    assert!(!reset.wire.to_string().contains("opaque-fixture"));

    let legacy_cache = Default::default();
    let mut legacy = p.clone();
    legacy.model = "gpt-5".into();
    remember(&prepare(&legacy, &first, &legacy_cache), &output());
    assert_eq!(prepare(&legacy, &second, &legacy_cache).status, "replayed");
    legacy.reasoning_effort = Some("high".into());
    assert_eq!(
        prepare(&legacy, &second, &legacy_cache).status,
        "reset-reasoning-setting"
    );
}

#[test]
fn anonymous_text_is_not_shared_and_explicit_header_isolates_sessions() {
    let p = profile();
    let cache = Default::default();
    let mut first = request();
    first.as_object_mut().unwrap().remove("metadata");
    let response = json!({"status":"completed","output":[
        {"type":"reasoning","encrypted_content":"opaque-fixture"},
        {"type":"message","role":"assistant","content":[{"type":"output_text","text":"Hello"}]}
    ]});
    remember(&prepare(&p, &first, &cache), &response);
    assert!(cache.read().unwrap().entries.is_empty());
    let replay = ResponsesReplay::prepare(
        &p,
        "fixture-key",
        &first,
        Some("session-a"),
        cache.clone(),
        false,
    )
    .unwrap();
    remember(&replay, &response);
    let mut next = first.clone();
    next["messages"].as_array_mut().unwrap().extend([
        json!({"role":"assistant","content":"Hello"}),
        json!({"role":"user","content":"Continue"}),
    ]);
    for (session, expected) in [("session-a", "replayed"), ("session-b", "history-miss")] {
        let r = ResponsesReplay::prepare(
            &p,
            "fixture-key",
            &next,
            Some(session),
            cache.clone(),
            false,
        )
        .unwrap();
        assert_eq!(r.status, expected);
    }
    // Upstreams need not issue globally unique call IDs. Never use them as a
    // substitute for conversation identity, even when visible histories match.
    remember(&prepare(&p, &first, &cache), &output());
    assert_eq!(
        prepare(&p, &next_request(&first, &output()), &cache).status,
        "no-session"
    );
    first["metadata"] = json!({"user_id":"bare-user-id"});
    assert_eq!(prepare(&p, &first, &cache).status, "no-session");
    first["metadata"]["user_id"] =
        json!(json!({"device_id":"device", "session_id":"json-session"}).to_string());
    let replay = prepare(&p, &first, &cache);
    remember(&replay, &output());
    assert_eq!(
        prepare(&p, &next_request(&first, &output()), &cache).status,
        "replayed"
    );
}

#[test]
fn cache_rejects_incomplete_unreplayable_transformed_and_expired_responses() {
    let p = profile();
    let cache = Default::default();
    let first = request();
    let replay = prepare(&p, &first, &cache);
    for variant in ["incomplete", "unencrypted", "transformed"] {
        let mut response = output();
        match variant {
            "incomplete" => {
                response["status"] = json!("incomplete");
                response["incomplete_details"] = json!({"reason":"max_output_tokens"});
            }
            "unencrypted" => {
                response["output"][0]
                    .as_object_mut()
                    .unwrap()
                    .remove("encrypted_content");
            }
            "transformed" => {
                response["input_transformations"] =
                    json!([{"type":"reasoning_removed","reason":"prefix_mismatch"}])
            }
            _ => unreachable!(),
        }
        remember(&replay, &response);
        assert!(cache.read().unwrap().entries.is_empty());
    }
    remember(&replay, &output());
    cache.write().unwrap().entries[0].created = Instant::now() - REPLAY_TTL;
    assert_eq!(
        prepare(&p, &next_request(&first, &output()), &cache).status,
        "history-miss"
    );
    assert_eq!(cache.read().unwrap().bytes, 0);
    for _ in 0..REPLAY_CACHE_ENTRIES + 5 {
        remember(&replay, &output());
    }
    assert_eq!(cache.read().unwrap().entries.len(), REPLAY_CACHE_ENTRIES);
}

fn frame(event: Value) -> SseFrame {
    SseFrame {
        event: None,
        data: event.to_string(),
    }
}

#[test]
fn stream_records_complete_items_only_after_successful_terminal_event() {
    let p = profile();
    let first = request();
    for finish in ["completed", "completed_empty", "failed", "eof", "cancelled"] {
        let cache = Default::default();
        let mut translator = ResponsesStreamTranslator::new(p.model.clone());
        translator.replay = Some(prepare(&p, &first, &cache));
        for (index, item) in output()["output"].as_array().unwrap().iter().enumerate() {
            translator
                .process_frame(&frame(
                    json!({"type":"response.output_item.added","output_index":index,"item":item}),
                ))
                .unwrap();
            translator
                .process_frame(&frame(
                    json!({"type":"response.output_item.done","output_index":index,"item":item}),
                ))
                .unwrap();
        }
        assert!(cache.read().unwrap().entries.is_empty());
        match finish {
            "completed" | "completed_empty" => {
                let mut response = json!({"status":"completed"});
                if finish == "completed_empty" { response["output"] = json!([]); }
                translator
                    .process_frame(&frame(
                        json!({"type":"response.completed","response":response}),
                    ))
                    .unwrap();
            }
            "failed" => {
                assert!(translator
                    .process_frame(&frame(
                        json!({"type":"response.failed","response":{"error":{"message":"failure"}}})
                    ))
                    .is_err());
            }
            "eof" => {
                assert!(translator.finish_eof().is_err());
            }
            "cancelled" => {
                drop(translator);
            }
            _ => unreachable!(),
        }
        assert_eq!(
            cache.read().unwrap().entries.len(),
            usize::from(finish.starts_with("completed"))
        );
        if finish.starts_with("completed") {
            assert_eq!(
                prepare(&p, &next_request(&first, &output()), &cache).status,
                "replayed"
            );
        }
    }
}

#[tokio::test]
async fn http_json_and_sse_preserve_reasoning_and_count_the_actual_replayed_input() {
    for streaming in [false, true] {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let upstream = Router::new().fallback(move |req: Request| {
            let tx = tx.clone();
            async move {
                let counting = req.uri().path().ends_with("input_tokens");
                let bytes = axum::body::to_bytes(req.into_body(), 1024 * 1024).await.unwrap();
                let wire: Value = serde_json::from_slice(&bytes).unwrap();
                tx.send(wire.clone()).unwrap();
                if counting { return Json(json!({"input_tokens":123})).into_response(); }
                let response = output();
                if wire["stream"] != true { return Json(response).into_response(); }
                let mut sse = String::new();
                let mut emit = |v: Value| { sse.push_str(&format!("data: {v}\n\n")); };
                for (index, item) in response["output"].as_array().unwrap().iter().enumerate() {
                    emit(json!({"type":"response.output_item.added","output_index":index,"item":item}));
                    if item["type"] == "message" {
                        emit(json!({"type":"response.output_text.delta","output_index":index,"content_index":0,"delta":"Reading now"}));
                    }
                    emit(json!({"type":"response.output_item.done","output_index":index,"item":item}));
                }
                emit(json!({"type":"response.completed","response":response}));
                ([("content-type","text/event-stream")], sse).into_response()
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut p = profile();
        p.base_url = Url::parse(&format!("http://{}/v1", listener.local_addr().unwrap())).unwrap();
        p.client = Client::builder().no_proxy().build().unwrap();
        let upstream_task = tokio::spawn(async move {
            axum::serve(listener, upstream).await.unwrap();
        });
        let (shutdown_tx, _) = tokio::sync::watch::channel(false);
        let state = Arc::new(AppState {
            openai_continuations: Default::default(),
            openai_diagnostics: Default::default(),
            gemini_continuations: Default::default(),
            routing: RwLock::new(ProviderRoutingState {
                profiles: vec![p],
                active_file: "replay.json".into(),
                ..Default::default()
            }),
            shutdown_tx,
            local_auth_token: "local-fixture".into(),
            fallback_api_key: None,
            settings_dir: PathBuf::new(),
            providers_dir: PathBuf::new(),
            bridge_state_path: PathBuf::new(),
            listen: "127.0.0.1:18787".parse().unwrap(),
            gemini_proxy: None,
            admin_state_lock: Default::default(),
            deep_probe_in_flight: Default::default(),
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let router = native_router(state.clone());
        let bridge_task = tokio::spawn(async move {
            axum::serve(listener, router).await.unwrap();
        });
        let client = Client::builder().no_proxy().build().unwrap();
        let mut first = request();
        first["stream"] = json!(streaming);
        let r = client
            .post(format!("{base}/v1/messages"))
            .bearer_auth("local-fixture")
            .json(&first)
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::OK);
        let first_body = r.text().await.unwrap();
        assert!(!first_body.contains("opaque-fixture"));
        let first_wire = rx.recv().await.unwrap();
        assert_eq!(state.openai_continuations.read().unwrap().entries.len(), 1);
        let mut second = next_request(&first, &output());
        state.routing.write().unwrap().profiles[0].reasoning_effort = Some("high".into());
        second["tools"] = json!([tool("search"), tool("write")]);
        let counted = client
            .post(format!("{base}/v1/messages/count_tokens"))
            .bearer_auth("local-fixture")
            .json(&second)
            .send()
            .await
            .unwrap();
        assert_eq!(
            counted.headers()["x-claude-bridge-token-count"],
            "openai-native"
        );
        assert_eq!(counted.json::<Value>().await.unwrap()["input_tokens"], 123);
        let count_wire = rx.recv().await.unwrap();
        let r = client
            .post(format!("{base}/v1/messages"))
            .bearer_auth("local-fixture")
            .json(&second)
            .send()
            .await
            .unwrap();
        assert_eq!(r.headers()["x-claude-bridge-reasoning"], "replayed");
        r.bytes().await.unwrap();
        let second_wire = rx.recv().await.unwrap();
        assert_eq!(second_wire["input"], count_wire["input"]);
        assert_eq!(second_wire["tools"], first_wire["tools"]);
        assert_eq!(second_wire["reasoning"]["effort"], "low");
        assert_eq!(second_wire["input"][2], output()["output"][0]);
        assert_eq!(second_wire["input"][3], output()["output"][1]);
        assert_eq!(second_wire["input"][4], output()["output"][2]);
        assert_eq!(second_wire["input"][5]["type"], "configuration_update");
        assert_eq!(second_wire["input"][6]["type"], "additional_tools");
        bridge_task.abort();
        upstream_task.abort();
    }
}
