//! Phase 3 GPT-6.3-Astra independent audit regression tests.
//!
//! Permanently reproduces and guards all 10 independent Phase 3 audit failures
//! plus deadline, streaming, ID uniqueness, continuation consistency, and
//! provider-routing safety invariants.
use super::*;
use crate::tests::sse_values;
use std::sync::atomic::{AtomicUsize, Ordering};

fn p3_make_profile(file_name: &str, config: Value) -> ProviderProfile {
    parse_profile(
        file_name.into(),
        config.as_object().unwrap(),
        "127.0.0.1:18787".parse().unwrap(),
        None,
    )
    .unwrap()
    .unwrap()
}

async fn p3_start_router(router: Router) -> (SocketAddr, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    (addr, handle)
}

fn p3_sse_frame(data: Value) -> SseFrame {
    SseFrame {
        event: None,
        data: data.to_string(),
    }
}

fn p3_build_state(
    profiles: Vec<ProviderProfile>,
    active_file: &str,
    active_issue: Option<ActiveProfileIssue>,
    failed_profiles: Vec<ProfileLoadFailure>,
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
            active_issue,
            failed_profiles,
            skipped_native_profiles: Vec::new(),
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

/// Helper for honest mock servers: extracts the dynamic challenge token from a prompt,
/// or extracts the tool_result text from a second-turn request.
fn extract_challenge_token(body: &Value) -> Option<String> {
    let mut texts = Vec::new();
    if let Some(input) = body.get("input").and_then(Value::as_array) {
        for item in input {
            if item.get("type").and_then(Value::as_str) == Some("function_call_output") {
                if let Some(out) = item.get("output").and_then(Value::as_str) {
                    return Some(out.trim().to_owned());
                }
            }
            if let Some(parts) = item.get("content").and_then(Value::as_array) {
                for p in parts {
                    if let Some(t) = p.get("text").and_then(Value::as_str) {
                        texts.push(t.to_owned());
                    }
                }
            }
        }
    }
    if let Some(messages) = body.get("messages").and_then(Value::as_array) {
        for msg in messages {
            if msg.get("role").and_then(Value::as_str) == Some("tool") {
                if let Some(out) = msg.get("content").and_then(Value::as_str) {
                    return Some(out.trim().to_owned());
                }
            }
            if let Some(t) = msg.get("content").and_then(Value::as_str) {
                texts.push(t.to_owned());
            } else if let Some(parts) = msg.get("content").and_then(Value::as_array) {
                for p in parts {
                    if let Some(t) = p.get("text").and_then(Value::as_str) {
                        texts.push(t.to_owned());
                    }
                }
            }
        }
    }
    for text in texts.iter().rev() {
        for prefix in ["READY_", "STREAM_OK_", "EFFORT_OK_", "TOOL_OK_", "PING_"] {
            if let Some(pos) = text.find(prefix) {
                let tail = &text[pos..];
                let token: String = tail
                    .chars()
                    .take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
                    .collect();
                if !token.is_empty() {
                    return Some(token);
                }
            }
        }
    }
    None
}

// ============================================================================
// 1. P0-1: independent_final_replaces_tool_with_message
// ============================================================================

#[tokio::test]
async fn independent_final_replaces_tool_with_message() {
    let mut tr = ResponsesStreamTranslator::new("gpt-6.3-astra".into());
    let mut evs = tr.start_events().unwrap();
    evs.extend(
        tr.process_frame(&p3_sse_frame(json!({
            "type": "response.output_item.done",
            "output_index": 0,
            "item": {
                "type": "function_call",
                "id": "fc1",
                "call_id": "c1",
                "name": "write",
                "arguments": "{\"path\":\"x\"}",
                "status": "completed"
            }
        })))
        .unwrap(),
    );
    let completed = tr.process_frame(&p3_sse_frame(json!({
        "type": "response.completed",
        "response": {
            "status": "completed",
            "output": [
                {
                    "type": "message",
                    "role": "assistant",
                    "content": [
                        {
                            "type": "output_text",
                            "text": "No changes."
                        }
                    ]
                }
            ]
        }
    })));
    assert!(
        completed.is_err(),
        "response.completed replacing cached tool with message MUST fail with protocol error instead of emitting stale tool"
    );
    let vals = sse_values(evs).await;
    assert!(
        !vals
            .iter()
            .any(|v| v.pointer("/content_block/type") == Some(&json!("tool_use"))),
        "stale write tool MUST NOT be emitted"
    );
    assert_eq!(tr.tool_call_count, 0);
}

// ============================================================================
// 2. P0-2: independent_final_null
// ============================================================================

#[tokio::test]
async fn independent_final_null() {
    let mut tr = ResponsesStreamTranslator::new("gpt-6.3-astra".into());
    let mut evs = tr.start_events().unwrap();
    evs.extend(
        tr.process_frame(&p3_sse_frame(json!({
            "type": "response.output_item.done",
            "output_index": 0,
            "item": {
                "type": "function_call",
                "id": "fc1",
                "call_id": "c1",
                "name": "write",
                "arguments": "{\"path\":\"x\"}",
                "status": "completed"
            }
        })))
        .unwrap(),
    );
    let completed = tr.process_frame(&p3_sse_frame(json!({
        "type": "response.completed",
        "response": {
            "status": "completed",
            "output": [
                {
                    "type": "function_call",
                    "id": "fc1",
                    "call_id": "c1",
                    "name": "write",
                    "arguments": null,
                    "status": "completed"
                }
            ]
        }
    })));
    assert!(
        completed.is_err(),
        "authoritative final arguments=null MUST fail instead of emitting previously cached args"
    );
    let vals = sse_values(evs).await;
    assert!(
        !vals
            .iter()
            .any(|v| v.pointer("/content_block/type") == Some(&json!("tool_use"))),
        "tool MUST NOT be emitted when final arguments is null"
    );
    assert_eq!(tr.tool_call_count, 0);
}

// ============================================================================
// 3. P0-3: independent_mixed_refusal
// ============================================================================

#[tokio::test]
async fn independent_mixed_refusal() {
    let resp = json!({
        "status": "completed",
        "output": [
            {
                "type": "message",
                "role": "assistant",
                "content": [
                    {
                        "type": "refusal",
                        "refusal": "declined"
                    }
                ]
            },
            {
                "type": "function_call",
                "id": "fc1",
                "call_id": "c1",
                "name": "write",
                "arguments": "{\"path\":\"x\"}",
                "status": "completed"
            }
        ]
    });

    // 1. Responses JSON
    let r_detail = translate_responses_response_detailed("gpt-6.3-astra", &resp).unwrap();
    assert_eq!(r_detail.message["stop_reason"], "refusal");
    assert_eq!(r_detail.tool_call_count, 0);
    assert!(
        !r_detail.message["content"]
            .as_array()
            .unwrap()
            .iter()
            .any(|b| b["type"] == "tool_use"),
        "Responses JSON MUST drop tool_use when refusal is present: {}",
        r_detail.message
    );
    assert!(
        r_detail.message["content"]
            .as_array()
            .unwrap()
            .iter()
            .any(|b| b["type"] == "text" && b["text"] == "declined"),
        "Responses JSON MUST preserve refusal text"
    );

    // 2. Responses SSE
    let mut r_tr = ResponsesStreamTranslator::new("gpt-6.3-astra".into());
    let mut r_evs = r_tr.start_events().unwrap();
    r_evs.extend(
        r_tr.process_frame(&p3_sse_frame(json!({
            "type": "response.completed",
            "response": resp
        })))
        .unwrap(),
    );
    let r_vals = sse_values(r_evs).await;
    assert_eq!(r_tr.tool_call_count, 0);
    assert!(
        !r_vals
            .iter()
            .any(|v| v.pointer("/content_block/type") == Some(&json!("tool_use"))),
        "Responses SSE MUST NOT emit tool_use when refusal is present"
    );
    assert!(
        !r_vals
            .iter()
            .any(|v| v.pointer("/delta/type") == Some(&json!("input_json_delta"))),
        "Responses SSE MUST NOT emit input_json_delta when refusal is present"
    );
    assert!(
        r_vals
            .iter()
            .any(|v| v.pointer("/delta/stop_reason") == Some(&json!("refusal"))),
        "Responses SSE MUST return stop_reason=refusal, got: {r_vals:?}"
    );

    // 3. Chat JSON
    let chat_resp = json!({
        "choices": [{
            "message": {
                "role": "assistant",
                "refusal": "declined",
                "tool_calls": [{
                    "id": "c1",
                    "type": "function",
                    "function": {"name": "write", "arguments": "{\"path\":\"x\"}"}
                }]
            },
            "finish_reason": "tool_calls"
        }]
    });
    let c_detail = translate_chat_response_detailed("gpt-6.3-astra", &chat_resp).unwrap();
    assert_eq!(c_detail.message["stop_reason"], "refusal");
    assert_eq!(c_detail.tool_call_count, 0);
    assert!(
        !c_detail.message["content"]
            .as_array()
            .unwrap()
            .iter()
            .any(|b| b["type"] == "tool_use"),
        "Chat JSON MUST drop tool_use when refusal is present"
    );

    // 4. Chat SSE
    let mut c_tr = ChatStreamTranslator::new("gpt-6.3-astra".into());
    let mut c_evs = c_tr.start_events().unwrap();
    c_evs.extend(
        c_tr.process_frame(&p3_sse_frame(json!({
            "choices": [{
                "delta": {
                    "refusal": "declined",
                    "tool_calls": [{
                        "index": 0,
                        "id": "c1",
                        "function": {"name": "write", "arguments": "{\"path\":\"x\"}"}
                    }]
                },
                "finish_reason": "tool_calls"
            }]
        })))
        .unwrap(),
    );
    c_evs.extend(
        c_tr.process_frame(&SseFrame {
            event: None,
            data: "[DONE]".into(),
        })
        .unwrap(),
    );
    let c_vals = sse_values(c_evs).await;
    assert_eq!(c_tr.tool_call_count, 0);
    assert!(
        !c_vals
            .iter()
            .any(|v| v.pointer("/content_block/type") == Some(&json!("tool_use"))),
        "Chat SSE MUST NOT emit tool_use when refusal is present"
    );
    assert!(
        c_vals
            .iter()
            .any(|v| v.pointer("/delta/stop_reason") == Some(&json!("refusal"))),
        "Chat SSE MUST return stop_reason=refusal"
    );
}

// ============================================================================
// 4. P0-4: independent_chat_duplicate_id
// ============================================================================

#[tokio::test]
async fn independent_chat_duplicate_id() {
    let mut c_tr = ChatStreamTranslator::new("gpt-6.3-astra".into());
    let _ = c_tr.start_events().unwrap();
    let step1 = c_tr.process_frame(&p3_sse_frame(json!({
        "choices": [
            {
                "delta": {
                    "tool_calls": [
                        {
                            "index": 0,
                            "id": "same",
                            "function": {
                                "name": "write",
                                "arguments": "{}"
                            }
                        },
                        {
                            "index": 1,
                            "id": "same",
                            "function": {
                                "name": "write",
                                "arguments": "{}"
                            }
                        }
                    ]
                },
                "finish_reason": "tool_calls"
            }
        ]
    })));
    let final_res = step1.and_then(|_| {
        c_tr.process_frame(&SseFrame {
            event: None,
            data: "[DONE]".into(),
        })
    });
    assert!(
        final_res.is_err(),
        "Chat SSE MUST reject duplicate tool_call id across different indices"
    );
    assert_eq!(c_tr.tool_call_count, 0);
}

// ============================================================================
// 5. P1-3: independent_truncated_text
// ============================================================================

#[tokio::test]
async fn independent_truncated_text() {
    let mut tr = ResponsesStreamTranslator::new("gpt-6.3-astra".into());
    let mut evs = tr.start_events().unwrap();
    evs.extend(
        tr.process_frame(&p3_sse_frame(json!({
            "type": "response.output_text.delta",
            "output_index": 0,
            "content_index": 0,
            "delta": "Hello"
        })))
        .unwrap(),
    );
    evs.extend(
        tr.process_frame(&p3_sse_frame(json!({
            "type": "response.incomplete",
            "response": {
                "status": "incomplete",
                "incomplete_details": {
                    "reason": "max_output_tokens"
                },
                "output": [
                    {
                        "type": "message",
                        "role": "assistant",
                        "content": [
                            {
                                "type": "output_text",
                                "text": "Hello there"
                            }
                        ]
                    }
                ]
            }
        })))
        .unwrap(),
    );
    let vals = sse_values(evs).await;
    let text: String = vals
        .iter()
        .filter_map(|v| v.pointer("/delta/text").and_then(Value::as_str))
        .collect();
    assert_eq!(
        text, "Hello there",
        "response.incomplete MUST merge consistent trailing text suffix"
    );
    assert!(vals
        .iter()
        .any(|v| v.pointer("/delta/stop_reason") == Some(&json!("max_tokens"))));
}

// ============================================================================
// 6. P1-4: independent_decoder_boundary
// ============================================================================

#[tokio::test]
async fn independent_decoder_boundary() {
    // Build an exact 8 MiB valid JSON object for tool arguments.
    let prefix = "{\"content\":\"";
    let suffix = "\"}";
    let exact_8m = MAX_STREAMED_TOOL_ARGUMENT_BYTES;
    let fill_len = exact_8m - prefix.len() - suffix.len();
    let mut raw_args = String::with_capacity(exact_8m);
    raw_args.push_str(prefix);
    raw_args.extend(std::iter::repeat_n('a', fill_len));
    raw_args.push_str(suffix);
    assert_eq!(raw_args.len(), exact_8m);

    let completed_ev = json!({
        "type": "response.completed",
        "response": {
            "status": "completed",
            "output": [
                {
                    "type": "function_call",
                    "id": "fc_big",
                    "call_id": "call_big",
                    "name": "write",
                    "status": "completed",
                    "arguments": raw_args
                }
            ]
        }
    });
    let wire_sse = format!("data: {}\n\n", completed_ev);
    let mut decoder = SseFrameDecoder::default();
    let mut frames = Vec::new();
    for chunk in wire_sse.as_bytes().chunks(16 * 1024) {
        let mut pushed = decoder
            .push_bytes(chunk)
            .expect("8 MiB valid tool arguments inside response.completed SSE MUST decode");
        frames.append(&mut pushed);
    }
    frames.extend(decoder.finish().unwrap());
    assert_eq!(frames.len(), 1);

    let mut tr = ResponsesStreamTranslator::new("gpt-6.3-astra".into());
    let mut evs = tr.start_events().unwrap();
    for frame in &frames {
        evs.extend(tr.process_frame(frame).unwrap());
    }
    let vals = sse_values(evs).await;
    let reassembled: String = vals
        .iter()
        .filter_map(|v| v.pointer("/delta/partial_json").and_then(Value::as_str))
        .collect();
    assert_eq!(reassembled.len(), exact_8m);
    assert_eq!(reassembled, raw_args);
    let parsed: Value = serde_json::from_str(&reassembled).unwrap();
    assert_eq!(parsed["content"].as_str().unwrap().len(), fill_len);
}

// ============================================================================
// 7. P1-1: audit_probe_negative_replies
// ============================================================================

#[tokio::test]
async fn audit_probe_negative_replies() {
    let call_idx = Arc::new(AtomicUsize::new(0));
    let call_clone = call_idx.clone();
    let upstream = Router::new().fallback(move |req: Request| {
        let call_idx = call_clone.clone();
        async move {
            let path = req.uri().path().to_string();
            let bytes = axum::body::to_bytes(req.into_body(), 1024 * 1024)
                .await
                .unwrap();
            let body: Value = serde_json::from_slice(&bytes).unwrap();
            if path.ends_with("/input_tokens") {
                return Json(json!({"object": "response.input_tokens", "input_tokens": 20}))
                    .into_response();
            }
            if body["stream"] == true {
                let sse = format!(
                    "data: {}\n\ndata: {}\n\n",
                    json!({"type": "response.output_text.delta", "output_index": 0, "content_index": 0, "delta": "NOT_STREAM_OK"}),
                    json!({"type": "response.completed", "response": {"status": "completed", "model": "gpt-6.3-astra"}})
                );
                return ([("content-type", "text/event-stream")], sse).into_response();
            }
            if body.pointer("/text/format/type") == Some(&json!("json_schema")) {
                return Json(json!({
                    "status": "completed",
                    "model": "gpt-6.3-astra",
                    "output": [{"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "{\"ok\":true}"}]}]
                }))
                .into_response();
            }
            if body.get("tools").is_some() {
                let has_tool_out = body["input"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|x| x["type"] == "function_call_output");
                if !has_tool_out {
                    return Json(json!({
                        "status": "completed",
                        "model": "gpt-6.3-astra",
                        "output": [
                            {"type": "reasoning", "id": "rs1", "summary": [], "encrypted_content": "enc1"},
                            {"type": "function_call", "id": "fc1", "call_id": "tc1", "name": "echo_probe", "status": "completed", "arguments": "{\"value\":\"ping\"}"}
                        ]
                    }))
                    .into_response();
                }
                return Json(json!({
                    "status": "completed",
                    "model": "gpt-6.3-astra",
                    "output": [{"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "I never received pong."}]}]
                }))
                .into_response();
            }
            let n = call_idx.fetch_add(1, Ordering::SeqCst);
            let reply = if n == 0 { "NOT READY" } else { "unrelated" };
            Json(json!({
                "status": "completed",
                "model": "gpt-6.3-astra",
                "output": [{"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": reply}]}]
            }))
            .into_response()
        }
    });
    let (addr, task) = p3_start_router(upstream).await;
    let mut p = p3_make_profile(
        "probe.json",
        json!({
            "protocol": "openai-responses",
            "model": "gpt-6.3-astra",
            "reasoning_effort": "high",
            "base_url": format!("http://{addr}/v1"),
            "api_key": "k"
        }),
    );
    p.client = Client::builder().no_proxy().build().unwrap();
    let state = p3_build_state(
        vec![p.clone()],
        "probe.json",
        None,
        Vec::new(),
        "tok-12345678901234567890123456789012",
        PathBuf::new(),
        PathBuf::new(),
        PathBuf::new(),
    );
    let report = run_deep_compatibility_probe(&p, &state).await;
    task.abort();

    let find = |name: &str| {
        report["checks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["check"] == name)
            .cloned()
            .unwrap()
    };
    assert_eq!(report["status"], "error", "negative replies must fail probe: {report}");
    assert_eq!(find("messages_json")["status"], "failed");
    assert_eq!(find("messages_sse")["status"], "failed");
    assert_eq!(find("tool_continuation")["status"], "failed");
    assert_eq!(find("selected_reasoning_effort")["status"], "failed");
}

// ============================================================================
// 8. P1-2: audit_probe_unreported_model
// ============================================================================

#[tokio::test]
async fn audit_probe_unreported_model() {
    let upstream = Router::new().fallback(move |req: Request| async move {
        let path = req.uri().path().to_string();
        let bytes = axum::body::to_bytes(req.into_body(), 1024 * 1024)
            .await
            .unwrap();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        if path.ends_with("/input_tokens") {
            return Json(json!({"object": "response.input_tokens", "input_tokens": 20}))
                .into_response();
        }
        let challenge = extract_challenge_token(&body);
        if body["stream"] == true {
            let reply = challenge.unwrap_or_else(|| "STREAM_OK".into());
            let sse = format!(
                "data: {}\n\ndata: {}\n\n",
                json!({"type": "response.output_text.delta", "output_index": 0, "content_index": 0, "delta": reply}),
                json!({"type": "response.completed", "response": {"status": "completed"}})
            );
            return ([("content-type", "text/event-stream")], sse).into_response();
        }
        if body.pointer("/text/format/type") == Some(&json!("json_schema")) {
            return Json(json!({
                "status": "completed",
                "output": [{"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "{\"ok\":true}"}]}]
            }))
            .into_response();
        }
        if body.get("tools").is_some() {
            let has_tool_out = body["input"]
                .as_array()
                .unwrap()
                .iter()
                .any(|x| x["type"] == "function_call_output");
            if !has_tool_out {
                let arg_val = challenge.unwrap_or_else(|| "ping".into());
                let args = json!({"value": arg_val}).to_string();
                return Json(json!({
                    "status": "completed",
                    "output": [
                        {"type": "reasoning", "id": "rs1", "summary": [], "encrypted_content": "enc1"},
                        {"type": "function_call", "id": "fc1", "call_id": "tc1", "name": "echo_probe", "status": "completed", "arguments": args}
                    ]
                }))
                .into_response();
            }
            let reply = challenge.unwrap_or_else(|| "pong".into());
            return Json(json!({
                "status": "completed",
                "output": [{"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": reply}]}]
            }))
            .into_response();
        }
        let reply = challenge.unwrap_or_else(|| "READY".into());
        Json(json!({
            "status": "completed",
            "output": [{"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": reply}]}]
        }))
        .into_response()
    });
    let (addr, task) = p3_start_router(upstream).await;
    let mut p = p3_make_profile(
        "unreported.json",
        json!({
            "protocol": "openai-responses",
            "model": "gpt-6.3-astra",
            "reasoning_effort": "low",
            "base_url": format!("http://{addr}/v1"),
            "api_key": "k"
        }),
    );
    p.client = Client::builder().no_proxy().build().unwrap();
    let state = p3_build_state(
        vec![p.clone()],
        "unreported.json",
        None,
        Vec::new(),
        "tok-12345678901234567890123456789012",
        PathBuf::new(),
        PathBuf::new(),
        PathBuf::new(),
    );
    let report = run_deep_compatibility_probe(&p, &state).await;
    task.abort();

    for check_name in [
        "messages_json",
        "messages_sse",
        "structured_outputs",
        "tool_call",
        "tool_continuation",
        "selected_reasoning_effort",
    ] {
        let check = report["checks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["check"] == check_name)
            .unwrap();
        assert_eq!(
            check["detail"]["model_match"], "unreported",
            "{check_name} MUST report model_match=unreported when upstream omits model: {check}"
        );
        assert!(
            check["detail"]["upstream_reported_model"].is_null()
                && check["detail"]["response_model"].is_null(),
            "{check_name} MUST NOT claim configured model was upstream-reported: {check}"
        );
    }
    assert_eq!(
        report["status"], "unverified",
        "overall status MUST be unverified when model identity was never reported: {report}"
    );
    assert!(
        report["summary"]["unverified"].as_u64().unwrap_or(0) > 0,
        "summary.unverified MUST be > 0 when upstream omitted model: {report}"
    );
}

