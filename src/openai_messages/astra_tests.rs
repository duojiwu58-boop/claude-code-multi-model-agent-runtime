//! Comprehensive GPT-6.3-Astra and OpenAI adapter regression tests (P0, P1, P2).
use super::*;
use crate::tests::sse_values;
use std::sync::atomic::{AtomicUsize, Ordering};

fn make_profile(config: Value) -> ProviderProfile {
    parse_profile(
        "astra.json".into(),
        config.as_object().unwrap(),
        "127.0.0.1:18787".parse().unwrap(),
        None,
    )
    .unwrap()
    .unwrap()
}

fn astra_profile(creation_protocol: &str) -> ProviderProfile {
    make_profile(json!({
        "protocol": creation_protocol,
        "model": "gpt-6.3-astra",
        "base_url": "https://example.test/v1",
        "api_key": "sk-test-secret-key-1234567890"
    }))
}

async fn start_router(router: Router) -> (SocketAddr, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    (addr, handle)
}

// ============================================================================
// P0: Active Provider Failover Protection
// ============================================================================

#[tokio::test]
async fn p0_failed_or_missing_active_profile_never_fails_over_and_recovers_on_explicit_selection() {
    let other_hits = Arc::new(AtomicUsize::new(0));
    let hits_clone = other_hits.clone();
    let other_upstream = Router::new().fallback(move |_req: Request| {
        let hits = hits_clone.clone();
        async move {
            hits.fetch_add(1, Ordering::SeqCst);
            Json(json!({
                "id": "msg_other",
                "type": "message",
                "role": "assistant",
                "model": "other-model",
                "content": [{"type": "text", "text": "from-other"}],
                "stop_reason": "end_turn",
                "usage": {"input_tokens": 1, "output_tokens": 1}
            }))
        }
    });
    let (other_addr, other_task) = start_router(other_upstream).await;

    let temp = env::temp_dir().join(format!("p0-failover-{}", Uuid::new_v4()));
    let providers = temp.join("providers");
    let settings = temp.join("settings");
    fs::create_dir_all(&providers).unwrap();
    fs::create_dir_all(&settings).unwrap();
    let state_path = temp.join("bridge-state.json");
    let listen: SocketAddr = "127.0.0.1:18787".parse().unwrap();

    // Another valid provider always present in directory.
    fs::write(
        providers.join("other.json"),
        json!({
            "protocol": "anthropic",
            "model": "claude-other",
            "base_url": format!("http://{other_addr}"),
            "api_key": "other-key"
        })
        .to_string(),
    )
    .unwrap();

    // Test every failure mode for the previously chosen active profile "openai.json".
    let cases: [(&str, Option<String>, &str); 5] = [
        (
            "missing_credential_env",
            Some(
                json!({
                    "protocol": "openai-responses",
                    "model": "gpt-6.3-astra",
                    "base_url": "https://api.openai.com/v1",
                    "api_key_env": "NON_EXISTENT_BRIDGE_TEST_KEY_999"
                })
                .to_string(),
            ),
            "active_profile_load_failed",
        ),
        (
            "corrupt_json",
            Some("{ not valid json".to_string()),
            "active_profile_load_failed",
        ),
        (
            "missing_model",
            Some(
                json!({
                    "protocol": "openai-responses",
                    "base_url": "https://api.openai.com/v1",
                    "api_key": "k"
                })
                .to_string(),
            ),
            "active_profile_load_failed",
        ),
        ("deleted_file", None, "active_profile_missing"),
        ("corrupt_state_file", None, "state_file_corrupted"),
    ];

    let client = Client::builder().no_proxy().build().unwrap();
    let token = "p0-test-local-token-12345678901234567890";

    for (label, openai_contents, expected_code) in cases {
        let openai_file = providers.join("openai.json");
        let _ = fs::remove_file(&openai_file);
        if let Some(contents) = openai_contents {
            fs::write(&openai_file, contents).unwrap();
        }
        if label == "corrupt_state_file" {
            fs::write(&state_path, "{ broken state json").unwrap();
        } else {
            fs::write(&state_path, json!({"active_profile": "openai.json"}).to_string()).unwrap();
        }

        let (mut profiles, failures) =
            load_profiles_detailed(&providers, &settings, listen, None, true).unwrap();
        assert_eq!(profiles.len(), 1, "{label}: other.json must still load");
        assert_eq!(profiles[0].file_name, "other.json", "{label}");

        let outcome = restore_profile_settings_checked(&mut profiles, &failures, &state_path);
        assert!(
            outcome.active_file.is_empty(),
            "{label}: MUST NOT silently fail over to other.json, got {}",
            outcome.active_file
        );
        let issue = outcome
            .active_issue
            .clone()
            .expect("must report active_profile_issue");
        assert_eq!(issue.code, expected_code, "{label}");

        // Startup listen persistence must NOT clobber corrupted state file.
        if label == "corrupt_state_file" {
            assert!(record_listen_in_state(&state_path, "127.0.0.1:18787").is_err());
            assert_eq!(
                fs::read_to_string(&state_path).unwrap(),
                "{ broken state json"
            );
        } else {
            // Persisted active_profile must NOT be overwritten on startup.
            let persisted: Value =
                serde_json::from_str(&fs::read_to_string(&state_path).unwrap()).unwrap();
            assert_eq!(persisted["active_profile"], "openai.json", "{label}");
        }

        let (shutdown_tx, _) = tokio::sync::watch::channel(false);
        let state = Arc::new(AppState {
            openai_continuations: Default::default(),
            openai_diagnostics: Default::default(),
            gemini_continuations: Default::default(),
            routing: RwLock::new(ProviderRoutingState {
                profiles,
                active_file: outcome.active_file,
                active_issue: outcome.active_issue,
                failed_profiles: failures,
                ..Default::default()
            }),
            shutdown_tx,
            local_auth_token: token.into(),
            fallback_api_key: None,
            settings_dir: settings.clone(),
            providers_dir: providers.clone(),
            bridge_state_path: state_path.clone(),
            listen,
            gemini_proxy: None,
            admin_state_lock: Default::default(),
            deep_probe_in_flight: Default::default(),
        });
        let (bridge_addr, bridge_task) = start_router(native_router(state.clone())).await;
        let base = format!("http://{bridge_addr}");

        // Messages request MUST return 503 and send ZERO requests to other.json!
        let msg_res = client
            .post(format!("{base}/v1/messages"))
            .header("x-api-key", token)
            .json(&json!({"model": "claude", "max_tokens": 16, "messages": [{"role": "user", "content": "sensitive source"}]}))
            .send()
            .await
            .unwrap();
        assert_eq!(msg_res.status(), StatusCode::SERVICE_UNAVAILABLE, "{label}");
        assert_eq!(
            other_hits.load(Ordering::SeqCst),
            0,
            "{label}: other.json MUST receive zero requests!"
        );

        // /admin/status exposes diagnostic active_profile_issue; /health stays minimal.
        let admin_st: Value = client
            .get(format!("{base}/admin/status"))
            .bearer_auth(token)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(admin_st["active_profile"].is_null(), "{label}");
        assert_eq!(admin_st["active_profile_issue"]["code"], expected_code, "{label}");

        let health_st: Value = client
            .get(format!("{base}/health"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(health_st["routing_ready"], false, "{label}");
        assert!(health_st.get("active_profile_issue").is_none(), "{label}");

        // Reload when active file is deleted must NOT auto-switch or overwrite saved active_profile.
        if label == "deleted_file" {
            let reload = client
                .post(format!("{base}/admin/reload-profiles"))
                .bearer_auth(token)
                .send()
                .await
                .unwrap();
            assert_eq!(reload.status(), StatusCode::OK);
            assert!(active_provider_profile(&state).is_none());
            let persisted: Value =
                serde_json::from_str(&fs::read_to_string(&state_path).unwrap()).unwrap();
            assert_eq!(persisted["active_profile"], "openai.json");
        }

        // Explicit user selection of other.json recovers service cleanly (even from corrupt state!).
        let select = client
            .post(format!("{base}/admin/active-profile"))
            .bearer_auth(token)
            .json(&json!({"file": "other.json"}))
            .send()
            .await
            .unwrap();
        assert_eq!(select.status(), StatusCode::OK, "{label}");
        let recovered = client
            .post(format!("{base}/v1/messages"))
            .header("x-api-key", token)
            .json(&json!({"model": "claude", "max_tokens": 16, "messages": [{"role": "user", "content": "ok"}]}))
            .send()
            .await
            .unwrap();
        assert_eq!(recovered.status(), StatusCode::OK, "{label}");
        assert_eq!(other_hits.swap(0, Ordering::SeqCst), 1, "{label}");

        bridge_task.abort();
    }

    // Fresh install (state file does not exist) selects first available valid profile.
    let _ = fs::remove_file(&state_path);
    let _ = fs::remove_file(providers.join("openai.json"));
    let (mut profiles, failures) =
        load_profiles_detailed(&providers, &settings, listen, None, true).unwrap();
    let fresh = restore_profile_settings_checked(&mut profiles, &failures, &state_path);
    assert_eq!(fresh.active_file, "other.json");
    assert!(fresh.active_issue.is_none());

    // All providers unavailable returns explicit no_profiles_available issue.
    let _ = fs::remove_file(providers.join("other.json"));
    let (mut empty_profiles, failures) =
        load_profiles_detailed(&providers, &settings, listen, None, true).unwrap();
    let none = restore_profile_settings_checked(&mut empty_profiles, &failures, &state_path);
    assert!(none.active_file.is_empty());
    assert_eq!(none.active_issue.unwrap().code, "no_profiles_available");

    other_task.abort();
    let _ = fs::remove_dir_all(&temp);
}

// ============================================================================
// P1: GPT-6.3-Astra Effort (`max`), Capabilities, Isolation & Downgrade Safety
// ============================================================================

#[test]
fn p1_astra_effort_capabilities_isolation_and_gemini_decoupling() {
    let mut astra_resp = astra_profile("openai-responses");
    assert_eq!(
        astra_resp.reasoning_effort_choices(),
        &["default", "low", "medium", "high", "xhigh", "max"]
    );
    let caps = astra_resp.openai_capabilities();
    assert_eq!(caps.context_window, Some(1_050_000));
    assert_eq!(caps.max_input_tokens, Some(922_000));
    assert_eq!(caps.max_output_tokens, Some(128_000));
    assert!(caps.supports_max_effort_responses);
    assert!(!caps.supports_max_effort_chat);
    assert!(!caps.supports_sampling_params);

    // Snapshot variant also recognized as Astra.
    let snap = make_profile(json!({
        "protocol": "openai-responses",
        "model": "gpt-6.3-astra-2026-12-01",
        "base_url": "https://example.test/v1",
        "api_key": "k"
    }));
    assert!(snap.reasoning_effort_choices().contains(&"max"));

    // Chat Completions caps Astra at xhigh (never allows max).
    let astra_chat = astra_profile("openai-chat");
    assert_eq!(
        astra_chat.reasoning_effort_choices(),
        &["default", "low", "medium", "high", "xhigh"]
    );
    assert!(!astra_chat.reasoning_effort_choices().contains(&"max"));

    // Older & third-party models must NOT expose max; o3 caps at high.
    for (model, expected) in [
        ("gpt-6.2-sol", &["default", "low", "medium", "high", "xhigh"][..]),
        ("gpt-5", &["default", "low", "medium", "high", "xhigh"][..]),
        ("o3", &["default", "low", "medium", "high"][..]),
        ("custom-third-party-model", &["default", "low", "medium", "high", "xhigh"][..]),
    ] {
        let p = make_profile(json!({
            "protocol": "openai-responses",
            "model": model,
            "base_url": "https://example.test/v1",
            "api_key": "k"
        }));
        assert_eq!(p.reasoning_effort_choices(), expected, "{model}");
    }

    // Profile-level reasoning_effort + "default" omits reasoning.effort from wire body.
    let req = json!({"model": "claude", "max_tokens": 128, "messages": [{"role": "user", "content": "hi"}]});
    astra_resp.reasoning_effort = Some("max".into());
    let wire_max = build_responses_request(&astra_resp, &req, false, false).unwrap();
    assert_eq!(wire_max["reasoning"]["effort"], "max");

    astra_resp.reasoning_effort = Some("default".into());
    let wire_def = build_responses_request(&astra_resp, &req, false, false).unwrap();
    assert!(wire_def.get("reasoning").is_none());

    // Static profile reasoning_effort works and is rejected if unsupported for model/transport.
    let with_static = make_profile(json!({
        "protocol": "openai-responses",
        "model": "gpt-6.3-astra",
        "reasoning_effort": "max",
        "base_url": "https://example.test/v1",
        "api_key": "k"
    }));
    assert_eq!(with_static.effective_openai_effort(), Some("max"));
    assert!(parse_profile(
        "bad-chat.json".into(),
        json!({
            "protocol": "openai-chat",
            "model": "gpt-6.3-astra",
            "reasoning_effort": "max",
            "base_url": "https://example.test/v1",
            "api_key": "k"
        })
        .as_object()
        .unwrap(),
        "127.0.0.1:18787".parse().unwrap(),
        None,
    )
    .is_err());

    // Downgrade protection & Gemini decoupling on state restoration.
    let temp = env::temp_dir().join(format!("p1-effort-restore-{}", Uuid::new_v4()));
    fs::create_dir_all(&temp).unwrap();
    let state_path = temp.join("bridge-state.json");
    fs::write(
        &state_path,
        json!({
            "active_profile": "astra.json",
            "gemini_thinking_level": "max",
            "openai_reasoning_efforts": {
                "astra.json": "max",
                "downgraded.json": "max",
                "isolated.json": "low"
            }
        })
        .to_string(),
    )
    .unwrap();

    let mut astra = make_profile(json!({
        "protocol": "openai-responses", "model": "gpt-6.3-astra",
        "base_url": "https://example.test/v1", "api_key": "k"
    }));
    astra.file_name = "astra.json".into();
    let mut downgraded = make_profile(json!({
        "protocol": "openai-responses", "model": "gpt-6.2-sol",
        "base_url": "https://example.test/v1", "api_key": "k"
    }));
    downgraded.file_name = "downgraded.json".into();
    let mut isolated = make_profile(json!({
        "protocol": "openai-responses", "model": "gpt-6.3-astra",
        "base_url": "https://example.test/v1", "api_key": "k"
    }));
    isolated.file_name = "isolated.json".into();
    let mut gemini = make_profile(json!({
        "protocol": "gemini-interactions", "model": "gemini-4-neon",
        "base_url": "https://generativelanguage.googleapis.com/v1beta", "api_key": "k"
    }));
    gemini.file_name = "gemini.json".into();

    let mut profiles = vec![astra, downgraded, isolated, gemini];
    let _ = restore_profile_settings_checked(&mut profiles, &[], &state_path);

    assert_eq!(profiles[0].effective_openai_effort(), Some("max"));
    assert_eq!(
        profiles[1].effective_openai_effort(),
        None,
        "downgraded gpt-6.2-sol must NOT restore unsupported 'max'"
    );
    assert_eq!(profiles[2].effective_openai_effort(), Some("low"));
    assert_eq!(
        profiles[3].reasoning_effort, None,
        "Gemini must NOT accept OpenAI 'max' from persisted gemini_thinking_level"
    );

    let _ = fs::remove_dir_all(&temp);
}

// ============================================================================
// P1: Identity Declaration Correction & System Boundary Fix
// ============================================================================

#[test]
fn p1_identity_declaration_preserves_tab_and_handles_claudeless_and_history_system() {
    let p = make_profile(json!({
        "protocol": "openai-responses",
        "model": "gpt-6.3-astra",
        "identity_override": true,
        "base_url": "https://example.test/v1",
        "api_key": "k"
    }));
    assert_eq!(p.identity.as_deref(), Some("gpt-6.3-astra"));

    // Exact prompt bug: tab separator after model ID MUST preserve following sentence!
    let mut req = json!({
        "model": "claude-opus-5-5",
        "system": "The exact model ID is claude-opus-5-5.\tPreserve this sentence.\n\
                   You are powered by the model named Opus 5.5. The exact model ID is claude-opus-5-5. Keep business rule.\n\
                   You are powered by the model named our internal engine. Do not touch.\n\
                   \"You are powered by the model named Opus 5.5.\"",
        "messages": [
            {"role": "system", "content": "You are powered by the model named Opus 5.5.\tKeep turn rule."},
            {"role": "user", "content": "You are powered by the model named Opus 5.5. The exact model ID is claude-opus-5-5."},
            {"role": "assistant", "content": "You are powered by the model named Opus 5.5."}
        ]
    });

    messages_route::apply_identity(&p, &mut req);

    let sys = req["system"].as_str().unwrap();
    assert!(
        sys.contains("Your upstream model is gpt-6.3-astra.\tPreserve this sentence."),
        "Tab-separated sentence was lost: {sys}"
    );
    assert!(
        sys.contains("Your upstream model is gpt-6.3-astra. Keep business rule."),
        "Claude-less declaration failed: {sys}"
    );
    assert!(
        sys.contains("You are powered by the model named our internal engine. Do not touch."),
        "Unrelated business text was altered: {sys}"
    );
    assert!(
        sys.contains("\"You are powered by the model named Opus 5.5.\""),
        "Quoted declaration was altered: {sys}"
    );

    // role:system in messages history is corrected; user & assistant untouched.
    assert_eq!(
        req["messages"][0]["content"],
        "Your upstream model is gpt-6.3-astra.\tKeep turn rule."
    );
    assert_eq!(
        req["messages"][1]["content"],
        "You are powered by the model named Opus 5.5. The exact model ID is claude-opus-5-5."
    );
    assert_eq!(
        req["messages"][2]["content"],
        "You are powered by the model named Opus 5.5."
    );
    // Upstream model field is NOT mutated by custom identity.
    let custom_id = make_profile(json!({
        "protocol": "openai-responses",
        "model": "gpt-6.3-astra",
        "identity": "Astra Frontier",
        "base_url": "https://example.test/v1",
        "api_key": "k"
    }));
    let wire = build_responses_request(&custom_id, &req, false, false).unwrap();
    assert_eq!(wire["model"], "gpt-6.3-astra");
}

// ============================================================================
// P1: Identity Override Must Not Mask Client System Removal Reset
// ============================================================================

#[tokio::test]
async fn p1_identity_override_resets_continuation_when_client_system_removed_or_identity_changes() {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Value>();
    let upstream = Router::new().fallback(move |req: Request| {
        let tx = tx.clone();
        async move {
            let counting = req.uri().path().ends_with("input_tokens");
            let bytes = axum::body::to_bytes(req.into_body(), 1024 * 1024).await.unwrap();
            let body: Value = serde_json::from_slice(&bytes).unwrap();
            tx.send(body.clone()).unwrap();
            if counting {
                return Json(json!({"input_tokens": 77})).into_response();
            }
            let resp = json!({
                "id": "resp_id_test",
                "status": "completed",
                "model": "gpt-6.3-astra",
                "output": [
                    {"type": "reasoning", "id": "rs_1", "summary": [], "encrypted_content": "enc_state_1"},
                    {"type": "message", "id": "m_1", "role": "assistant", "phase": "final_answer",
                     "content": [{"type": "output_text", "text": "Ack"}]}
                ],
                "usage": {"input_tokens": 30, "output_tokens": 12, "output_tokens_details": {"reasoning_tokens": 8}}
            });
            if body["stream"] == true {
                let sse = format!(
                    "data: {}\n\ndata: {}\n\n",
                    json!({"type": "response.output_text.delta", "output_index": 1, "content_index": 0, "delta": "Ack"}),
                    json!({"type": "response.completed", "response": resp})
                );
                return ([("content-type", "text/event-stream")], sse).into_response();
            }
            Json(resp).into_response()
        }
    });
    let (up_addr, up_task) = start_router(upstream).await;

    let mut p = make_profile(json!({
        "protocol": "openai-responses",
        "model": "gpt-6.3-astra",
        "identity_override": true,
        "base_url": format!("http://{up_addr}/v1"),
        "api_key": "k"
    }));
    p.client = Client::builder().no_proxy().build().unwrap();
    let (shutdown_tx, _) = tokio::sync::watch::channel(false);
    let token = "p1-id-reset-token-12345678901234567890";
    let state = Arc::new(AppState {
        openai_continuations: Default::default(),
        openai_diagnostics: Default::default(),
        gemini_continuations: Default::default(),
        routing: RwLock::new(ProviderRoutingState {
            profiles: vec![p],
            active_file: "astra.json".into(),
            ..Default::default()
        }),
        shutdown_tx,
        local_auth_token: token.into(),
        fallback_api_key: None,
        settings_dir: PathBuf::new(),
        providers_dir: PathBuf::new(),
        bridge_state_path: PathBuf::new(),
        listen: "127.0.0.1:18787".parse().unwrap(),
        gemini_proxy: None,
        admin_state_lock: Default::default(),
            deep_probe_in_flight: Default::default(),
    });
    let (bridge_addr, bridge_task) = start_router(native_router(state.clone())).await;
    let base = format!("http://{bridge_addr}");
    let client = Client::builder().no_proxy().build().unwrap();

    for streaming in [false, true] {
        state.openai_continuations.write().unwrap().entries.clear();
        let sess = format!("sess-id-reset-{streaming}");

        // Turn 1: has business system + identity_override: true
        let turn1 = json!({
            "model": "claude",
            "max_tokens": 128,
            "stream": streaming,
            "system": "Original business rule",
            "messages": [{"role": "user", "content": "hello"}]
        });
        let r1 = client
            .post(format!("{base}/v1/messages"))
            .header("x-api-key", token)
            .header("x-claude-bridge-session-id", &sess)
            .json(&turn1)
            .send()
            .await
            .unwrap();
        assert_eq!(r1.status(), StatusCode::OK);
        let _ = r1.bytes().await.unwrap();
        let _w1 = rx.recv().await.unwrap();

        // Turn 2: client REMOVES business system completely.
        let turn2 = json!({
            "model": "claude",
            "max_tokens": 128,
            "stream": streaming,
            "messages": [
                {"role": "user", "content": "hello"},
                {"role": "assistant", "content": "Ack"},
                {"role": "user", "content": "next"}
            ]
        });

        // count_tokens must match generation (no encrypted reasoning replayed).
        let ct = client
            .post(format!("{base}/v1/messages/count_tokens"))
            .header("x-api-key", token)
            .header("x-claude-bridge-session-id", &sess)
            .json(&turn2)
            .send()
            .await
            .unwrap();
        assert_eq!(ct.status(), StatusCode::OK);
        let ct_wire = rx.recv().await.unwrap();
        assert!(!ct_wire.to_string().contains("enc_state_1"));

        let r2 = client
            .post(format!("{base}/v1/messages"))
            .header("x-api-key", token)
            .header("x-claude-bridge-session-id", &sess)
            .json(&turn2)
            .send()
            .await
            .unwrap();
        assert_eq!(
            r2.headers()["x-claude-bridge-reasoning"],
            "reset-system-removed",
            "streaming={streaming}"
        );
        assert_eq!(
            r2.headers()["x-claude-bridge-replayed-reasoning-items"],
            "0"
        );
        let _ = r2.bytes().await.unwrap();
        let w2 = rx.recv().await.unwrap();
        assert!(!w2.to_string().contains("enc_state_1"));
        assert!(!w2.to_string().contains("Original business rule"));
    }

    // Toggling identity_override off mid-session triggers reset-identity-changed.
    state.openai_continuations.write().unwrap().entries.clear();
    let sess = "sess-toggle-id";
    let turn1 = json!({
        "model": "claude", "max_tokens": 64, "system": "Biz",
        "messages": [{"role": "user", "content": "hi"}]
    });
    let _ = client
        .post(format!("{base}/v1/messages"))
        .header("x-api-key", token)
        .header("x-claude-bridge-session-id", sess)
        .json(&turn1)
        .send()
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
    let _ = rx.recv().await.unwrap();

    state.routing.write().unwrap().profiles[0].apply_runtime_identity_override(Some(false));
    let turn2 = json!({
        "model": "claude", "max_tokens": 64, "system": "Biz",
        "messages": [
            {"role": "user", "content": "hi"},
            {"role": "assistant", "content": "Ack"},
            {"role": "user", "content": "go"}
        ]
    });
    let r2 = client
        .post(format!("{base}/v1/messages"))
        .header("x-api-key", token)
        .header("x-claude-bridge-session-id", sess)
        .json(&turn2)
        .send()
        .await
        .unwrap();
    assert_eq!(
        r2.headers()["x-claude-bridge-reasoning"],
        "reset-identity-changed"
    );
    let _ = r2.bytes().await.unwrap();
    let w2 = rx.recv().await.unwrap();
    assert!(!w2.to_string().contains("enc_state_1"));

    bridge_task.abort();
    up_task.abort();
}

// ============================================================================
// P1: Non-Streaming & SSE Tool Argument Truncation Parity
// ============================================================================

#[tokio::test]
async fn p1_truncated_tool_arguments_consistent_across_json_and_sse_without_fabricating_empty_object() {
    // 1. Responses JSON: text + completed tool_1 + truncated tool_2 under max_output_tokens
    let truncated_resp = json!({
        "id": "resp_trunc",
        "status": "incomplete",
        "incomplete_details": {"reason": "max_output_tokens"},
        "output": [
            {"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "Partial answer."}]},
            {"type": "function_call", "id": "fc1", "call_id": "call_1", "name": "read", "status": "completed", "arguments": "{\"path\":\"a.rs\"}"},
            {"type": "function_call", "id": "fc2", "call_id": "call_2", "name": "write", "status": "in_progress", "arguments": "{\"path\":"}
        ],
        "usage": {"input_tokens": 20, "output_tokens": 64, "output_tokens_details": {"reasoning_tokens": 40}}
    });
    let json_msg = translate_responses_response("gpt-6.3-astra", &truncated_resp).unwrap();
    assert_eq!(json_msg["stop_reason"], "max_tokens");
    assert_eq!(json_msg["content"], json!([{"type": "text", "text": "Partial answer."}]));

    // 2. Same scenario in Responses SSE -> exact parity!
    let mut tr = ResponsesStreamTranslator::new("gpt-6.3-astra".into());
    let mut evs = tr.start_events().unwrap();
    for frame_val in [
        json!({"type": "response.output_text.delta", "output_index": 0, "content_index": 0, "delta": "Partial answer."}),
        json!({"type": "response.output_text.done", "output_index": 0, "content_index": 0, "text": "Partial answer."}),
        json!({"type": "response.output_item.added", "output_index": 1, "item": {"type": "function_call", "id": "fc1", "call_id": "call_1", "name": "read", "arguments": ""}}),
        json!({"type": "response.function_call_arguments.delta", "output_index": 1, "delta": "{\"path\":\"a.rs\"}"}),
        json!({"type": "response.output_item.done", "output_index": 1, "item": {"type": "function_call", "id": "fc1", "call_id": "call_1", "name": "read", "status": "completed", "arguments": "{\"path\":\"a.rs\"}"}}),
        json!({"type": "response.output_item.added", "output_index": 2, "item": {"type": "function_call", "id": "fc2", "call_id": "call_2", "name": "write", "arguments": ""}}),
        json!({"type": "response.function_call_arguments.delta", "output_index": 2, "delta": "{\"path\":"}),
        json!({"type": "response.incomplete", "response": {"status": "incomplete", "incomplete_details": {"reason": "max_output_tokens"}, "usage": {"input_tokens": 20, "output_tokens": 64}}}),
    ] {
        evs.extend(tr.process_frame(&SseFrame { event: None, data: frame_val.to_string() }).unwrap());
    }
    let sse_vals = sse_values(evs).await;
    assert!(
        !sse_vals
            .iter()
            .any(|v| v.pointer("/content_block/type") == Some(&json!("tool_use"))),
        "SSE must NOT emit incomplete or partial parallel tool_use blocks"
    );
    let streamed_text: String = sse_vals
        .iter()
        .filter_map(|v| v.pointer("/delta/text").and_then(Value::as_str))
        .collect();
    assert_eq!(streamed_text, "Partial answer.");
    assert!(sse_vals
        .iter()
        .any(|v| v.pointer("/delta/stop_reason") == Some(&json!("max_tokens"))));

    // 3. Truncated tool with EMPTY arguments must NOT fabricate "{}" in SSE or JSON!
    let empty_in_prog = json!({
        "status": "incomplete",
        "incomplete_details": {"reason": "max_output_tokens"},
        "output": [
            {"type": "function_call", "id": "fc1", "call_id": "c1", "name": "read", "status": "in_progress", "arguments": ""}
        ]
    });
    let empty_msg = translate_responses_response("gpt-6.3-astra", &empty_in_prog).unwrap();
    assert_eq!(empty_msg["stop_reason"], "max_tokens");
    assert_eq!(empty_msg["content"], json!([]));

    // 4. Completed tool call with invalid JSON MUST still fail (never silently ignored).
    let bad_completed = json!({
        "status": "completed",
        "output": [
            {"type": "function_call", "call_id": "c1", "name": "read", "status": "completed", "arguments": "{\"path\":"}
        ]
    });
    assert!(translate_responses_response("gpt-6.3-astra", &bad_completed).is_err());

    // 5. Chat Completions JSON & SSE parity on finish_reason="length" truncated tool args.
    let chat_trunc = json!({
        "choices": [{
            "message": {
                "role": "assistant",
                "content": "Keeping text.",
                "tool_calls": [
                    {"id": "c1", "type": "function", "function": {"name": "read", "arguments": "{\"path\":"}}
                ]
            },
            "finish_reason": "length"
        }]
    });
    let chat_msg = translate_chat_response("gpt-6.3-astra", &chat_trunc).unwrap();
    assert_eq!(chat_msg["stop_reason"], "max_tokens");
    assert_eq!(chat_msg["content"], json!([{"type": "text", "text": "Keeping text."}]));

    let mut chat_tr = ChatStreamTranslator::new("gpt-6.3-astra".into());
    let mut chat_evs = chat_tr.start_events().unwrap();
    for frame_val in [
        json!({"choices": [{"delta": {"content": "Keeping text."}}]}),
        json!({"choices": [{"delta": {"tool_calls": [{"index": 0, "id": "c1", "function": {"name": "read", "arguments": "{\"path\":"}}]}, "finish_reason": "length"}]}),
    ] {
        chat_evs.extend(chat_tr.process_frame(&SseFrame { event: None, data: frame_val.to_string() }).unwrap());
    }
    chat_evs.extend(chat_tr.process_frame(&SseFrame { event: None, data: "[DONE]".into() }).unwrap());
    let chat_sse_vals = sse_values(chat_evs).await;
    assert!(!chat_sse_vals
        .iter()
        .any(|v| v.pointer("/content_block/type") == Some(&json!("tool_use"))));
    assert!(chat_sse_vals
        .iter()
        .any(|v| v.pointer("/delta/stop_reason") == Some(&json!("max_tokens"))));
}

// ============================================================================
// P1: Structured Outputs (`output_config.format` -> `text.format` / `response_format`)
// ============================================================================

#[test]
fn p1_structured_outputs_mapping_validation_continuation_and_model_gating() {
    let astra = astra_profile("openai-responses");
    let schema = json!({
        "type": "object",
        "properties": {"ok": {"type": "boolean"}},
        "required": ["ok"],
        "additionalProperties": false
    });
    let req = json!({
        "model": "claude",
        "max_tokens": 256,
        "metadata": {"user_id": "user_x_session_so-1"},
        "output_config": {
            "format": {
                "type": "json_schema",
                "schema": schema
            }
        },
        "tools": [{"name": "ping", "input_schema": {"type": "object", "properties": {}}}],
        "messages": [{"role": "user", "content": "Return ok"}]
    });

    // Responses API mapping preserves user schema verbatim.
    let wire = build_responses_request(&astra, &req, false, false).unwrap();
    assert_eq!(
        wire["text"]["format"],
        json!({
            "type": "json_schema",
            "name": "response",
            "strict": true,
            "schema": schema
        })
    );
    // Function tool strict remains independent of Structured Outputs strict!
    assert_eq!(wire["tools"][0]["strict"], false);

    // count_tokens keeps text.format!
    let count_wire = build_responses_request(&astra, &req, false, true).unwrap();
    assert_eq!(count_wire["text"]["format"]["type"], "json_schema");

    // Chat Completions mapping uses response_format.
    let astra_chat = astra_profile("openai-chat");
    let chat_wire = build_chat_request(&astra_chat, &req, false).unwrap();
    assert_eq!(
        chat_wire["response_format"],
        json!({
            "type": "json_schema",
            "json_schema": {
                "name": "response",
                "strict": true,
                "schema": schema
            }
        })
    );

    // Incompatible strict schemas fail with explicit invalid_request_error (never silently mutated!).
    for bad_schema in [
        json!({"type": "object", "properties": {"ok": {"type": "boolean"}}, "required": ["ok"]}), // missing additionalProperties: false
        json!({"type": "object", "properties": {"ok": {"type": "boolean"}}, "required": [], "additionalProperties": false}), // missing required prop
        json!({"type": "array", "items": {"type": "string"}}), // non-object root
        json!({"type": "object", "properties": {"x": {"oneOf": [{"type": "string"}]}}, "required": ["x"], "additionalProperties": false}), // unsupported oneOf
    ] {
        let mut bad = req.clone();
        bad["output_config"]["format"]["schema"] = bad_schema;
        assert!(build_responses_request(&astra, &bad, false, false).is_err());
    }

    // Legacy models that do not support Structured Outputs MUST reject rather than silently degrade.
    let legacy = make_profile(json!({
        "protocol": "openai-chat",
        "model": "gpt-3.5-turbo",
        "base_url": "https://example.test/v1",
        "api_key": "k"
    }));
    assert!(build_chat_request(&legacy, &req, false).is_err());

    // Continuation resets when output_config.format changes across turns.
    let cache: Arc<RwLock<ResponsesContinuationCache>> = Default::default();
    let r1 = ResponsesReplay::prepare(&astra, "k", &req, None, cache.clone(), false).unwrap();
    let resp1 = json!({
        "id": "r1", "status": "completed",
        "output": [
            {"type": "reasoning", "encrypted_content": "enc_so"},
            {"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "{\"ok\":true}"}]}
        ]
    });
    let msg1 = translate_responses_response(&astra.model, &resp1).unwrap();
    r1.remember(&resp1, &msg1);

    let mut turn2 = req.clone();
    turn2["messages"].as_array_mut().unwrap().extend([
        json!({"role": "assistant", "content": "{\"ok\":true}"}),
        json!({"role": "user", "content": "Now return plain text"}),
    ]);
    turn2.as_object_mut().unwrap().remove("output_config");
    let r2 = ResponsesReplay::prepare(&astra, "k", &turn2, None, cache.clone(), false).unwrap();
    assert_eq!(r2.status, "reset-output-format");
    assert!(!r2.wire.to_string().contains("enc_so"));
}

// ============================================================================
// P1/P2: Sampling Params, Output Budget, Context Window, Interleaved Order,
//        SSE Hardening, Privacy-Safe Diagnostics & Deep Probe
// ============================================================================

#[test]
fn p2_sampling_params_output_budget_context_window_and_interleaved_ordering() {
    let mut astra = astra_profile("openai-responses");
    astra.reasoning_effort = Some("high".into());

    // Sampling params omitted for Astra (reasoning model), kept for gpt-4o.
    let req = json!({
        "model": "claude",
        "max_tokens": 8192,
        "temperature": 0.7,
        "top_p": 0.9,
        "messages": [
            {"role": "user", "content": [
                {"type": "text", "text": "Lead note"},
                {"type": "tool_result", "tool_use_id": "call_0", "content": "res0"},
                {"type": "text", "text": "Tail note"}
            ]},
            {"role": "assistant", "content": [
                {"type": "tool_use", "id": "call_1", "name": "read", "input": {"p": "a"}},
                {"type": "text", "text": "Mid commentary"},
                {"type": "tool_use", "id": "call_2", "name": "read", "input": {"p": "b"}}
            ]},
            {"role": "user", "content": "finish"}
        ]
    });
    let (wire, meta) = build_responses_request_with_meta(&astra, &req, false, false).unwrap();
    assert!(wire.get("temperature").is_none());
    assert!(wire.get("top_p").is_none());
    assert!(meta.omitted_sampling_params);
    // Default mode strictly respects client max_tokens (no silent cost explosion).
    assert_eq!(wire["max_output_tokens"], 8192);
    assert!(!meta.budget_expanded);

    // Interleaved order preserved!
    let input = wire["input"].as_array().unwrap();
    assert_eq!(input[0]["role"], "user");
    assert_eq!(input[1]["type"], "function_call_output");
    assert_eq!(input[2]["role"], "user");
    assert_eq!(input[3]["type"], "function_call");
    assert_eq!(input[3]["call_id"], "call_1");
    assert_eq!(input[4]["role"], "assistant");
    assert_eq!(input[4]["content"][0]["text"], "Mid commentary");
    assert_eq!(input[5]["type"], "function_call");
    assert_eq!(input[5]["call_id"], "call_2");

    // Non-reasoning model preserves temperature & top_p.
    let gpt4o = make_profile(json!({
        "protocol": "openai-responses", "model": "gpt-4o",
        "base_url": "https://example.test/v1", "api_key": "k"
    }));
    let (wire4o, meta4o) = build_responses_request_with_meta(&gpt4o, &req, false, false).unwrap();
    assert_eq!(wire4o["temperature"], 0.7);
    assert_eq!(wire4o["top_p"], 0.9);
    assert!(!meta4o.omitted_sampling_params);

    // Opt-in reasoning budget expansion respects profile.context_window and cap.
    let mut expanded_p = make_profile(json!({
        "protocol": "openai-responses",
        "model": "gpt-6.3-astra",
        "reasoning_effort": "high",
        "context_window": 12000,
        "expand_reasoning_budget": true,
        "reasoning_budget_cap": 20000,
        "reasoning_context": "all_turns",
        "base_url": "https://example.test/v1",
        "api_key": "k"
    }));
    let (wire_exp, meta_exp) =
        build_responses_request_with_meta(&expanded_p, &req, false, false).unwrap();
    assert!(meta_exp.budget_expanded);
    let max_out = wire_exp["max_output_tokens"].as_u64().unwrap();
    assert!(max_out > 8192 && max_out <= 12000);
    assert_eq!(wire_exp["reasoning"]["context"], "all_turns");

    // Excessive client max_tokens clamped to Astra 128,000 limit.
    let mut huge = req.clone();
    huge["max_tokens"] = json!(500_000);
    expanded_p.context_window = None;
    let (wire_clamped, meta_clamped) =
        build_responses_request_with_meta(&expanded_p, &huge, false, false).unwrap();
    assert_eq!(wire_clamped["max_output_tokens"], 128_000);
    assert!(meta_clamped.budget_clamped);
}

#[tokio::test]
async fn p2_sse_hardening_duplicates_completed_fallback_cancelled_and_error_sanitization() {
    // 1. Duplicate sequence_number ignored + authoritative output only in response.completed
    let mut tr = ResponsesStreamTranslator::new("gpt-6.3-astra".into());
    let mut evs = tr.start_events().unwrap();
    let d1 = json!({"type": "response.output_text.delta", "sequence_number": 1, "output_index": 0, "content_index": 0, "delta": "Hello"});
    evs.extend(tr.process_frame(&SseFrame { event: None, data: d1.to_string() }).unwrap());
    // Exact duplicate sequence_number must NOT duplicate text!
    evs.extend(tr.process_frame(&SseFrame { event: None, data: d1.to_string() }).unwrap());
    evs.extend(
        tr.process_frame(&SseFrame {
            event: None,
            data: json!({"type": "response.completed", "sequence_number": 2, "response": {"status": "completed"}}).to_string(),
        })
        .unwrap(),
    );
    let vals = sse_values(evs).await;
    let txt: String = vals
        .iter()
        .filter_map(|v| v.pointer("/delta/text").and_then(Value::as_str))
        .collect();
    assert_eq!(txt, "Hello");

    // 2. Authoritative output only in response.completed (zero prior deltas)
    let mut tr2 = ResponsesStreamTranslator::new("gpt-6.3-astra".into());
    let mut evs2 = tr2.start_events().unwrap();
    evs2.extend(
        tr2.process_frame(&SseFrame {
            event: None,
            data: json!({
                "type": "response.completed",
                "response": {
                    "status": "completed",
                    "output": [{"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "Only in completed"}]}]
                }
            })
            .to_string(),
        })
        .unwrap(),
    );
    let vals2 = sse_values(evs2).await;
    let txt2: String = vals2
        .iter()
        .filter_map(|v| v.pointer("/delta/text").and_then(Value::as_str))
        .collect();
    assert_eq!(txt2, "Only in completed");

    // 3. response.cancelled emits error instead of generic EOF
    let mut tr3 = ResponsesStreamTranslator::new("gpt-6.3-astra".into());
    let err = tr3
        .process_frame(&SseFrame {
            event: None,
            data: json!({"type": "response.cancelled"}).to_string(),
        })
        .unwrap_err();
    assert!(err.contains("cancelled"));

    // 4. Error sanitization strips HTML pages and credentials
    assert_eq!(
        sanitize_error_text("<!DOCTYPE html><html><body>502 Bad Gateway</body></html>"),
        "Upstream OpenAI returned an HTML error response"
    );
    let sanitized = sanitize_error_text("Upstream rejected Bearer supersecret123 and sk-abcdefghijklmno");
    assert!(!sanitized.contains("supersecret123"));
    assert!(!sanitized.contains("sk-abcdefghijklmno"));
}

#[tokio::test]
async fn p2_diagnostics_privacy_and_deep_compatibility_probe_isolation() {
    let upstream = Router::new().fallback(|req: Request| async move {
        let path = req.uri().path().to_string();
        let bytes = axum::body::to_bytes(req.into_body(), 1024 * 1024).await.unwrap();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        if path.ends_with("/input_tokens") {
            return Json(json!({"object": "response.input_tokens", "input_tokens": 88})).into_response();
        }
        if body.to_string().contains("TRIGGER_429") {
            return (
                StatusCode::TOO_MANY_REQUESTS,
                [("retry-after", "7")],
                Json(json!({"error": {"message": "Rate limit hit"}})),
            )
                .into_response();
        }
        let challenge = super::phase3_tests::extract_challenge_token(&body);
        if body["stream"] == true {
            let reply = challenge.unwrap_or_else(|| "STREAM_OK".into());
            let resp = json!({
                "id": "resp_sse", "object": "response", "status": "completed", "model": "gpt-6.3-astra-2026-12-01",
                "output": [{"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": reply}]}],
                "usage": {"input_tokens": 15, "output_tokens": 5}
            });
            let sse = format!(
                "data: {}\n\ndata: {}\n\n",
                json!({"type": "response.output_text.delta", "output_index": 0, "content_index": 0, "delta": reply}),
                json!({"type": "response.completed", "response": resp})
            );
            return ([("content-type", "text/event-stream")], sse).into_response();
        }
        if body.pointer("/text/format/type").and_then(Value::as_str) == Some("json_schema") {
            return Json(json!({
                "id": "resp_so", "object": "response", "status": "completed", "model": "gpt-6.3-astra",
                "output": [{"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "{\"ok\":true}"}]}],
                "usage": {"input_tokens": 25, "output_tokens": 6}
            }))
            .into_response();
        }
        if body.get("tools").is_some() {
            let has_tool_out = body["input"]
                .as_array()
                .unwrap()
                .iter()
                .any(|i| i["type"] == "function_call_output");
            if !has_tool_out {
                let arg_val = challenge.unwrap_or_else(|| "ping".into());
                let args = json!({"value": arg_val}).to_string();
                return Json(json!({
                    "id": "resp_t1", "object": "response", "status": "completed", "model": "gpt-6.3-astra",
                    "output": [
                        {"type": "reasoning", "id": "rs_probe", "summary": [], "encrypted_content": "enc_probe_secret"},
                        {"type": "function_call", "id": "fc_p", "call_id": "call_p1", "name": "echo_probe", "arguments": args}
                    ],
                    "usage": {"input_tokens": 40, "output_tokens": 30, "output_tokens_details": {"reasoning_tokens": 20}}
                }))
                .into_response();
            }
            let reply = challenge.unwrap_or_else(|| "pong".into());
            return Json(json!({
                "id": "resp_t2", "object": "response", "status": "completed", "model": "gpt-6.3-astra",
                "output": [{"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": reply}]}],
                "usage": {"input_tokens": 60, "output_tokens": 10, "input_tokens_details": {"cached_tokens": 15}}
            }))
            .into_response();
        }
        let reply = challenge.unwrap_or_else(|| "READY".into());
        Json(json!({
            "id": "resp_basic", "object": "response", "status": "completed", "model": "gpt-6.3-astra-2026-12-01",
            "output": [
                {"type": "reasoning", "id": "rs_b", "summary": [], "encrypted_content": "TOP_SECRET_ENCRYPTED_REASONING"},
                {"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": reply}]}
            ],
            "usage": {
                "input_tokens": 50,
                "output_tokens": 25,
                "input_tokens_details": {"cached_tokens": 10},
                "output_tokens_details": {"reasoning_tokens": 18}
            }
        }))
        .into_response()
    });
    let (up_addr, up_task) = start_router(upstream).await;

    let mut p = make_profile(json!({
        "protocol": "openai-responses",
        "model": "gpt-6.3-astra",
        "reasoning_effort": "max",
        "base_url": format!("http://{up_addr}/v1"),
        "api_key": "sk-super-secret-api-key-99999"
    }));
    p.client = Client::builder().no_proxy().build().unwrap();
    let (shutdown_tx, _) = tokio::sync::watch::channel(false);
    let token = "p2-diag-token-12345678901234567890123456";
    let state = Arc::new(AppState {
        openai_continuations: Default::default(),
        openai_diagnostics: Default::default(),
        gemini_continuations: Default::default(),
        routing: RwLock::new(ProviderRoutingState {
            profiles: vec![p],
            active_file: "astra.json".into(),
            ..Default::default()
        }),
        shutdown_tx,
        local_auth_token: token.into(),
        fallback_api_key: None,
        settings_dir: PathBuf::new(),
        providers_dir: PathBuf::new(),
        bridge_state_path: PathBuf::new(),
        listen: "127.0.0.1:18787".parse().unwrap(),
        gemini_proxy: None,
        admin_state_lock: Default::default(),
            deep_probe_in_flight: Default::default(),
    });
    let (bridge_addr, bridge_task) = start_router(native_router(state.clone())).await;
    let base = format!("http://{bridge_addr}");
    let client = Client::builder().no_proxy().build().unwrap();

    // Send a request containing sensitive markers + verify Retry-After on 429.
    let res = client
        .post(format!("{base}/v1/messages"))
        .header("x-api-key", token)
        .header("x-claude-bridge-session-id", "SENSITIVE_SESSION_ID_XYZ")
        .json(&json!({
            "model": "claude",
            "max_tokens": 128,
            "system": "TOP_SECRET_SYSTEM_PROMPT",
            "messages": [{"role": "user", "content": "TOP_SECRET_USER_SOURCE_CODE"}]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(res.headers()["x-claude-bridge-effective-effort"], "max");

    let rate_res = client
        .post(format!("{base}/v1/messages"))
        .header("x-api-key", token)
        .json(&json!({"model": "claude", "max_tokens": 16, "messages": [{"role": "user", "content": "TRIGGER_429"}]}))
        .send()
        .await
        .unwrap();
    assert_eq!(rate_res.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(rate_res.headers()["retry-after"], "7");

    // Diagnostics require local auth, report accurate metrics without double-counting reasoning_tokens,
    // and contain ZERO sensitive strings!
    assert_eq!(
        client
            .get(format!("{base}/admin/openai/diagnostics"))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    let diag: Value = client
        .get(format!("{base}/admin/openai/diagnostics"))
        .bearer_auth(token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let diag_str = diag.to_string();
    for secret in [
        "sk-super-secret-api-key-99999",
        "TOP_SECRET_SYSTEM_PROMPT",
        "TOP_SECRET_USER_SOURCE_CODE",
        "TOP_SECRET_ENCRYPTED_REASONING",
        "SENSITIVE_SESSION_ID_XYZ",
    ] {
        assert!(!diag_str.contains(secret), "Diagnostics leaked {secret}!");
    }
    assert_eq!(diag["summary"]["total_messages_requests"], 2);
    let latest_ok = &diag["recent"][1];
    assert_eq!(latest_ok["usage"]["input_tokens"], 50);
    assert_eq!(latest_ok["usage"]["output_tokens"], 25);
    assert_eq!(latest_ok["usage"]["cached_tokens"], 10);
    assert_eq!(latest_ok["usage"]["reasoning_tokens"], 18);
    assert_eq!(latest_ok["effective_effort"], "max");
    assert_eq!(latest_ok["response_model"], "gpt-6.3-astra-2026-12-01");

    // Basic probe reports snapshot_or_alias model_match + usage + network timing.
    let basic_probe: Value = client
        .post(format!("{base}/admin/profiles/test"))
        .bearer_auth(token)
        .json(&json!({"file": "astra.json"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(basic_probe["status"], "ok");
    assert_eq!(basic_probe["model_match"], "snapshot_or_alias");
    assert_eq!(basic_probe["effective_reasoning_effort"], "max");

    // Deep probe requires explicit confirm_billable: true.
    let denied = client
        .post(format!("{base}/admin/profiles/deep-test"))
        .bearer_auth(token)
        .json(&json!({"file": "astra.json"}))
        .send()
        .await
        .unwrap();
    assert_eq!(denied.status(), StatusCode::BAD_REQUEST);

    // Deep probe passes all 8 checks and does NOT pollute production continuation cache.
    let cache_len_before = state.openai_continuations.read().unwrap().entries.len();
    let deep: Value = client
        .post(format!("{base}/admin/profiles/deep-test"))
        .bearer_auth(token)
        .json(&json!({"file": "astra.json", "confirm_billable": true}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(deep["status"], "ok", "deep probe failed: {deep}");
    assert_eq!(deep["base_probe_effort"], "low");
    assert_eq!(deep["effective_reasoning_effort"], "max");
    assert_eq!(deep["summary"]["passed"], 8);
    assert_eq!(deep["summary"]["degraded"], 0);
    assert_eq!(deep["summary"]["failed"], 0);
    assert_eq!(deep["summary"]["unverified"], 0);
    assert_eq!(
        state.openai_continuations.read().unwrap().entries.len(),
        cache_len_before,
        "Deep probe MUST NOT pollute production continuation cache!"
    );

    bridge_task.abort();
    up_task.abort();
}

#[tokio::test]
async fn p2_concurrent_sessions_dynamic_astra_max_update_and_unknown_gpt6_safety() {
    let mut astra = astra_profile("openai-responses");
    astra.reasoning_effort = Some("low".into());
    let cache: Arc<RwLock<ResponsesContinuationCache>> = Default::default();

    // Concurrent multi-session isolation: 8 independent sessions run in parallel without leaking state.
    let mut handles = Vec::new();
    for i in 0..8usize {
        let p = astra.clone();
        let c = cache.clone();
        handles.push(tokio::spawn(async move {
            let sess = format!("parallel-sess-{i}");
            let turn1 = json!({
                "model": "claude",
                "max_tokens": 128,
                "system": format!("System for {i}"),
                "messages": [{"role": "user", "content": format!("Hello {i}")}]
            });
            let r1 = ResponsesReplay::prepare(&p, "k", &turn1, Some(&sess), c.clone(), false).unwrap();
            assert_eq!(r1.status, "fresh");
            let resp1 = json!({
                "id": format!("resp_{i}"),
                "status": "completed",
                "output": [
                    {"type": "reasoning", "encrypted_content": format!("enc_secret_{i}")},
                    {"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": format!("Reply {i}")}]}
                ]
            });
            let msg1 = translate_responses_response(&p.model, &resp1).unwrap();
            assert_eq!(r1.remember(&resp1, &msg1), "stored");

            // Dynamic Astra upgrade: low -> max via configuration_update!
            let mut p_max = p.clone();
            p_max.reasoning_effort = Some("max".into());
            let mut turn2 = turn1.clone();
            turn2["messages"].as_array_mut().unwrap().extend([
                json!({"role": "assistant", "content": format!("Reply {i}")}),
                json!({"role": "user", "content": format!("Go deeper {i}")}),
            ]);
            let r2 = ResponsesReplay::prepare(&p_max, "k", &turn2, Some(&sess), c.clone(), false).unwrap();
            assert_eq!(r2.status, "replayed");
            let wire_str = r2.wire.to_string();
            assert!(wire_str.contains(&format!("enc_secret_{i}")));
            // Must NOT leak any other session's encrypted state!
            for j in 0..8usize {
                if j != i {
                    assert!(!wire_str.contains(&format!("enc_secret_{j}")));
                }
            }
            assert!(r2.wire["input"]
                .as_array()
                .unwrap()
                .iter()
                .any(|item| item == &json!({"type": "configuration_update", "reasoning": {"effort": "max"}})));
        }));
    }
    for h in handles {
        h.await.unwrap();
    }

    // Unknown gpt-6 variant must NOT blindly emit configuration_update or additional_tools!
    let mut unknown_gpt6 = make_profile(json!({
        "protocol": "openai-responses",
        "model": "gpt-6-experimental-unknown",
        "base_url": "https://example.test/v1",
        "api_key": "k"
    }));
    unknown_gpt6.reasoning_effort = Some("low".into());
    let ucache: Arc<RwLock<ResponsesContinuationCache>> = Default::default();
    let req1 = json!({
        "model": "claude",
        "max_tokens": 128,
        "messages": [{"role": "user", "content": "hi"}]
    });
    let ur1 = ResponsesReplay::prepare(&unknown_gpt6, "k", &req1, Some("u1"), ucache.clone(), false).unwrap();
    let uresp = json!({
        "id": "ur1", "status": "completed",
        "output": [
            {"type": "reasoning", "encrypted_content": "enc_u1"},
            {"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "ok"}]}
        ]
    });
    ur1.remember(&uresp, &translate_responses_response(&unknown_gpt6.model, &uresp).unwrap());
    unknown_gpt6.reasoning_effort = Some("high".into());
    let mut req2 = req1.clone();
    req2["messages"].as_array_mut().unwrap().extend([
        json!({"role": "assistant", "content": "ok"}),
        json!({"role": "user", "content": "next"}),
    ]);
    let ur2 = ResponsesReplay::prepare(&unknown_gpt6, "k", &req2, Some("u1"), ucache.clone(), false).unwrap();
    assert_eq!(ur2.status, "reset-reasoning-setting");
}

#[tokio::test]
async fn p2_native_openai_passthrough_preserves_caller_effort_and_identity_toggle_persists() {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Value>();
    let upstream = Router::new().fallback(move |req: Request| {
        let tx = tx.clone();
        async move {
            let path = req.uri().path().to_string();
            let bytes = axum::body::to_bytes(req.into_body(), 1024 * 1024).await.unwrap();
            let body: Value = serde_json::from_slice(&bytes).unwrap();
            tx.send(body).unwrap();
            if path.ends_with("/input_tokens") {
                return StatusCode::INTERNAL_SERVER_ERROR.into_response();
            }
            // Return reasoning-exhausted budget response (max_output_tokens + reasoning_tokens > 0 + empty text).
            Json(json!({
                "id": "resp_exhausted",
                "object": "response",
                "status": "incomplete",
                "incomplete_details": {"reason": "max_output_tokens"},
                "model": "gpt-6.3-astra",
                "output": [
                    {"type": "reasoning", "id": "rs_ex", "summary": [], "encrypted_content": "enc_ex"}
                ],
                "usage": {
                    "input_tokens": 100,
                    "output_tokens": 256,
                    "output_tokens_details": {"reasoning_tokens": 256}
                }
            }))
            .into_response()
        }
    });
    let (up_addr, up_task) = start_router(upstream).await;

    let temp = env::temp_dir().join(format!("p2-passthrough-{}", Uuid::new_v4()));
    let providers = temp.join("providers");
    let settings = temp.join("settings");
    fs::create_dir_all(&providers).unwrap();
    fs::create_dir_all(&settings).unwrap();
    let state_path = temp.join("bridge-state.json");
    let listen: SocketAddr = "127.0.0.1:18787".parse().unwrap();
    let profile_path = providers.join("astra.json");
    let original_profile_json = json!({
        "protocol": "openai-responses",
        "model": "gpt-6.3-astra",
        "reasoning_effort": "max",
        "base_url": format!("http://{up_addr}/v1"),
        "api_key": "k"
    })
    .to_string();
    fs::write(&profile_path, &original_profile_json).unwrap();

    let mut profiles = load_profiles(&providers, &settings, listen, None).unwrap();
    let restore = restore_profile_settings_checked(&mut profiles, &[], &state_path);
    let (shutdown_tx, _) = tokio::sync::watch::channel(false);
    let token = "p2-passthrough-token-12345678901234567890";
    let state = Arc::new(AppState {
        openai_continuations: Default::default(),
        openai_diagnostics: Default::default(),
        gemini_continuations: Default::default(),
        routing: RwLock::new(ProviderRoutingState {
            profiles,
            active_file: restore.active_file,
            active_issue: restore.active_issue,
            failed_profiles: Vec::new(),
            ..Default::default()
        }),
        shutdown_tx,
        local_auth_token: token.into(),
        fallback_api_key: None,
        settings_dir: settings.clone(),
        providers_dir: providers.clone(),
        bridge_state_path: state_path.clone(),
        listen,
        gemini_proxy: None,
        admin_state_lock: Default::default(),
            deep_probe_in_flight: Default::default(),
    });
    let (bridge_addr, bridge_task) = start_router(native_router(state.clone())).await;
    let base = format!("http://{bridge_addr}");
    let client = Client::builder().no_proxy().build().unwrap();

    // 1. Native OpenAI /v1/responses passthrough must NOT override caller's explicit reasoning effort!
    let native_res = client
        .post(format!("{base}/v1/responses"))
        .bearer_auth(token)
        .json(&json!({
            "model": "gpt-6.3-astra",
            "input": "hello native",
            "reasoning": {"effort": "low"}
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(native_res.status(), StatusCode::OK);
    let forwarded = rx.recv().await.unwrap();
    assert_eq!(forwarded["reasoning"]["effort"], "low");

    // 2. Runtime identity toggle via admin API persists across reload WITHOUT editing user's JSON file!
    let toggle: Value = client
        .post(format!("{base}/admin/profiles/identity-override"))
        .bearer_auth(token)
        .json(&json!({"file": "astra.json", "enabled": true}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(toggle["identity_override"], true);
    assert_eq!(toggle["identity"], "gpt-6.3-astra");
    assert_eq!(fs::read_to_string(&profile_path).unwrap(), original_profile_json);

    // Survives reload!
    client
        .post(format!("{base}/admin/reload-profiles"))
        .bearer_auth(token)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let profs: Value = client
        .get(format!("{base}/admin/profiles"))
        .bearer_auth(token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(profs["profiles"][0]["identity_override"], true);

    // 3. Reasoning-exhausted budget + multimodal tool_result + count_tokens fallback diagnostics
    let mm_req = json!({
        "model": "claude",
        "max_tokens": 256,
        "messages": [
            {"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": "call_img", "is_error": true, "content": [
                    {"type": "text", "text": "screenshot failed"},
                    {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "AA=="}}
                ]}
            ]}
        ]
    });
    let ct = client
        .post(format!("{base}/v1/messages/count_tokens"))
        .header("x-api-key", token)
        .json(&mm_req)
        .send()
        .await
        .unwrap();
    assert_eq!(ct.headers()["x-claude-bridge-token-count"], "estimated-fallback");
    let _ = rx.recv().await.unwrap();

    let msg_res = client
        .post(format!("{base}/v1/messages"))
        .header("x-api-key", token)
        .json(&mm_req)
        .send()
        .await
        .unwrap();
    assert_eq!(msg_res.status(), StatusCode::OK);
    let msg_val: Value = msg_res.json().await.unwrap();
    assert_eq!(msg_val["stop_reason"], "max_tokens");
    let up_mm = rx.recv().await.unwrap();
    // Verify multimodal error tool_result translated with [tool_error] prefix + input_image!
    let tool_out_item = up_mm["input"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["type"] == "function_call_output")
        .unwrap();
    assert_eq!(tool_out_item["output"][0]["text"], "[tool_error]");
    assert_eq!(tool_out_item["output"][2]["type"], "input_image");

    let diag: Value = client
        .get(format!("{base}/admin/openai/diagnostics"))
        .bearer_auth(token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let latest_flags = diag["recent"][0]["diagnostic_flags"].as_array().unwrap();
    assert!(latest_flags.contains(&json!("reasoning_exhausted_budget")));
    assert!(latest_flags.contains(&json!("empty_visible_output")));
    assert_eq!(diag["summary"]["token_count_sources"]["estimated_fallback"], 1);
    // Incomplete response MUST NOT enter continuation cache!
    assert!(state.openai_continuations.read().unwrap().entries.is_empty());

    bridge_task.abort();
    up_task.abort();
    let _ = fs::remove_dir_all(&temp);
}
