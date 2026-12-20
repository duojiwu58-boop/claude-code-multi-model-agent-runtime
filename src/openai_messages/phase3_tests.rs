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

#[allow(clippy::too_many_arguments)]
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
pub(super) fn extract_challenge_token(body: &Value) -> Option<String> {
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
                    let arg_val = extract_challenge_token(&body).unwrap_or_else(|| "ping".into());
                    let args = json!({"value": arg_val}).to_string();
                    return Json(json!({
                        "status": "completed",
                        "model": "gpt-6.3-astra",
                        "output": [
                            {"type": "reasoning", "id": "rs1", "summary": [], "encrypted_content": "enc1"},
                            {"type": "function_call", "id": "fc1", "call_id": "tc1", "name": "echo_probe", "status": "completed", "arguments": args}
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
    assert_eq!(
        report["status"], "error",
        "negative replies must fail probe: {report}"
    );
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

// ============================================================================
// 12. P0-1 & P0-2 Extended: Output variants, null/conflict args, cache parity
// ============================================================================

#[tokio::test]
async fn phase3_tool_reconciliation_output_variants_and_cache_consistency() {
    let p = p3_make_profile(
        "p3.json",
        json!({
            "protocol": "openai-responses",
            "model": "gpt-6.3-astra",
            "base_url": "https://example.test/v1",
            "api_key": "k"
        }),
    );
    let base_req = json!({
        "model": "claude",
        "max_tokens": 512,
        "tools": [{"name": "write", "input_schema": {"type": "object", "properties": {"path": {"type": "string"}}}}],
        "messages": [{"role": "user", "content": "edit"}]
    });

    // 1. Cached tool replaced by reasoning -> rejected, 0 tools, nothing cached
    {
        let cache: Arc<RwLock<ResponsesContinuationCache>> = Default::default();
        let mut tr = ResponsesStreamTranslator::new("gpt-6.3-astra".into());
        tr.replay = Some(
            ResponsesReplay::prepare(&p, "k", &base_req, Some("s-r1"), cache.clone(), true)
                .unwrap(),
        );
        tr.process_frame(&p3_sse_frame(json!({
            "type": "response.output_item.done",
            "output_index": 0,
            "item": {"type": "function_call", "id": "fc1", "call_id": "c1", "name": "write", "arguments": "{\"path\":\"a\"}", "status": "completed"}
        })))
        .unwrap();
        let err = tr.process_frame(&p3_sse_frame(json!({
            "type": "response.completed",
            "response": {
                "status": "completed",
                "output": [{"type": "reasoning", "id": "rs1", "summary": [], "encrypted_content": "enc"}]
            }
        })));
        assert!(err.is_err());
        assert_eq!(tr.tool_call_count, 0);
        assert!(cache.read().unwrap().entries.is_empty());
    }

    // 2. Cached parallel tool disappears in authoritative non-empty output -> rejected
    {
        let cache: Arc<RwLock<ResponsesContinuationCache>> = Default::default();
        let mut tr = ResponsesStreamTranslator::new("gpt-6.3-astra".into());
        tr.replay = Some(
            ResponsesReplay::prepare(&p, "k", &base_req, Some("s-r2"), cache.clone(), true)
                .unwrap(),
        );
        for (idx, cid) in [(0usize, "c1"), (1usize, "c2")] {
            tr.process_frame(&p3_sse_frame(json!({
                "type": "response.output_item.done",
                "output_index": idx,
                "item": {"type": "function_call", "id": format!("fc{idx}"), "call_id": cid, "name": "write", "arguments": "{}", "status": "completed"}
            })))
            .unwrap();
        }
        let err = tr.process_frame(&p3_sse_frame(json!({
            "type": "response.completed",
            "response": {
                "status": "completed",
                "output": [
                    {"type": "function_call", "id": "fc0", "call_id": "c1", "name": "write", "arguments": "{}", "status": "completed"}
                ]
            }
        })));
        assert!(
            err.is_err(),
            "disappeared tool at index 1 MUST reject whole batch"
        );
        assert!(cache.read().unwrap().entries.is_empty());
    }

    // 3. Explicit output: null, wrong type, and empty [] with unconfirmed added tool -> ALL rejected
    for bad_output in [json!(null), json!("bad"), json!(123), json!({})] {
        let mut tr = ResponsesStreamTranslator::new("gpt-6.3-astra".into());
        tr.process_frame(&p3_sse_frame(json!({
            "type": "response.output_item.done",
            "output_index": 0,
            "item": {"type": "function_call", "id": "fc1", "call_id": "c1", "name": "write", "arguments": "{}", "status": "completed"}
        })))
        .unwrap();
        assert!(
            tr.process_frame(&p3_sse_frame(json!({
                "type": "response.completed",
                "response": {"status": "completed", "output": bad_output}
            })))
            .is_err(),
            "output={bad_output} MUST be rejected"
        );
    }
    {
        let mut tr = ResponsesStreamTranslator::new("gpt-6.3-astra".into());
        tr.process_frame(&p3_sse_frame(json!({
            "type": "response.output_item.added",
            "output_index": 0,
            "item": {"type": "function_call", "id": "fc1", "call_id": "c1", "name": "write", "arguments": "{}"}
        })))
        .unwrap();
        assert!(
            tr.process_frame(&p3_sse_frame(json!({
                "type": "response.completed",
                "response": {"status": "completed", "output": []}
            })))
            .is_err(),
            "explicit empty output: [] with unconfirmed added tool MUST be rejected"
        );
    }

    // 4. function_call_arguments.done with explicit null after valid deltas -> rejected!
    {
        let mut tr = ResponsesStreamTranslator::new("gpt-6.3-astra".into());
        tr.process_frame(&p3_sse_frame(json!({
            "type": "response.output_item.added",
            "output_index": 0,
            "item": {"type": "function_call", "id": "fc1", "call_id": "c1", "name": "write", "arguments": ""}
        })))
        .unwrap();
        tr.process_frame(&p3_sse_frame(json!({
            "type": "response.function_call_arguments.delta",
            "output_index": 0,
            "delta": "{\"path\":\"ok\"}"
        })))
        .unwrap();
        tr.process_frame(&p3_sse_frame(json!({
            "type": "response.function_call_arguments.done",
            "output_index": 0,
            "arguments": null
        })))
        .unwrap();
        assert!(
            tr.process_frame(&p3_sse_frame(json!({
                "type": "response.completed",
                "response": {"status": "completed"}
            })))
            .is_err(),
            "function_call_arguments.done null after valid delta MUST fail"
        );
    }

    // 5. Chat SSE: valid string followed by null -> rejected; placeholder null followed by valid string -> allowed!
    {
        let mut bad_chat = ChatStreamTranslator::new("gpt-6.3-astra".into());
        bad_chat
            .process_frame(&p3_sse_frame(json!({
                "choices": [{"delta": {"tool_calls": [{"index": 0, "id": "c1", "function": {"name": "write", "arguments": "{\"path\":\"a\"}"}}]}}]
            })))
            .unwrap();
        bad_chat
            .process_frame(&p3_sse_frame(json!({
                "choices": [{"delta": {"tool_calls": [{"index": 0, "function": {"arguments": null}}]}, "finish_reason": "tool_calls"}]
            })))
            .unwrap();
        assert!(
            bad_chat
                .process_frame(&SseFrame {
                    event: None,
                    data: "[DONE]".into()
                })
                .is_err(),
            "Chat SSE trailing null arguments after valid string MUST fail"
        );

        let mut ok_chat = ChatStreamTranslator::new("gpt-6.3-astra".into());
        let mut evs = ok_chat.start_events().unwrap();
        evs.extend(
            ok_chat
                .process_frame(&p3_sse_frame(json!({
                    "choices": [{"delta": {"tool_calls": [{"index": 0, "id": "c1", "function": {"name": "write", "arguments": null}}]}}]
                })))
                .unwrap(),
        );
        evs.extend(
            ok_chat
                .process_frame(&p3_sse_frame(json!({
                    "choices": [{"delta": {"tool_calls": [{"index": 0, "function": {"arguments": "{}"}}]}, "finish_reason": "tool_calls"}]
                })))
                .unwrap(),
        );
        evs.extend(
            ok_chat
                .process_frame(&SseFrame {
                    event: None,
                    data: "[DONE]".into(),
                })
                .unwrap(),
        );
        assert_eq!(ok_chat.tool_call_count, 1);
    }

    // 6. Normal compatible path: reasoning + message + parallel tools (tool 2 only in completed) -> passes & caches cleanly
    {
        let cache: Arc<RwLock<ResponsesContinuationCache>> = Default::default();
        let mut tr = ResponsesStreamTranslator::new("gpt-6.3-astra".into());
        tr.replay = Some(
            ResponsesReplay::prepare(&p, "k", &base_req, Some("s-ok"), cache.clone(), true)
                .unwrap(),
        );
        let mut evs = tr.start_events().unwrap();
        evs.extend(
            tr.process_frame(&p3_sse_frame(json!({
                "type": "response.output_item.done",
                "output_index": 0,
                "item": {"type": "reasoning", "id": "rs1", "summary": [], "encrypted_content": "enc_ok"}
            })))
            .unwrap(),
        );
        evs.extend(
            tr.process_frame(&p3_sse_frame(json!({
                "type": "response.output_item.done",
                "output_index": 1,
                "item": {"type": "function_call", "id": "fc1", "call_id": "c1", "name": "write", "arguments": "{\"path\":\"a\"}", "status": "completed"}
            })))
            .unwrap(),
        );
        evs.extend(
            tr.process_frame(&p3_sse_frame(json!({
                "type": "response.completed",
                "response": {
                    "id": "resp_ok",
                    "status": "completed",
                    "output": [
                        {"type": "reasoning", "id": "rs1", "summary": [], "encrypted_content": "enc_ok"},
                        {"type": "function_call", "id": "fc1", "call_id": "c1", "name": "write", "arguments": "{\"path\":\"a\"}", "status": "completed"},
                        {"type": "function_call", "id": "fc2", "call_id": "c2", "name": "write", "arguments": "{\"path\":\"b\"}", "status": "completed"}
                    ]
                }
            })))
            .unwrap(),
        );
        let vals = sse_values(evs).await;
        let ids: Vec<&str> = vals
            .iter()
            .filter(|v| v.pointer("/content_block/type") == Some(&json!("tool_use")))
            .filter_map(|v| v.pointer("/content_block/id").and_then(Value::as_str))
            .collect();
        assert_eq!(ids, vec!["c1", "c2"]);
        assert_eq!(tr.tool_call_count, 2);
        assert_eq!(cache.read().unwrap().entries.len(), 1);
    }
}

// ============================================================================
// 13. P0-3 Extended: Refusal safety matrix & continuation exclusion
// ============================================================================

#[tokio::test]
async fn phase3_refusal_safety_all_variants_and_continuation() {
    let p = p3_make_profile(
        "refusal.json",
        json!({
            "protocol": "openai-responses",
            "model": "gpt-6.3-astra",
            "base_url": "https://example.test/v1",
            "api_key": "k"
        }),
    );
    let req = json!({
        "model": "claude",
        "max_tokens": 256,
        "tools": [{"name": "write", "input_schema": {"type": "object", "properties": {}}}],
        "messages": [{"role": "user", "content": "do unsafe thing"}]
    });

    // 1. Tool BEFORE refusal, multiple tools + refusal, INVALID tool + refusal -> ALL drop tools cleanly with stop_reason=refusal!
    let mixed_cases = vec![
        (
            "tool_before_refusal",
            json!([
                {"type": "function_call", "id": "fc1", "call_id": "c1", "name": "write", "arguments": "{}", "status": "completed"},
                {"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "Wait."}, {"type": "refusal", "refusal": "Cannot comply."}]}
            ]),
        ),
        (
            "multiple_tools_with_refusal",
            json!([
                {"type": "message", "role": "assistant", "content": [{"type": "refusal", "refusal": "No."}]},
                {"type": "function_call", "id": "fc1", "call_id": "c1", "name": "write", "arguments": "{}", "status": "completed"},
                {"type": "function_call", "id": "fc2", "call_id": "c2", "name": "write", "arguments": "{\"a\":1}", "status": "completed"}
            ]),
        ),
        (
            "invalid_tool_with_refusal",
            json!([
                {"type": "function_call", "id": "fc1", "call_id": "c1", "name": "write", "arguments": "{broken", "status": "in_progress"},
                {"type": "message", "role": "assistant", "content": [{"type": "refusal", "refusal": "Refused."}]}
            ]),
        ),
    ];

    for (label, output) in mixed_cases {
        let resp = json!({"id": "resp_ref", "status": "completed", "output": output});
        let detail = translate_responses_response_detailed("gpt-6.3-astra", &resp).unwrap();
        assert_eq!(
            detail.message["stop_reason"], "refusal",
            "{label} JSON stop_reason"
        );
        assert_eq!(detail.tool_call_count, 0, "{label} JSON tool_call_count");
        assert!(
            !detail.message["content"]
                .as_array()
                .unwrap()
                .iter()
                .any(|b| b["type"] == "tool_use"),
            "{label} JSON must drop tools"
        );
        // Continuation cache MUST NOT retain dropped tools!
        let cache: Arc<RwLock<ResponsesContinuationCache>> = Default::default();
        let replay =
            ResponsesReplay::prepare(&p, "k", &req, Some("s-ref"), cache.clone(), false).unwrap();
        assert_eq!(replay.remember(&resp, &detail.message), "unreplayable");
        assert!(cache.read().unwrap().entries.is_empty());

        // Responses SSE parity
        let mut tr = ResponsesStreamTranslator::new("gpt-6.3-astra".into());
        tr.replay = Some(
            ResponsesReplay::prepare(&p, "k", &req, Some("s-ref-sse"), cache.clone(), true)
                .unwrap(),
        );
        let mut evs = tr.start_events().unwrap();
        evs.extend(
            tr.process_frame(&p3_sse_frame(
                json!({"type": "response.completed", "response": resp}),
            ))
            .unwrap(),
        );
        let vals = sse_values(evs).await;
        assert_eq!(tr.tool_call_count, 0, "{label} SSE tool_call_count");
        assert!(!vals
            .iter()
            .any(|v| v.pointer("/content_block/type") == Some(&json!("tool_use"))));
        assert!(vals
            .iter()
            .any(|v| v.pointer("/delta/stop_reason") == Some(&json!("refusal"))));
        assert!(
            cache.read().unwrap().entries.is_empty(),
            "{label} SSE must not cache dropped tools"
        );
    }

    // 2. refusal.delta + refusal.done streamed before tool
    {
        let mut tr = ResponsesStreamTranslator::new("gpt-6.3-astra".into());
        let mut evs = tr.start_events().unwrap();
        evs.extend(tr.process_frame(&p3_sse_frame(json!({"type": "response.refusal.delta", "output_index": 0, "content_index": 0, "delta": "Decl"}))).unwrap());
        evs.extend(tr.process_frame(&p3_sse_frame(json!({"type": "response.refusal.done", "output_index": 0, "content_index": 0, "refusal": "Declined"}))).unwrap());
        evs.extend(tr.process_frame(&p3_sse_frame(json!({"type": "response.output_item.done", "output_index": 1, "item": {"type": "function_call", "id": "fc1", "call_id": "c1", "name": "write", "arguments": "{}", "status": "completed"}}))).unwrap());
        evs.extend(
            tr.process_frame(&p3_sse_frame(
                json!({"type": "response.completed", "response": {"status": "completed"}}),
            ))
            .unwrap(),
        );
        let vals = sse_values(evs).await;
        assert_eq!(tr.tool_call_count, 0);
        assert!(vals
            .iter()
            .any(|v| v.pointer("/delta/stop_reason") == Some(&json!("refusal"))));
        let txt: String = vals
            .iter()
            .filter_map(|v| v.pointer("/delta/text").and_then(Value::as_str))
            .collect();
        assert_eq!(txt, "Declined");
    }

    // 3. Deterministic handling when BOTH refusal AND max_tokens appear across all 4 paths!
    let resp_both = json!({
        "status": "incomplete",
        "incomplete_details": {"reason": "max_output_tokens"},
        "output": [
            {"type": "message", "role": "assistant", "content": [{"type": "refusal", "refusal": "Cannot help"}]},
            {"type": "function_call", "id": "fc1", "call_id": "c1", "name": "write", "arguments": "{}", "status": "completed"}
        ]
    });
    let r_both = translate_responses_response_detailed("gpt-6.3-astra", &resp_both).unwrap();
    assert_eq!(r_both.message["stop_reason"], "refusal");
    assert_eq!(r_both.truncation_reason, Some("max_output_tokens"));
    assert_eq!(r_both.tool_call_count, 0);

    let mut r_tr_both = ResponsesStreamTranslator::new("gpt-6.3-astra".into());
    let mut r_evs_both = r_tr_both.start_events().unwrap();
    r_evs_both.extend(
        r_tr_both
            .process_frame(&p3_sse_frame(
                json!({"type": "response.incomplete", "response": resp_both}),
            ))
            .unwrap(),
    );
    let r_vals_both = sse_values(r_evs_both).await;
    assert!(r_vals_both
        .iter()
        .any(|v| v.pointer("/delta/stop_reason") == Some(&json!("refusal"))));
    assert_eq!(r_tr_both.truncation_reason, Some("max_output_tokens"));
    assert_eq!(r_tr_both.tool_call_count, 0);

    let chat_both = json!({
        "choices": [{
            "message": {
                "role": "assistant",
                "refusal": "Cannot help",
                "tool_calls": [{"id": "c1", "type": "function", "function": {"name": "write", "arguments": "{}"}}]
            },
            "finish_reason": "length"
        }]
    });
    let c_both = translate_chat_response_detailed("gpt-6.3-astra", &chat_both).unwrap();
    assert_eq!(c_both.message["stop_reason"], "refusal");
    assert_eq!(c_both.truncation_reason, Some("max_output_tokens"));
    assert_eq!(c_both.tool_call_count, 0);

    let mut c_tr_both = ChatStreamTranslator::new("gpt-6.3-astra".into());
    let mut c_evs_both = c_tr_both.start_events().unwrap();
    c_evs_both.extend(c_tr_both.process_frame(&p3_sse_frame(json!({
        "choices": [{"delta": {"refusal": "Cannot help", "tool_calls": [{"index": 0, "id": "c1", "function": {"name": "write", "arguments": "{}"}}]}, "finish_reason": "length"}]
    }))).unwrap());
    c_evs_both.extend(
        c_tr_both
            .process_frame(&SseFrame {
                event: None,
                data: "[DONE]".into(),
            })
            .unwrap(),
    );
    let c_vals_both = sse_values(c_evs_both).await;
    assert!(c_vals_both
        .iter()
        .any(|v| v.pointer("/delta/stop_reason") == Some(&json!("refusal"))));
    assert_eq!(c_tr_both.truncation_reason, Some("max_output_tokens"));
    assert_eq!(c_tr_both.tool_call_count, 0);

    // 4. Plain text containing the word "refusal" MUST NOT trigger protocol refusal!
    let plain_word = json!({
        "status": "completed",
        "output": [
            {"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "Testing the word refusal in plain output."}]},
            {"type": "function_call", "id": "fc1", "call_id": "c1", "name": "write", "arguments": "{}", "status": "completed"}
        ]
    });
    let plain_res = translate_responses_response_detailed("gpt-6.3-astra", &plain_word).unwrap();
    assert_eq!(plain_res.message["stop_reason"], "tool_use");
    assert_eq!(plain_res.tool_call_count, 1);

    let plain_chat = json!({
        "choices": [{
            "message": {
                "role": "assistant",
                "content": "This discusses refusal handling.",
                "tool_calls": [{"id": "c1", "type": "function", "function": {"name": "write", "arguments": "{}"}}]
            },
            "finish_reason": "tool_calls"
        }]
    });
    let plain_chat_res = translate_chat_response_detailed("gpt-6.3-astra", &plain_chat).unwrap();
    assert_eq!(plain_chat_res.message["stop_reason"], "tool_use");
    assert_eq!(plain_chat_res.tool_call_count, 1);
}

// ============================================================================
// 14. P0-4 Extended: Tool call ID uniqueness across all 4 paths
// ============================================================================

#[tokio::test]
async fn phase3_tool_call_id_uniqueness_across_all_four_paths() {
    // Chat JSON duplicate id -> rejected
    let chat_dup = json!({
        "choices": [{
            "message": {
                "role": "assistant",
                "tool_calls": [
                    {"id": "dup", "type": "function", "function": {"name": "write", "arguments": "{}"}},
                    {"id": "dup", "type": "function", "function": {"name": "write", "arguments": "{}"}}
                ]
            },
            "finish_reason": "tool_calls"
        }]
    });
    assert!(translate_chat_response("gpt-6.3-astra", &chat_dup).is_err());

    // Chat JSON same name, DIFFERENT ids -> legal!
    let chat_ok = json!({
        "choices": [{
            "message": {
                "role": "assistant",
                "tool_calls": [
                    {"id": "c1", "type": "function", "function": {"name": "write", "arguments": "{}"}},
                    {"id": "c2", "type": "function", "function": {"name": "write", "arguments": "{}"}}
                ]
            },
            "finish_reason": "tool_calls"
        }]
    });
    assert_eq!(
        translate_chat_response_detailed("gpt-6.3-astra", &chat_ok)
            .unwrap()
            .tool_call_count,
        2
    );

    // Responses JSON duplicate call_id -> rejected
    let r_dup_call = json!({
        "status": "completed",
        "output": [
            {"type": "function_call", "id": "fc1", "call_id": "dup", "name": "write", "arguments": "{}", "status": "completed"},
            {"type": "function_call", "id": "fc2", "call_id": "dup", "name": "write", "arguments": "{}", "status": "completed"}
        ]
    });
    assert!(translate_responses_response("gpt-6.3-astra", &r_dup_call).is_err());

    // Responses JSON duplicate item.id -> rejected
    let r_dup_item = json!({
        "status": "completed",
        "output": [
            {"type": "function_call", "id": "same_item", "call_id": "c1", "name": "write", "arguments": "{}", "status": "completed"},
            {"type": "function_call", "id": "same_item", "call_id": "c2", "name": "write", "arguments": "{}", "status": "completed"}
        ]
    });
    assert!(translate_responses_response("gpt-6.3-astra", &r_dup_item).is_err());

    // Responses JSON call_id / item.id fallback collision -> rejected!
    let r_fallback_collide = json!({
        "status": "completed",
        "output": [
            {"type": "function_call", "id": "fc1", "call_id": "shared", "name": "write", "arguments": "{}", "status": "completed"},
            {"type": "function_call", "id": "shared", "name": "write", "arguments": "{}", "status": "completed"}
        ]
    });
    assert!(translate_responses_response("gpt-6.3-astra", &r_fallback_collide).is_err());

    // Responses SSE duplicate call_id across different output_index -> rejected!
    let mut r_sse_dup = ResponsesStreamTranslator::new("gpt-6.3-astra".into());
    r_sse_dup
        .process_frame(&p3_sse_frame(json!({
            "type": "response.output_item.done", "output_index": 0,
            "item": {"type": "function_call", "id": "fc1", "call_id": "same", "name": "write", "arguments": "{}", "status": "completed"}
        })))
        .unwrap();
    assert!(
        r_sse_dup
            .process_frame(&p3_sse_frame(json!({
                "type": "response.output_item.done", "output_index": 1,
                "item": {"type": "function_call", "id": "fc2", "call_id": "same", "name": "write", "arguments": "{}", "status": "completed"}
            })))
            .is_err(),
        "Responses SSE duplicate call_id across output_index MUST fail"
    );

    // Responses SSE cross-index item_id reference in arguments.delta -> rejected!
    let mut r_sse_cross = ResponsesStreamTranslator::new("gpt-6.3-astra".into());
    r_sse_cross
        .process_frame(&p3_sse_frame(json!({
            "type": "response.output_item.added", "output_index": 0,
            "item": {"type": "function_call", "id": "fc0", "call_id": "c0", "name": "write", "arguments": ""}
        })))
        .unwrap();
    r_sse_cross
        .process_frame(&p3_sse_frame(json!({
            "type": "response.output_item.added", "output_index": 1,
            "item": {"type": "function_call", "call_id": "c1", "name": "write", "arguments": ""}
        })))
        .unwrap();
    assert!(
        r_sse_cross
            .process_frame(&p3_sse_frame(json!({
                "type": "response.function_call_arguments.delta",
                "output_index": 1,
                "item_id": "fc0",
                "delta": "{}"
            })))
            .is_err(),
        "Cross-index item_id reference MUST fail"
    );

    // Missing upstream IDs: fallback succeeds for stateless delivery, but continuation refuses to cache mismatch!
    let no_id_resp = json!({
        "id": "resp_noid",
        "status": "completed",
        "output": [{"type": "function_call", "name": "write", "arguments": "{}", "status": "completed"}]
    });
    let no_id_msg = translate_responses_response("gpt-6.3-astra", &no_id_resp).unwrap();
    assert!(no_id_msg["content"][0]["id"]
        .as_str()
        .unwrap()
        .starts_with("toolu_"));
    let p = p3_make_profile(
        "noid.json",
        json!({"protocol": "openai-responses", "model": "gpt-6.3-astra", "base_url": "https://example.test/v1", "api_key": "k"}),
    );
    let cache: Arc<RwLock<ResponsesContinuationCache>> = Default::default();
    let replay = ResponsesReplay::prepare(
        &p,
        "k",
        &json!({"model": "claude", "max_tokens": 64, "messages": [{"role": "user", "content": "hi"}]}),
        Some("s-noid"),
        cache.clone(),
        false,
    )
    .unwrap();
    assert_eq!(replay.remember(&no_id_resp, &no_id_msg), "unreplayable");
}

// ============================================================================
// 15. P0-5 Extended: Full HTTP routing, zero-request backup mock & source conflict
// ============================================================================

#[tokio::test]
async fn phase3_provider_isolation_full_routing_and_zero_fallback_requests() {
    let legacy_hits = Arc::new(AtomicUsize::new(0));
    let backup_hits = Arc::new(AtomicUsize::new(0));
    let l_hits = legacy_hits.clone();
    let b_hits = backup_hits.clone();

    let legacy_mock = Router::new().fallback(move |_req: Request| {
        let hits = l_hits.clone();
        async move {
            hits.fetch_add(1, Ordering::SeqCst);
            Json(json!({"type": "message", "id": "m_leg", "role": "assistant", "model": "other", "content": [{"type": "text", "text": "LEGACY_HIT"}], "stop_reason": "end_turn", "usage": {"input_tokens": 1, "output_tokens": 1}}))
        }
    });
    let backup_mock = Router::new().fallback(move |_req: Request| {
        let hits = b_hits.clone();
        async move {
            hits.fetch_add(1, Ordering::SeqCst);
            Json(json!({
                "id": "resp_bak",
                "status": "completed",
                "model": "gpt-6.3-astra",
                "output": [{"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "BACKUP_OK"}]}]
            }))
        }
    });
    let (legacy_addr, legacy_task) = p3_start_router(legacy_mock).await;
    let (backup_addr, backup_task) = p3_start_router(backup_mock).await;

    let temp = env::temp_dir().join(format!("p3-full-routing-{}", Uuid::new_v4()));
    let providers = temp.join("providers");
    let settings = temp.join("settings");
    fs::create_dir_all(&providers).unwrap();
    fs::create_dir_all(&settings).unwrap();
    let state_path = temp.join("bridge-state.json");
    let listen: SocketAddr = "127.0.0.1:18787".parse().unwrap();
    let tok = "p3-routing-token-123456789012345678901234";

    // Write valid backup native profile + legacy same-name profile + disabled native active profile
    fs::write(
        providers.join("backup.json"),
        json!({
            "protocol": "openai-responses",
            "model": "gpt-6.3-astra",
            "base_url": format!("http://{backup_addr}/v1"),
            "api_key": "sk-backup-never-persist-this"
        })
        .to_string(),
    )
    .unwrap();
    fs::write(
        providers.join("settings - work.json"),
        json!({
            "enabled": false,
            "protocol": "openai-responses",
            "model": "intended",
            "base_url": "https://intended.test/v1",
            "api_key": "sk-intended"
        })
        .to_string(),
    )
    .unwrap();
    fs::write(
        settings.join("Settings - Work.json"),
        json!({
            "env": {
                "ANTHROPIC_BASE_URL": format!("http://{legacy_addr}"),
                "ANTHROPIC_MODEL": "other",
                "ANTHROPIC_API_KEY": "sk-legacy"
            }
        })
        .to_string(),
    )
    .unwrap();
    fs::write(
        &state_path,
        json!({"active_profile": "settings - work.json"}).to_string(),
    )
    .unwrap();

    let mut loaded = load_profiles_report(&providers, &settings, listen, None, true).unwrap();
    let restore = restore_profile_settings_full(
        &mut loaded.profiles,
        &loaded.failures,
        &loaded.skipped_native,
        &state_path,
    );
    assert!(restore.active_file.is_empty());
    assert_eq!(
        restore.active_issue.as_ref().unwrap().code,
        "active_profile_disabled"
    );

    let (shutdown_tx, _) = tokio::sync::watch::channel(false);
    let state = Arc::new(AppState {
        openai_continuations: Default::default(),
        openai_diagnostics: Default::default(),
        gemini_continuations: Default::default(),
        routing: RwLock::new(ProviderRoutingState {
            profiles: loaded.profiles,
            active_file: restore.active_file,
            active_issue: restore.active_issue,
            failed_profiles: loaded.failures,
            skipped_native_profiles: loaded.skipped_native,
        }),
        shutdown_tx,
        local_auth_token: tok.into(),
        fallback_api_key: None,
        settings_dir: settings.clone(),
        providers_dir: providers.clone(),
        bridge_state_path: state_path.clone(),
        listen,
        gemini_proxy: None,
        admin_state_lock: Default::default(),
        deep_probe_in_flight: Default::default(),
    });
    let (bridge_addr, bridge_task) = p3_start_router(native_router(state.clone())).await;
    let base = format!("http://{bridge_addr}");
    let client = Client::builder().no_proxy().build().unwrap();

    // 1. /health and /admin/status report unroutable reason; /v1/messages returns 503; ZERO upstream hits!
    let health: Value = client
        .get(format!("{base}/health"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(health["routing_ready"], false);
    assert_eq!(health["routing_issue_code"], "active_profile_disabled");

    let status: Value = client
        .get(format!("{base}/admin/status"))
        .bearer_auth(tok)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        status["active_profile_issue"]["code"],
        "active_profile_disabled"
    );

    let msg_res = client
        .post(format!("{base}/v1/messages"))
        .header("x-api-key", tok)
        .json(&json!({"model": "claude", "max_tokens": 32, "messages": [{"role": "user", "content": "hi"}]}))
        .send()
        .await
        .unwrap();
    assert_eq!(msg_res.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        legacy_hits.load(Ordering::SeqCst),
        0,
        "legacy upstream MUST receive ZERO requests"
    );
    assert_eq!(
        backup_hits.load(Ordering::SeqCst),
        0,
        "backup upstream MUST receive ZERO requests"
    );

    // 2. Deleted native profile with persisted active_profile_source="native" MUST NOT be hijacked by legacy!
    fs::remove_file(providers.join("settings - work.json")).unwrap();
    fs::write(
        &state_path,
        json!({"active_profile": "settings - work.json", "active_profile_source": "native"})
            .to_string(),
    )
    .unwrap();
    let reload_res = client
        .post(format!("{base}/admin/reload-profiles"))
        .bearer_auth(tok)
        .send()
        .await
        .unwrap();
    assert_eq!(reload_res.status(), StatusCode::OK);
    let reload_body: Value = reload_res.json().await.unwrap();
    assert_eq!(
        reload_body["active_profile_issue"]["code"],
        "active_profile_source_conflict"
    );
    let msg_res2 = client
        .post(format!("{base}/v1/messages"))
        .header("x-api-key", tok)
        .json(&json!({"model": "claude", "max_tokens": 32, "messages": [{"role": "user", "content": "hi"}]}))
        .send()
        .await
        .unwrap();
    assert_eq!(msg_res2.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        legacy_hits.load(Ordering::SeqCst),
        0,
        "legacy upstream MUST receive ZERO requests on source conflict"
    );
    assert_eq!(backup_hits.load(Ordering::SeqCst), 0);

    // 3. Explicit user selection recovers cleanly and persists active_profile_source without any API key!
    let sel = client
        .post(format!("{base}/admin/active-profile"))
        .bearer_auth(tok)
        .json(&json!({"file": "backup.json"}))
        .send()
        .await
        .unwrap();
    assert_eq!(sel.status(), StatusCode::OK);
    let persisted_text = fs::read_to_string(&state_path).unwrap();
    assert!(!persisted_text.contains("sk-backup-never-persist-this"));
    let persisted_json: Value = serde_json::from_str(&persisted_text).unwrap();
    assert_eq!(persisted_json["active_profile"], "backup.json");
    assert_eq!(persisted_json["active_profile_source"], "native");

    let msg_ok = client
        .post(format!("{base}/v1/messages"))
        .header("x-api-key", tok)
        .json(&json!({"model": "claude", "max_tokens": 32, "messages": [{"role": "user", "content": "hi"}]}))
        .send()
        .await
        .unwrap();
    assert_eq!(msg_ok.status(), StatusCode::OK);
    assert_eq!(backup_hits.load(Ordering::SeqCst), 1);
    assert_eq!(legacy_hits.load(Ordering::SeqCst), 0);

    bridge_task.abort();
    legacy_task.abort();
    backup_task.abort();
    let _ = fs::remove_dir_all(&temp);
}

// ============================================================================
// 16. P1-1 & P1-2 Extended: Challenge negatives, model_match tightening & Chat unreported
// ============================================================================

#[tokio::test]
async fn phase3_probe_challenge_negatives_and_model_match_classification() {
    // 1. Strict challenge matching negatives
    let expected = "READY_ABCD1234";
    for bad in [
        "NOT READY",
        "NOT READY_ABCD1234",
        "ALREADY",
        "ALREADY_ABCD1234",
        "NOT_STREAM_OK",
        "STREAM_OK_BUT_FAILED",
        "I never received pong.",
        "unrelated",
        "",
        "   \t\r\n  ",
        "READY_00000000",
        "STREAM_OK_ABCD1234",
        "Here is READY_ABCD1234",
    ] {
        assert!(
            !matches_exact_probe_challenge(bad, expected),
            "'{bad}' MUST NOT match '{expected}'"
        );
    }
    for ok in [
        "READY_ABCD1234",
        "  ready_abcd1234  ",
        "`READY_ABCD1234`",
        "\"READY_ABCD1234\"",
        "READY_ABCD1234.",
    ] {
        assert!(
            matches_exact_probe_challenge(ok, expected),
            "'{ok}' should match '{expected}'"
        );
    }

    // 2. Tightened classify_model_match
    assert_eq!(
        classify_model_match("gpt-6.3-astra", Some("gpt-6.3-astra")),
        "exact"
    );
    assert_eq!(
        classify_model_match("gpt-6.3-astra", Some("gpt-6.3-astra-2026-12-01")),
        "snapshot_or_alias"
    );
    assert_eq!(
        classify_model_match("gpt-6.3-astra", Some("openai/gpt-6.3-astra")),
        "snapshot_or_alias"
    );
    assert_eq!(
        classify_model_match("gpt-6.3-astra", Some("openai/gpt-6.3-astra-2026-12-01")),
        "snapshot_or_alias"
    );
    assert_eq!(
        classify_model_match("gpt-6.3-astra-2026-12-01", Some("gpt-6.3-astra")),
        "snapshot_or_alias"
    );
    assert_eq!(
        classify_model_match("gpt-6.3-astra", Some("gpt-6.3-astra-latest")),
        "snapshot_or_alias"
    );
    assert_eq!(
        classify_model_match("gpt-4o", Some("gpt-4o-mini")),
        "unexpected_substitution"
    );
    assert_eq!(
        classify_model_match("gpt-5", Some("gpt-5-nano")),
        "unexpected_substitution"
    );
    assert_eq!(
        classify_model_match("gpt-5", Some("gpt-5-mini")),
        "unexpected_substitution"
    );
    assert_eq!(
        classify_model_match("gpt-6.3-astra", Some("gpt-6.3-astra-mini")),
        "unexpected_substitution"
    );
    assert_eq!(
        classify_model_match("gpt-6.3-astra", Some("gpt-6.3-astra-lite")),
        "unexpected_substitution"
    );
    assert_eq!(classify_model_match("gpt-6.3-astra", None), "unreported");
    assert_eq!(
        classify_model_match("gpt-6.3-astra", Some("   ")),
        "unreported"
    );

    // 3. Verify Chat probe with unreported model + verify turn 2 user message NEVER contains tool_result challenge!
    let saw_leaked_tool_challenge = Arc::new(AtomicUsize::new(0));
    let leak_clone = saw_leaked_tool_challenge.clone();
    let upstream = Router::new().fallback(move |req: Request| {
        let leak_flag = leak_clone.clone();
        async move {
            let bytes = axum::body::to_bytes(req.into_body(), 1024 * 1024)
                .await
                .unwrap();
            let body: Value = serde_json::from_slice(&bytes).unwrap();
            let challenge = extract_challenge_token(&body);
            if body["stream"] == true {
                let reply = challenge.unwrap_or_default();
                let sse = format!(
                    "data: {}\n\ndata: [DONE]\n\n",
                    json!({"choices": [{"delta": {"content": reply}, "finish_reason": "stop"}]})
                );
                return ([("content-type", "text/event-stream")], sse).into_response();
            }
            if body.pointer("/response_format/type") == Some(&json!("json_schema")) {
                return Json(json!({
                    "choices": [{"message": {"role": "assistant", "content": "{\"ok\":true}"}, "finish_reason": "stop"}]
                }))
                .into_response();
            }
            if body.get("tools").is_some() {
                let msgs = body["messages"].as_array().unwrap();
                if let Some(tool_msg) = msgs.iter().find(|m| m["role"] == "tool") {
                    let tool_secret = tool_msg["content"].as_str().unwrap();
                    // Verify no plain user message contains the tool_result challenge!
                    if msgs.iter().any(|m| {
                        m["role"] == "user" && m["content"].to_string().contains(tool_secret)
                    }) {
                        leak_flag.fetch_add(1, Ordering::SeqCst);
                    }
                    return Json(json!({
                        "choices": [{"message": {"role": "assistant", "content": tool_secret}, "finish_reason": "stop"}]
                    }))
                    .into_response();
                }
                let arg_val = challenge.unwrap_or_default();
                let args = json!({"value": arg_val}).to_string();
                return Json(json!({
                    "choices": [{"message": {"role": "assistant", "tool_calls": [{"id": "tc1", "type": "function", "function": {"name": "echo_probe", "arguments": args}}]}, "finish_reason": "tool_calls"}]
                }))
                .into_response();
            }
            let reply = challenge.unwrap_or_default();
            Json(json!({
                "choices": [{"message": {"role": "assistant", "content": reply}, "finish_reason": "stop"}]
            }))
            .into_response()
        }
    });
    let (addr, task) = p3_start_router(upstream).await;
    let mut p = p3_make_profile(
        "chat-unrep.json",
        json!({
            "protocol": "openai-chat",
            "model": "gpt-6.3-astra",
            "reasoning_effort": "low",
            "base_url": format!("http://{addr}/v1"),
            "api_key": "k"
        }),
    );
    p.client = Client::builder().no_proxy().build().unwrap();
    let state = p3_build_state(
        vec![p.clone()],
        "chat-unrep.json",
        None,
        Vec::new(),
        "tok-12345678901234567890123456789012",
        PathBuf::new(),
        PathBuf::new(),
        PathBuf::new(),
    );
    let report = run_deep_compatibility_probe(&p, &state).await;
    task.abort();

    assert_eq!(
        saw_leaked_tool_challenge.load(Ordering::SeqCst),
        0,
        "Turn 2 user text MUST NOT contain the tool_result challenge"
    );
    assert_eq!(
        report["status"], "unverified",
        "Chat unreported model: {report}"
    );
    assert_eq!(report["model_match"], "unreported");
    assert_eq!(report["model_verification_status"], "unverified");
    assert_eq!(report["summary"]["unverified"], 6);
    assert_eq!(report["summary"]["skipped"], 2);
    assert_eq!(report["summary"]["failed"], 0);
}

// ============================================================================
// 17. P1-3 Extended: Truncated text edge cases
// ============================================================================

#[tokio::test]
async fn phase3_truncated_text_edge_cases() {
    // 1. Multiple messages, multiple content_index, Chinese + emoji, identical text (no dup) + complete tool dropped!
    let mut tr = ResponsesStreamTranslator::new("gpt-6.3-astra".into());
    let mut evs = tr.start_events().unwrap();
    evs.extend(tr.process_frame(&p3_sse_frame(json!({"type": "response.output_text.delta", "output_index": 0, "content_index": 0, "delta": "你好"}))).unwrap());
    evs.extend(tr.process_frame(&p3_sse_frame(json!({"type": "response.output_text.delta", "output_index": 0, "content_index": 1, "delta": "Exact"}))).unwrap());
    evs.extend(tr.process_frame(&p3_sse_frame(json!({"type": "response.output_item.done", "output_index": 2, "item": {"type": "function_call", "id": "fc1", "call_id": "c1", "name": "write", "arguments": "{}", "status": "completed"}}))).unwrap());
    evs.extend(
        tr.process_frame(&p3_sse_frame(json!({
            "type": "response.incomplete",
            "response": {
                "status": "incomplete",
                "incomplete_details": {"reason": "max_output_tokens"},
                "output": [
                    {
                        "type": "message",
                        "role": "assistant",
                        "content": [
                            {"type": "output_text", "text": "你好世界🚀"},
                            {"type": "output_text", "text": "Exact"}
                        ]
                    },
                    {
                        "type": "message",
                        "role": "assistant",
                        "content": [{"type": "output_text", "text": "Second block"}]
                    },
                    {
                        "type": "function_call",
                        "id": "fc1",
                        "call_id": "c1",
                        "name": "write",
                        "arguments": "{}",
                        "status": "completed"
                    }
                ]
            }
        })))
        .unwrap(),
    );
    let vals = sse_values(evs).await;
    let txt: String = vals
        .iter()
        .filter_map(|v| v.pointer("/delta/text").and_then(Value::as_str))
        .collect();
    assert_eq!(txt, "你好Exact世界🚀Second block");
    assert_eq!(tr.tool_call_count, 0);
    assert!(!vals
        .iter()
        .any(|v| v.pointer("/content_block/type") == Some(&json!("tool_use"))));
    assert!(vals
        .iter()
        .any(|v| v.pointer("/delta/stop_reason") == Some(&json!("max_tokens"))));

    // 2. Closed text block receiving new suffix in response.incomplete -> rejected (no illegal delta on closed block!)
    let mut tr_closed = ResponsesStreamTranslator::new("gpt-6.3-astra".into());
    tr_closed.process_frame(&p3_sse_frame(json!({"type": "response.output_text.delta", "output_index": 0, "content_index": 0, "delta": "Hello"}))).unwrap();
    tr_closed.process_frame(&p3_sse_frame(json!({"type": "response.output_text.done", "output_index": 0, "content_index": 0, "text": "Hello"}))).unwrap();
    assert!(
        tr_closed
            .process_frame(&p3_sse_frame(json!({
                "type": "response.incomplete",
                "response": {
                    "status": "incomplete",
                    "incomplete_details": {"reason": "max_output_tokens"},
                    "output": [{"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "Hello extra"}]}]
                }
            })))
            .is_err(),
        "MUST NOT emit delta into an already-closed block"
    );

    // 3. Shorter or conflicting final text in response.incomplete -> rejected!
    for bad_final in ["Hel", "Goodbye"] {
        let mut tr_bad = ResponsesStreamTranslator::new("gpt-6.3-astra".into());
        tr_bad.process_frame(&p3_sse_frame(json!({"type": "response.output_text.delta", "output_index": 0, "content_index": 0, "delta": "Hello"}))).unwrap();
        assert!(
            tr_bad
                .process_frame(&p3_sse_frame(json!({
                    "type": "response.incomplete",
                    "response": {
                        "status": "incomplete",
                        "incomplete_details": {"reason": "max_output_tokens"},
                        "output": [{"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": bad_final}]}]
                    }
                })))
                .is_err(),
            "conflicting/shorter truncated text '{bad_final}' MUST fail"
        );
    }
}

// ============================================================================
// 18. P1-4 Extended: Full Mock HTTP -> SSE -> Decoder -> Translator -> PendingToolEmitter -> Reassembly
// ============================================================================

#[tokio::test]
async fn phase3_e2e_sse_decoder_and_tool_arg_boundaries() {
    let run_responses_http_sse = |raw_sse_bytes: Vec<u8>, chunk_size: usize| async move {
        let upstream = Router::new().fallback(move |_req: Request| {
            let data = raw_sse_bytes.clone();
            async move {
                let chunks: Vec<Vec<u8>> = data.chunks(chunk_size).map(|c| c.to_vec()).collect();
                let s = stream::iter(
                    chunks
                        .into_iter()
                        .map(|c| Ok::<_, std::io::Error>(axum::body::Bytes::from(c))),
                );
                (
                    [("content-type", "text/event-stream")],
                    Body::from_stream(s),
                )
                    .into_response()
            }
        });
        let (addr, task) = p3_start_router(upstream).await;
        let mut p = p3_make_profile(
            "sse-e2e.json",
            json!({
                "protocol": "openai-responses",
                "model": "gpt-6.3-astra",
                "base_url": format!("http://{addr}/v1"),
                "api_key": "k"
            }),
        );
        p.client = Client::builder().no_proxy().build().unwrap();
        let req = json!({
            "model": "claude",
            "max_tokens": 512,
            "stream": true,
            "tools": [{"name": "write", "input_schema": {"type": "object", "properties": {}}}],
            "messages": [{"role": "user", "content": "write"}]
        });
        let resp = handle_create_message(
            &p,
            "k",
            &req,
            None,
            None,
            Default::default(),
            Default::default(),
        )
        .await;
        let bytes = axum::body::to_bytes(resp.into_body(), 32 * 1024 * 1024)
            .await
            .unwrap();
        task.abort();
        let mut dec = SseFrameDecoder::default();
        let mut frames = dec.push_bytes(&bytes).unwrap();
        frames.extend(dec.finish().unwrap());
        frames
            .into_iter()
            .filter_map(|f| serde_json::from_str::<Value>(f.data.trim()).ok())
            .collect::<Vec<_>>()
    };

    // 1. Sizes: 16 KiB, 64 KiB, 256 KiB, 1 MiB, plus heavy quotes/backslashes/Chinese/emoji split across 13-byte UTF-8-breaking chunks!
    for size in [16 * 1024usize, 64 * 1024, 256 * 1024, 1024 * 1024] {
        let pattern = "中文\"\\🚀\n";
        let mut body = String::with_capacity(size);
        while body.len() + pattern.len() <= size {
            body.push_str(pattern);
        }
        let args = json!({"content": body}).to_string();
        let ev1 = json!({
            "type": "response.output_item.added", "output_index": 0,
            "item": {"type": "function_call", "id": "fc1", "call_id": "c1", "name": "write", "arguments": ""}
        });
        let ev2 = json!({
            "type": "response.function_call_arguments.delta", "output_index": 0, "delta": args
        });
        let ev3 = json!({
            "type": "response.completed",
            "response": {
                "status": "completed",
                "output": [{"type": "function_call", "id": "fc1", "call_id": "c1", "name": "write", "status": "completed", "arguments": args}]
            }
        });
        let wire = format!("data: {ev1}\n\ndata: {ev2}\n\ndata: {ev3}\n\n").into_bytes();
        let chunk_sz = if size <= 64 * 1024 { 13 } else { 16 * 1024 };
        let out_events = run_responses_http_sse(wire, chunk_sz).await;
        assert!(
            !out_events.iter().any(|v| v["type"] == "error"),
            "size={size} errored"
        );
        let reassembled: String = out_events
            .iter()
            .filter_map(|v| v.pointer("/delta/partial_json").and_then(Value::as_str))
            .collect();
        assert_eq!(reassembled, args, "size={size} exact byte reassembly");
        let parsed: Value = serde_json::from_str(&reassembled).unwrap();
        assert_eq!(parsed["content"].as_str().unwrap(), body);
    }

    // 2. Exact 8 MiB valid tool arguments over REAL Mock HTTP SSE -> reqwest -> SseFrameDecoder -> PendingToolEmitter -> Anthropic SSE -> exact reassembly!
    {
        let prefix = "{\"content\":\"";
        let suffix = "\"}";
        let fill_len = MAX_STREAMED_TOOL_ARGUMENT_BYTES - prefix.len() - suffix.len();
        let mut exact_8m = String::with_capacity(MAX_STREAMED_TOOL_ARGUMENT_BYTES);
        exact_8m.push_str(prefix);
        exact_8m.extend(std::iter::repeat_n('m', fill_len));
        exact_8m.push_str(suffix);
        assert_eq!(exact_8m.len(), MAX_STREAMED_TOOL_ARGUMENT_BYTES);
        let ev = json!({
            "type": "response.completed",
            "response": {
                "status": "completed",
                "output": [{"type": "function_call", "id": "fc8m", "call_id": "c8m", "name": "write", "status": "completed", "arguments": exact_8m}]
            }
        });
        let wire = format!("data: {ev}\n\n").into_bytes();
        let out_events = run_responses_http_sse(wire, 64 * 1024).await;
        assert!(
            !out_events.iter().any(|v| v["type"] == "error"),
            "exact 8 MiB tool over HTTP SSE MUST succeed"
        );
        let reassembled: String = out_events
            .iter()
            .filter_map(|v| v.pointer("/delta/partial_json").and_then(Value::as_str))
            .collect();
        assert_eq!(reassembled.len(), MAX_STREAMED_TOOL_ARGUMENT_BYTES);
        assert_eq!(reassembled, exact_8m);
        let parsed: Value = serde_json::from_str(&reassembled).unwrap();
        assert_eq!(parsed["content"].as_str().unwrap().len(), fill_len);
    }

    // 3. Exceeding 8 MiB single tool AND exceeding 16 MiB cumulative multi-tool over real HTTP SSE -> error event, no leaked args!
    {
        let over_args = format!(
            "{{\"secret\":\"{}\"}}",
            "Z".repeat(MAX_STREAMED_TOOL_ARGUMENT_BYTES + 128)
        );
        let ev = json!({
            "type": "response.completed",
            "response": {
                "status": "completed",
                "output": [{"type": "function_call", "id": "fc1", "call_id": "c1", "name": "write", "status": "completed", "arguments": over_args}]
            }
        });
        let wire = format!("data: {ev}\n\n").into_bytes();
        let out_events = run_responses_http_sse(wire, 32 * 1024).await;
        let err_ev = out_events
            .iter()
            .find(|v| v["type"] == "error")
            .expect("must emit error");
        assert!(!err_ev.to_string().contains("ZZZZZZZZ"));
        assert!(!out_events
            .iter()
            .any(|v| v.pointer("/content_block/type") == Some(&json!("tool_use"))));

        // Multi-tool cumulative overflow (3 x 6 MiB = 18 MiB > 16 MiB logical cap)
        let six_mb = format!("{{\"s\":\"{}\"}}", "Q".repeat(6 * 1024 * 1024));
        let mut multi_wire = String::new();
        for idx in 0..3usize {
            let done = json!({
                "type": "response.output_item.done",
                "output_index": idx,
                "item": {"type": "function_call", "id": format!("fcm{idx}"), "call_id": format!("cm{idx}"), "name": "write", "status": "completed", "arguments": six_mb}
            });
            multi_wire.push_str(&format!("data: {done}\n\n"));
        }
        multi_wire.push_str(
            "data: {\"type\":\"response.completed\",\"response\":{\"status\":\"completed\"}}\n\n",
        );
        let multi_events = run_responses_http_sse(multi_wire.into_bytes(), 64 * 1024).await;
        let multi_err = multi_events
            .iter()
            .find(|v| v["type"] == "error")
            .expect("must emit cumulative limit error");
        assert!(!multi_err.to_string().contains("QQQQQQQQ"));
        assert!(!multi_events
            .iter()
            .any(|v| v.pointer("/content_block/type") == Some(&json!("tool_use"))));
    }

    // 3. Chat SSE E2E over HTTP (64 KiB + Chinese/quotes/backslashes + 4 parallel tools)
    {
        let payload_str = "a\"\\中文🚀".repeat(4000);
        let args = json!({"text": payload_str}).to_string();
        let mut wire = String::new();
        for idx in 0..4usize {
            let chunk = json!({
                "choices": [{"delta": {"tool_calls": [{"index": idx, "id": format!("chat_{idx}"), "function": {"name": "write", "arguments": args}}]}}]
            });
            wire.push_str(&format!("data: {chunk}\n\n"));
        }
        wire.push_str("data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\ndata: [DONE]\n\n");
        let wire_bytes = wire.into_bytes();
        let upstream = Router::new().fallback(move |_req: Request| {
            let data = wire_bytes.clone();
            async move {
                let chunks: Vec<Vec<u8>> = data.chunks(17).map(|c| c.to_vec()).collect();
                let s = stream::iter(
                    chunks
                        .into_iter()
                        .map(|c| Ok::<_, std::io::Error>(axum::body::Bytes::from(c))),
                );
                (
                    [("content-type", "text/event-stream")],
                    Body::from_stream(s),
                )
                    .into_response()
            }
        });
        let (addr, task) = p3_start_router(upstream).await;
        let mut p = p3_make_profile(
            "chat-e2e.json",
            json!({
                "protocol": "openai-chat",
                "model": "gpt-6.3-astra",
                "base_url": format!("http://{addr}/v1"),
                "api_key": "k"
            }),
        );
        p.client = Client::builder().no_proxy().build().unwrap();
        let resp = handle_create_message(
            &p,
            "k",
            &json!({"model": "claude", "max_tokens": 256, "stream": true, "tools": [{"name": "write", "input_schema": {"type": "object"}}], "messages": [{"role": "user", "content": "hi"}]}),
            None,
            None,
            Default::default(),
            Default::default(),
        )
        .await;
        let bytes = axum::body::to_bytes(resp.into_body(), 16 * 1024 * 1024)
            .await
            .unwrap();
        task.abort();
        let mut dec = SseFrameDecoder::default();
        let mut frames = dec.push_bytes(&bytes).unwrap();
        frames.extend(dec.finish().unwrap());
        let events: Vec<Value> = frames
            .into_iter()
            .filter_map(|f| serde_json::from_str(f.data.trim()).ok())
            .collect();
        let tool_starts: Vec<&str> = events
            .iter()
            .filter(|v| v.pointer("/content_block/type") == Some(&json!("tool_use")))
            .filter_map(|v| v.pointer("/content_block/id").and_then(Value::as_str))
            .collect();
        assert_eq!(tool_starts, vec!["chat_0", "chat_1", "chat_2", "chat_3"]);
        for idx in 0..4u64 {
            let joined: String = events
                .iter()
                .filter(|v| v["index"] == idx)
                .filter_map(|v| v.pointer("/delta/partial_json").and_then(Value::as_str))
                .collect();
            assert_eq!(joined, args);
        }
    }
}

// ============================================================================
// 19. P1-5 Extended: Strict absolute deadlines, SSE heartbeats, skip-after-deadline, cancel & 409
// ============================================================================

#[tokio::test]
async fn phase3_deep_probe_strict_deadlines_and_cancellation() {
    // 1. SSE continuous heartbeats MUST NOT bypass per-check / overall deadline!
    {
        let upstream = Router::new().fallback(|req: Request| async move {
            let path = req.uri().path().to_string();
            let bytes = axum::body::to_bytes(req.into_body(), 1024 * 1024)
                .await
                .unwrap();
            let body: Value = serde_json::from_slice(&bytes).unwrap();
            if path.ends_with("/input_tokens") {
                return Json(json!({"input_tokens": 10})).into_response();
            }
            if body["stream"] == true {
                // Infinite SSE comment heartbeats every 15ms (never sends message_stop)!
                let s = stream::unfold((), |_| async move {
                    tokio::time::sleep(Duration::from_millis(15)).await;
                    Some((
                        Ok::<_, std::io::Error>(axum::body::Bytes::from_static(b": keep-alive\n\n")),
                        (),
                    ))
                });
                return ([("content-type", "text/event-stream")], Body::from_stream(s))
                    .into_response();
            }
            let challenge = extract_challenge_token(&body).unwrap_or_else(|| "READY".into());
            if body.pointer("/text/format/type") == Some(&json!("json_schema")) {
                return Json(json!({
                    "status": "completed", "model": "gpt-6.3-astra",
                    "output": [{"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "{\"ok\":true}"}]}]
                })).into_response();
            }
            if body.get("tools").is_some() {
                let has_out = body["input"].as_array().unwrap().iter().any(|x| x["type"] == "function_call_output");
                if !has_out {
                    return Json(json!({
                        "status": "completed", "model": "gpt-6.3-astra",
                        "output": [{"type": "function_call", "id": "fc1", "call_id": "c1", "name": "echo_probe", "status": "completed", "arguments": json!({"value": challenge}).to_string()}]
                    })).into_response();
                }
            }
            Json(json!({
                "status": "completed", "model": "gpt-6.3-astra",
                "output": [{"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": challenge}]}]
            }))
            .into_response()
        });
        let (addr, task) = p3_start_router(upstream).await;
        let mut p = p3_make_profile(
            "hb.json",
            json!({"protocol": "openai-responses", "model": "gpt-6.3-astra", "base_url": format!("http://{addr}/v1"), "api_key": "k"}),
        );
        p.client = Client::builder().no_proxy().build().unwrap();
        let state = p3_build_state(
            vec![p.clone()],
            "hb.json",
            None,
            Vec::new(),
            "tok-12345678901234567890123456789012",
            PathBuf::new(),
            PathBuf::new(),
            PathBuf::new(),
        );
        let timeouts = DeepProbeTimeouts {
            base_check: Duration::from_millis(120),
            high_effort_check: Duration::from_millis(120),
            count_tokens: Duration::from_millis(120),
            total_standard: Duration::from_millis(700),
            total_deep_effort: Duration::from_millis(700),
        };
        let started = Instant::now();
        let report = run_deep_compatibility_probe_with_timeouts(&p, &state, timeouts).await;
        let elapsed = started.elapsed();
        task.abort();

        assert!(
            elapsed < Duration::from_millis(1200),
            "SSE heartbeat probe took too long: {elapsed:?}"
        );
        let sse_chk = report["checks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["check"] == "messages_sse")
            .unwrap();
        assert_eq!(
            sse_chk["status"], "timeout",
            "SSE heartbeat hang MUST be marked timeout: {sse_chk}"
        );
        assert_eq!(report["summary"]["timeout"], 1);
    }

    // 2. Multiple slow checks hit OVERALL deadline -> earlier passes preserved, hitting check = timeout,
    //    unexecuted remaining checks = skipped, and ZERO upstream requests created after deadline!
    {
        let req_count = Arc::new(AtomicUsize::new(0));
        let rc = req_count.clone();
        let upstream = Router::new().fallback(move |req: Request| {
            let rc = rc.clone();
            async move {
                let n = rc.fetch_add(1, Ordering::SeqCst);
                let bytes = axum::body::to_bytes(req.into_body(), 1024 * 1024)
                    .await
                    .unwrap();
                let body: Value = serde_json::from_slice(&bytes).unwrap();
                let challenge = extract_challenge_token(&body).unwrap_or_else(|| "READY".into());
                // Check 1 fast (50ms), Check 2 slow headers (400ms -> hits overall 180ms deadline!)
                if n == 0 {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    return Json(json!({
                        "status": "completed", "model": "gpt-6.3-astra",
                        "output": [{"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": challenge}]}]
                    })).into_response();
                }
                tokio::time::sleep(Duration::from_millis(400)).await;
                Json(json!({
                    "status": "completed", "model": "gpt-6.3-astra",
                    "output": [{"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": challenge}]}]
                }))
                .into_response()
            }
        });
        let (addr, task) = p3_start_router(upstream).await;
        let mut p = p3_make_profile(
            "cum.json",
            json!({"protocol": "openai-responses", "model": "gpt-6.3-astra", "base_url": format!("http://{addr}/v1"), "api_key": "k"}),
        );
        p.client = Client::builder().no_proxy().build().unwrap();
        let state = p3_build_state(
            vec![p.clone()],
            "cum.json",
            None,
            Vec::new(),
            "tok-12345678901234567890123456789012",
            PathBuf::new(),
            PathBuf::new(),
            PathBuf::new(),
        );
        let timeouts = DeepProbeTimeouts {
            base_check: Duration::from_millis(500),
            high_effort_check: Duration::from_millis(500),
            count_tokens: Duration::from_millis(500),
            total_standard: Duration::from_millis(180),
            total_deep_effort: Duration::from_millis(180),
        };
        let started = Instant::now();
        let report = run_deep_compatibility_probe_with_timeouts(&p, &state, timeouts).await;
        let elapsed = started.elapsed();
        task.abort();

        assert!(
            elapsed < Duration::from_millis(450),
            "overall deadline MUST bound total duration, got {elapsed:?}"
        );
        assert_eq!(
            req_count.load(Ordering::SeqCst),
            2,
            "MUST NOT create new upstream requests after overall deadline expired"
        );
        let checks = report["checks"].as_array().unwrap();
        assert_eq!(
            checks[0]["status"], "passed",
            "completed check 1 MUST be preserved"
        );
        assert_eq!(
            checks[1]["status"], "timeout",
            "in-flight check 2 MUST be marked timeout"
        );
        for rem in &checks[2..] {
            assert_eq!(
                rem["status"], "skipped",
                "unexecuted check {} after overall deadline MUST be marked skipped",
                rem["check"]
            );
        }
        assert_eq!(report["status"], "error");
        assert_eq!(report["error"]["stage"], "timeout");
    }

    // 3. Client cancellation releases DeepProbeGuard so a subsequent probe succeeds cleanly!
    {
        let upstream = Router::new().fallback(|req: Request| async move {
            let bytes = axum::body::to_bytes(req.into_body(), 1024 * 1024)
                .await
                .unwrap();
            let body: Value = serde_json::from_slice(&bytes).unwrap();
            let challenge = extract_challenge_token(&body).unwrap_or_else(|| "READY".into());
            tokio::time::sleep(Duration::from_millis(250)).await;
            Json(json!({
                "status": "completed", "model": "gpt-6.3-astra",
                "output": [{"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": challenge}]}]
            }))
            .into_response()
        });
        let (addr, up_task) = p3_start_router(upstream).await;
        let mut p = p3_make_profile(
            "cancel-probe.json",
            json!({"protocol": "openai-responses", "model": "gpt-6.3-astra", "base_url": format!("http://{addr}/v1"), "api_key": "k"}),
        );
        p.client = Client::builder().no_proxy().build().unwrap();
        let tok = "p3-cancel-guard-token-123456789012345678";
        let state = p3_build_state(
            vec![p],
            "cancel-probe.json",
            None,
            Vec::new(),
            tok,
            PathBuf::new(),
            PathBuf::new(),
            PathBuf::new(),
        );
        let (b_addr, b_task) = p3_start_router(native_router(state.clone())).await;
        let url = format!("http://{b_addr}/admin/profiles/deep-test");
        let client = Client::builder().no_proxy().build().unwrap();
        let body = json!({"file": "cancel-probe.json", "confirm_billable": true});

        // Start probe with tiny client timeout so client cancels mid-flight
        let _ = client
            .post(&url)
            .bearer_auth(tok)
            .timeout(Duration::from_millis(60))
            .json(&body)
            .send()
            .await;
        // Wait briefly for Axum connection drop to run DeepProbeGuard::drop
        tokio::time::sleep(Duration::from_millis(80)).await;
        assert!(
            state.deep_probe_in_flight.lock().unwrap().is_empty(),
            "DeepProbeGuard MUST be released after client cancellation"
        );
        b_task.abort();
        up_task.abort();
    }
}

// ============================================================================
// 20. Adjacent Risks 1-3: sequence_number conflict, SSE cancel diag, per-check diag isolation
// ============================================================================

#[tokio::test]
async fn phase3_adjacent_risks_seq_dedup_cancel_diag_and_per_check_diag() {
    // 1. sequence_number: identical duplicate ignored, DIFFERENT payload with same sequence_number rejected!
    {
        let mut tr = ResponsesStreamTranslator::new("gpt-6.3-astra".into());
        let d1 = json!({
            "type": "response.output_item.done",
            "sequence_number": 5,
            "output_index": 0,
            "item": {"type": "function_call", "id": "fc1", "call_id": "c1", "name": "write", "arguments": "{}", "status": "completed"}
        });
        tr.process_frame(&p3_sse_frame(d1.clone())).unwrap();
        assert!(tr.process_frame(&p3_sse_frame(d1)).unwrap().is_empty());
        // Conflicting terminal event reusing sequence_number=5 MUST NOT be silently ignored!
        let conflicting_completed = json!({
            "type": "response.completed",
            "sequence_number": 5,
            "response": {
                "status": "completed",
                "output": [{"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "No."}]}]
            }
        });
        assert!(
            tr.process_frame(&p3_sse_frame(conflicting_completed))
                .is_err(),
            "Conflicting payload reusing sequence_number MUST fail"
        );
    }

    // 2. Client cancels SSE BEFORE message_stop (while PendingToolEmitter still has chunks) -> diagnostic records cancelled!
    {
        let diag_store: Arc<RwLock<OpenAiDiagnosticsStore>> = Default::default();
        let big_args = json!({"code": "X".repeat(80 * 1024)}).to_string();
        let wire = format!(
            "data: {}\n\n",
            json!({
                "type": "response.completed",
                "response": {
                    "status": "completed",
                    "output": [{"type": "function_call", "id": "fc1", "call_id": "c1", "name": "write", "status": "completed", "arguments": big_args}]
                }
            })
        );
        let upstream_bytes =
            stream::iter(vec![Ok::<_, std::io::Error>(axum::body::Bytes::from(wire))]);
        let tr = ResponsesStreamTranslator::new("gpt-6.3-astra".into());
        let initial = tr.start_events().unwrap();
        let diag_ctx = StreamDiagnosticContext {
            store: diag_store.clone(),
            started: Instant::now(),
            profile_file: "cancel.json".into(),
            configured_model: "gpt-6.3-astra".into(),
            effective_effort: "low".into(),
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
        let mut sse = Box::pin(build_anthropic_sse_stream_from_bytes(
            upstream_bytes,
            Duration::from_secs(10),
            Duration::from_secs(15),
            initial,
            StreamTranslator::Responses(Box::new(tr)),
            diag_ctx,
        ));
        // Read only message_start + content_block_start + first partial_json chunk, then DROP before message_stop!
        assert!(sse.next().await.is_some());
        assert!(sse.next().await.is_some());
        assert!(sse.next().await.is_some());
        drop(sse);
        let rec = diag_store
            .read()
            .unwrap()
            .recent
            .back()
            .cloned()
            .expect("diagnostic recorded on drop");
        assert_eq!(
            rec.error_category,
            Some("cancelled"),
            "client drop before message_stop MUST record cancelled, NOT success"
        );
    }

    // 3. Per-check isolated diagnostics: Check 1 reports model, Check 2 omits model -> Check 2 MUST see unreported (never Check 1's model)!
    {
        let upstream = Router::new().fallback(|req: Request| async move {
            let path = req.uri().path().to_string();
            let bytes = axum::body::to_bytes(req.into_body(), 1024 * 1024)
                .await
                .unwrap();
            let body: Value = serde_json::from_slice(&bytes).unwrap();
            if path.ends_with("/input_tokens") {
                return Json(json!({"input_tokens": 12})).into_response();
            }
            let challenge = extract_challenge_token(&body).unwrap_or_else(|| "READY".into());
            if body["stream"] == true {
                // Deliberately omit `model` on Check 2 SSE!
                let sse = format!(
                    "data: {}\n\ndata: {}\n\n",
                    json!({"type": "response.output_text.delta", "output_index": 0, "content_index": 0, "delta": challenge}),
                    json!({"type": "response.completed", "response": {"status": "completed"}})
                );
                return ([("content-type", "text/event-stream")], sse).into_response();
            }
            if body.pointer("/text/format/type") == Some(&json!("json_schema")) {
                return Json(json!({
                    "status": "completed", "model": "gpt-6.3-astra",
                    "output": [{"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "{\"ok\":true}"}]}]
                })).into_response();
            }
            if body.get("tools").is_some() {
                let has_out = body["input"].as_array().unwrap().iter().any(|x| x["type"] == "function_call_output");
                if !has_out {
                    return Json(json!({
                        "status": "completed", "model": "gpt-6.3-astra",
                        "output": [
                            {"type": "reasoning", "id": "rs1", "summary": [], "encrypted_content": "enc1"},
                            {"type": "function_call", "id": "fc1", "call_id": "c1", "name": "echo_probe", "status": "completed", "arguments": json!({"value": challenge}).to_string()}
                        ]
                    })).into_response();
                }
            }
            // Check 1 reports exact model!
            Json(json!({
                "status": "completed", "model": "gpt-6.3-astra",
                "output": [{"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": challenge}]}]
            }))
            .into_response()
        });
        let (addr, task) = p3_start_router(upstream).await;
        let mut p = p3_make_profile(
            "iso-diag.json",
            json!({"protocol": "openai-responses", "model": "gpt-6.3-astra", "base_url": format!("http://{addr}/v1"), "api_key": "k"}),
        );
        p.client = Client::builder().no_proxy().build().unwrap();
        let state = p3_build_state(
            vec![p.clone()],
            "iso-diag.json",
            None,
            Vec::new(),
            "tok-12345678901234567890123456789012",
            PathBuf::new(),
            PathBuf::new(),
            PathBuf::new(),
        );
        let report = run_deep_compatibility_probe(&p, &state).await;
        task.abort();

        let c1 = report["checks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["check"] == "messages_json")
            .unwrap();
        let c2 = report["checks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["check"] == "messages_sse")
            .unwrap();
        assert_eq!(c1["status"], "passed");
        assert_eq!(c1["detail"]["model_match"], "exact");
        assert_eq!(
            c2["status"], "unverified",
            "Check 2 MUST NOT reuse Check 1's reported model: {c2}"
        );
        assert_eq!(c2["detail"]["model_match"], "unreported");
        assert!(c2["detail"]["upstream_reported_model"].is_null());
        assert_eq!(report["status"], "unverified");
    }
}