// ============================================================================
// 9. P0-5 Scenario A: audit_broken_provider_vs_legacy
// ============================================================================

#[test]
fn audit_broken_provider_vs_legacy() {
    let temp = env::temp_dir().join(format!("p3-broken-legacy-{}", Uuid::new_v4()));
    let providers = temp.join("providers");
    let settings = temp.join("settings");
    fs::create_dir_all(&providers).unwrap();
    fs::create_dir_all(&settings).unwrap();
    let state_path = temp.join("bridge-state.json");
    let listen: SocketAddr = "127.0.0.1:18787".parse().unwrap();

    fs::write(
        &state_path,
        json!({"active_profile": "settings - work.json"}).to_string(),
    )
    .unwrap();
    fs::write(providers.join("settings - work.json"), "{").unwrap();
    fs::write(
        settings.join("settings - work.json"),
        json!({
            "env": {
                "ANTHROPIC_BASE_URL": "https://other.test",
                "ANTHROPIC_MODEL": "other",
                "ANTHROPIC_API_KEY": "mock"
            }
        })
        .to_string(),
    )
    .unwrap();

    let (mut profiles, failures) =
        load_profiles_detailed(&providers, &settings, listen, None, true).unwrap();
    let restore = restore_profile_settings_checked(&mut profiles, &failures, &state_path);
    let _ = fs::remove_dir_all(&temp);

    assert!(
        restore.active_file.is_empty(),
        "broken native profile MUST NOT be replaced by legacy profile: active={} profiles={:?}",
        restore.active_file,
        profiles
            .iter()
            .map(|p| (&p.file_name, &p.model))
            .collect::<Vec<_>>()
    );
    assert!(
        restore.active_issue.is_some(),
        "broken native profile MUST record active_issue"
    );
    assert!(
        !profiles.iter().any(|p| p.model == "other"),
        "legacy profile with same name as broken native profile MUST NOT hijack native identity"
    );
}

// ============================================================================
// 10. P0-5 Scenario B: audit_disabled_provider_vs_legacy
// ============================================================================

#[test]
fn audit_disabled_provider_vs_legacy() {
    let temp = env::temp_dir().join(format!("p3-disabled-legacy-{}", Uuid::new_v4()));
    let providers = temp.join("providers");
    let settings = temp.join("settings");
    fs::create_dir_all(&providers).unwrap();
    fs::create_dir_all(&settings).unwrap();
    let state_path = temp.join("bridge-state.json");
    let listen: SocketAddr = "127.0.0.1:18787".parse().unwrap();

    fs::write(
        &state_path,
        json!({"active_profile": "settings - work.json"}).to_string(),
    )
    .unwrap();
    fs::write(
        providers.join("settings - work.json"),
        json!({
            "enabled": false,
            "base_url": "https://intended.test/v1",
            "model": "intended",
            "api_key": "k"
        })
        .to_string(),
    )
    .unwrap();
    fs::write(
        settings.join("Settings - Work.json"),
        json!({
            "env": {
                "ANTHROPIC_BASE_URL": "https://other.test",
                "ANTHROPIC_MODEL": "other",
                "ANTHROPIC_API_KEY": "mock"
            }
        })
        .to_string(),
    )
    .unwrap();

    let (mut profiles, failures) =
        load_profiles_detailed(&providers, &settings, listen, None, true).unwrap();
    let restore = restore_profile_settings_checked(&mut profiles, &failures, &state_path);
    let _ = fs::remove_dir_all(&temp);

    assert!(
        restore.active_file.is_empty(),
        "disabled native profile MUST NOT be replaced by legacy profile: active={} profiles={:?}",
        restore.active_file,
        profiles
            .iter()
            .map(|p| (&p.file_name, &p.model))
            .collect::<Vec<_>>()
    );
    assert!(
        restore.active_issue.is_some(),
        "disabled native profile MUST record active_issue"
    );
    assert!(
        !profiles.iter().any(|p| p.model == "other"),
        "legacy profile matching disabled native profile MUST NOT hijack native identity"
    );
}

// ============================================================================
// 11. P1-5 reproduction: slow continuous response body exceeds timeout budget
// ============================================================================

#[tokio::test]
async fn phase3_slow_continuous_body_respects_total_timeout() {
    let upstream = Router::new().fallback(|_req: Request| async move {
        let payload = json!({
            "status": "completed",
            "model": "gpt-6.3-astra",
            "output": [{"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "SLOW_DONE"}]}]
        })
        .to_string();
        let bytes = payload.into_bytes();
        let chunks: Vec<Vec<u8>> = bytes.chunks(16).map(|c| c.to_vec()).collect();
        let body_stream = stream::unfold(chunks.into_iter(), |mut iter| async move {
            let next = iter.next()?;
            tokio::time::sleep(Duration::from_millis(25)).await;
            Some((Ok::<_, std::io::Error>(axum::body::Bytes::from(next)), iter))
        });
        (
            [("content-type", "application/json")],
            Body::from_stream(body_stream),
        )
            .into_response()
    });
    let (addr, task) = p3_start_router(upstream).await;
    let mut p = p3_make_profile(
        "slowbody.json",
        json!({
            "protocol": "openai-responses",
            "model": "gpt-6.3-astra",
            "base_url": format!("http://{addr}/v1"),
            "api_key": "k"
        }),
    );
    p.client = Client::builder().no_proxy().build().unwrap();
    let req = json!({
        "model": "claude-probe",
        "max_tokens": 64,
        "messages": [{"role": "user", "content": "hi"}]
    });
    let started = Instant::now();
    let res = handle_create_message_with_timeout(
        &p,
        "k",
        &req,
        None,
        None,
        Default::default(),
        Default::default(),
        Duration::from_millis(90),
    )
    .await;
    let elapsed = started.elapsed();
    task.abort();
    assert_eq!(
        res.status(),
        StatusCode::GATEWAY_TIMEOUT,
        "slow continuous JSON body (taking {:?}) MUST time out under total deadline, not succeed with {}",
        elapsed,
        res.status()
    );
}
