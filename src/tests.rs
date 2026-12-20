use super::*;
use axum::http::HeaderValue;

#[tokio::test]
async fn upstream_idle_timeout_ends_stalls_and_preserves_available_chunks() {
    use futures_util::StreamExt;
    let source = futures_util::stream::iter([Ok::<_, std::io::Error>("first")])
        .chain(futures_util::stream::pending());
    let mut stream = Box::pin(upstream_with_idle_timeout(source, Duration::from_millis(10)));
    assert_eq!(stream.next().await.unwrap().unwrap(), "first");
    assert_eq!(stream.next().await.unwrap().unwrap_err().kind(), std::io::ErrorKind::TimedOut);
    assert!(stream.next().await.is_none());
    let source = futures_util::stream::iter([Ok::<_, std::io::Error>("one"), Ok("two")]);
    let chunks: Vec<_> = upstream_with_idle_timeout(source, Duration::from_secs(1)).collect().await;
    assert_eq!(chunks.into_iter().collect::<Result<Vec<_>, _>>().unwrap(), ["one", "two"]);
}

pub(crate) async fn sse_values(events: Vec<axum::response::sse::Event>) -> Vec<Value> {
    let stream = futures_util::stream::iter(events.into_iter().map(Ok::<_, std::convert::Infallible>));
    let response = axum::response::sse::Sse::new(stream).into_response();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap();
    std::str::from_utf8(&bytes).unwrap().lines()
        .filter_map(|line| line.strip_prefix("data: "))
        .map(|data| serde_json::from_str(data).unwrap()).collect()
}

#[tokio::test]
async fn reload_refreshes_proxy_and_keeps_routing_when_a_profile_is_invalid() {
    let directory = env::temp_dir().join(format!("bridge-reload-test-{}", Uuid::new_v4()));
    let providers = directory.join("providers");
    let settings = directory.join("settings");
    fs::create_dir_all(&providers).unwrap();
    fs::create_dir(&settings).unwrap();
    fs::write(providers.join("gemini.json"), json!({"protocol":"gemini-interactions",
        "model":"gemini-4", "base_url":"https://example.test/v1beta", "api_key":"test"}).to_string()).unwrap();
    let state_path = directory.join("state.json");
    let (shutdown_tx, _) = tokio::sync::watch::channel(false);
    let state = Arc::new(AppState {
        openai_continuations: Default::default(), openai_diagnostics: Default::default(),
        gemini_continuations: Default::default(),
        routing: RwLock::new(ProviderRoutingState { profiles:vec![], active_file:String::new(), ..Default::default() }),
        shutdown_tx, local_auth_token:"test".into(), fallback_api_key:None,
        settings_dir:settings.clone(), providers_dir:providers.clone(), bridge_state_path:state_path.clone(),
        listen:"127.0.0.1:18787".parse().unwrap(), gemini_proxy:Some("http://127.0.0.1:1080".into()),
        admin_state_lock:Default::default(), deep_probe_in_flight:Default::default(),
    });
    for (saved, expected) in [
        (json!({"gemini_proxy":"http://127.0.0.1:1081"}), Some("http://127.0.0.1:1081")),
        (json!({"gemini_proxy":null}), None),
        (json!({}), Some("http://127.0.0.1:1080")),
    ] {
        fs::write(&state_path, saved.to_string()).unwrap();
        assert_eq!(admin_reload_profiles(State(state.clone())).await.status(), StatusCode::OK);
        assert_eq!(active_provider_profile(&state).unwrap().proxy_url.as_deref(), expected);
    }
    fs::write(providers.join("broken.json"), "invalid JSON").unwrap();
    assert_eq!(admin_reload_profiles(State(state.clone())).await.status(), StatusCode::BAD_REQUEST);
    assert_eq!(active_provider_profile(&state).unwrap().file_name, "gemini.json");
    for path in [providers.join("gemini.json"), providers.join("broken.json"), state_path] {
        fs::remove_file(path).unwrap();
    }
    fs::remove_dir(providers).unwrap();
    fs::remove_dir(settings).unwrap();
    fs::remove_dir(directory).unwrap();
}

#[test]
fn openai_root_urls_and_mixed_case_auth_are_supported() {
    for (base, expected) in [
        ("https://example.test", "/v1/responses"),
        ("https://example.test/v1", "/v1/responses"),
        ("https://example.test/gateway/v2", "/gateway/v2/responses"),
    ] {
        let config = json!({"protocol":"openai-responses", "base_url":base,
            "model":"demo", "api_key":"test", "auth_scheme":"Bearer"});
        let profile = parse_profile("test.json".into(), config.as_object().unwrap(),
            "127.0.0.1:18787".parse().unwrap(), None).unwrap().unwrap();
        assert_eq!(profile.credential_header, "authorization");
        assert_eq!(forward_url(&profile, &"/v1/responses".parse().unwrap()).unwrap().path(), expected);
    }
}

#[test]
fn openai_messages_preserves_refusals_and_incomplete_results() {
    let chat = |msg: Value, reason: &str| {
        openai_messages::translate_chat_response("model", &json!({
            "choices": [{"message": msg, "finish_reason": reason}]
        })).unwrap()
    };
    let refusal = chat(json!({"role":"assistant","content":null,"refusal":"Cannot comply"}), "stop");
    assert_eq!(refusal["stop_reason"], "refusal");
    assert_eq!(refusal["content"][0]["text"], "Cannot comply");
    let tool = json!({"id":"call1","type":"function","function":{"name":"read","arguments":"{}"}});
    let truncated = chat(json!({"role":"assistant","tool_calls":[tool]}), "length");
    assert_eq!(truncated["stop_reason"], "max_tokens");

    let incomplete = json!({
        "status":"incomplete", "incomplete_details":{"reason":"max_output_tokens"},
        "output":[{"type":"function_call","call_id":"call1","name":"read","arguments":"{}"}]
    });
    let message = openai_messages::translate_responses_response("model", &incomplete).unwrap();
    assert_eq!(message["stop_reason"], "max_tokens");
    for malformed in [json!({}), json!({"status":"in_progress","output":[]})] {
        assert!(openai_messages::translate_responses_response("model", &malformed).is_err());
    }

    let echoed = br#"{"choices":[{"message":{"role":"user","content":"Reply OK"}}]}"#;
    assert!(validate_probe_response("/v1/chat/completions", StatusCode::OK, echoed).is_err());
}

#[test]
fn local_auth_accepts_only_the_configured_token() {
    let expected = "test-local-token-that-is-long-enough-1234567890";

    let mut bearer_headers = HeaderMap::new();
    bearer_headers.insert(
        AUTHORIZATION,
        HeaderValue::from_static("Bearer test-local-token-that-is-long-enough-1234567890"),
    );
    assert!(local_request_authorized(&bearer_headers, expected));

    let mut api_key_headers = HeaderMap::new();
    api_key_headers.insert(
        "x-api-key",
        HeaderValue::from_static("test-local-token-that-is-long-enough-1234567890"),
    );
    assert!(local_request_authorized(&api_key_headers, expected));

    let mut wrong_headers = HeaderMap::new();
    wrong_headers.insert(AUTHORIZATION, HeaderValue::from_static("Bearer wrong"));
    assert!(!local_request_authorized(&wrong_headers, expected));
    assert!(!local_request_authorized(&HeaderMap::new(), expected));
}

#[test]
fn bridge_listen_address_must_be_loopback() {
    assert!(validate_loopback_listen("127.0.0.1:18787").is_ok());
    assert!(validate_loopback_listen("[::1]:18787").is_ok());
    assert!(validate_loopback_listen("0.0.0.0:18787").is_err());
    assert!(validate_loopback_listen("192.168.1.20:18787").is_err());
}

#[tokio::test]
async fn graceful_shutdown_timeout_bounds_pending_server_completion() {
    let pending = std::future::pending::<Result<(), &'static str>>();
    tokio::pin!(pending);
    let error = finish_server_with_timeout(pending.as_mut(), Duration::from_millis(1))
        .await
        .unwrap_err();
    assert!(error.contains("graceful shutdown timed out"));
}

#[test]
fn profiles_resolve_native_urls_and_retire_old_transports() {
    let listen = "127.0.0.1:18787".parse().unwrap();
    for protocol in ["codex", "antigravity-ls", "local-gemini"] {
        let json = json!({"protocol":protocol});
        assert!(parse_profile(
            "retired.json".into(),
            json.as_object().unwrap(),
            listen,
            None
        )
        .unwrap()
        .is_none());
    }
    let json = json!({"protocol":"openai-responses","model":"demo","api_key":"demo","base_url":"https://example.test/gateway/v2","endpoint":"https://example.test/custom/res?api-version=42"});
    let p = parse_profile("demo.json".into(), json.as_object().unwrap(), listen, None)
        .unwrap()
        .unwrap();
    for (path, expected) in [
        (
            "/v1/responses/id?stream=true&api-version=other",
            "https://example.test/custom/res/id?api-version=42&stream=true",
        ),
        (
            "/v1/files?q=a%20b&q=c",
            "https://example.test/gateway/v2/files?q=a%20b&q=c",
        ),
        (
            "/v1/chat/completions",
            "https://example.test/gateway/v2/chat/completions",
        ),
    ] {
        assert_eq!(
            forward_url(&p, &path.parse().unwrap()).unwrap().as_str(),
            expected
        );
    }
}

async fn serve_test(app: Router) -> (SocketAddr, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    (
        address,
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() }),
    )
}

#[tokio::test]
async fn gemini_effort_restores_old_state_and_reaches_interactions_without_changing_openai() {
    let (tx, mut rx) = tokio::sync::mpsc::channel(4);
    let mock = Router::new().route("/v1beta/interactions", post(move |Json(body): Json<Value>| {
        let tx = tx.clone();
        async move {
            tx.send(body).await.unwrap();
            (StatusCode::BAD_REQUEST, Json(json!({"error":{"message":"fixture complete"}})))
        }
    }));
    let (upstream, mock_task) = serve_test(mock).await;
    let dir = env::temp_dir().join(format!("gemini-effort-{}", Uuid::new_v4()));
    let settings = dir.join("settings");
    fs::create_dir_all(&settings).unwrap();
    let state_path = settings.join("state");
    fs::write(&state_path, json!({"active_profile":"neon.json","gemini_thinking_level":"high",
        "openai_reasoning_efforts":{"openai.json":"low"}}).to_string()).unwrap();
    for (file, model, protocol) in [
        ("neon","gemini-4-neon","gemini"),
        ("carbon","gemini-4-carbon","gemini-interactions"),
        ("hydrogen","gemini-4-hydrogen","gemini-interactions"),
        ("openai","test","openai-responses"),
    ] {
        let mut p = json!({"model":model,"protocol":protocol,"base_url":format!("http://{upstream}/v1beta"),"api_key":"fixture"});
        if file == "hydrogen" { p["reasoning_effort"] = json!("low"); }
        fs::write(dir.join(format!("{file}.json")), p.to_string()).unwrap();
    }
    let listen = "127.0.0.1:18787".parse().unwrap();
    let mut profiles = load_profiles(&dir, &settings, listen, None).unwrap();
    let active_file = restore_profile_settings(&mut profiles, &state_path);
    let (shutdown_tx, _) = tokio::sync::watch::channel(false);
    let state = Arc::new(AppState {
        openai_continuations: Default::default(),
        openai_diagnostics: Default::default(),
        gemini_continuations: Default::default(), routing: RwLock::new(ProviderRoutingState {profiles, active_file, ..Default::default()}),
        listen, local_auth_token:"test".into(), fallback_api_key:None, settings_dir:settings,
        providers_dir:dir.clone(), bridge_state_path:state_path.clone(), shutdown_tx,
        gemini_proxy:None, admin_state_lock:Default::default(), deep_probe_in_flight:Default::default(),
    });
    let (bridge, task) = serve_test(native_router(state)).await;
    let client = Client::builder().no_proxy().build().unwrap();
    let send = |path: &str, body: Value| client.post(format!("http://{bridge}{path}")).bearer_auth("test").json(&body).send();
    let status: Value = client.get(format!("http://{bridge}/admin/status")).bearer_auth("test").send().await.unwrap().json().await.unwrap();
    assert_eq!(status["gemini_thinking_level"], "high");
    assert_eq!(status["gemini_thinking_choices"], json!(["default","low","medium","high","xhigh"]));
    send("/admin/gemini-thinking-level", json!({"level":"xhigh"})).await.unwrap().error_for_status().unwrap();
    send("/admin/reload-profiles", json!({})).await.unwrap().error_for_status().unwrap();
    for (file, effort) in [("carbon.json","xhigh"), ("hydrogen.json","medium")] {
        assert_eq!(send("/admin/profiles/reasoning-effort", json!({"file":file,"effort":effort})).await.unwrap().status(), StatusCode::BAD_REQUEST);
    }
    for (file, expected) in [("neon.json","xhigh"), ("carbon.json","high"), ("hydrogen.json","low")] {
        let selected: Value = send("/admin/active-profile", json!({"file":file})).await.unwrap().json().await.unwrap();
        assert_eq!(selected["active_profile"]["reasoning_effort"], expected);
        let reply = send("/v1/messages", json!({"model":"claude","thinking":{"type":"disabled"},
            "max_tokens":64,"messages":[{"role":"user","content":"test"}]})).await.unwrap();
        assert_eq!(reply.status(), StatusCode::BAD_REQUEST);
        let wire = rx.try_recv().expect("adapter must reach the Interactions upstream");
        assert_eq!(wire["generation_config"]["thinking_level"], expected);
        assert!(wire.get("reasoning_effort").is_none());
    }
    let data = read_state_object(&state_path);
    assert_eq!(data["gemini_thinking_level"], "xhigh");
    assert_eq!(data["openai_reasoning_efforts"]["openai.json"], "low");
    send("/admin/active-profile", json!({"file":"neon.json"})).await.unwrap().error_for_status().unwrap();
    send("/admin/gemini-thinking-level", json!({"level":"default"})).await.unwrap().error_for_status().unwrap();
    send("/admin/reload-profiles", json!({})).await.unwrap().error_for_status().unwrap();
    let status: Value = client.get(format!("http://{bridge}/admin/status")).bearer_auth("test").send().await.unwrap().json().await.unwrap();
    assert_eq!(status["gemini_thinking_level"], "default");
    assert!(read_state_object(&state_path)["gemini_thinking_level"].is_null());
    for (thinking, effort, expected) in [
        (json!({"type":"disabled"}), "high", "low"),
        (json!({"type":"adaptive"}), "medium", "medium"),
        (Value::Null, "invalid", "high"),
    ] {
        send("/v1/messages", json!({"model":"claude","thinking":thinking,
            "output_config":{"effort":effort},"max_tokens":64,
            "messages":[{"role":"user","content":"test"}]})).await.unwrap();
        assert_eq!(rx.try_recv().unwrap()["generation_config"]["thinking_level"], expected);
    }
    task.abort();
    mock_task.abort();
    fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn production_router_forwards_native_requests_and_rejects_removed_paths() {
    let (seen_tx, mut seen_rx) = tokio::sync::mpsc::channel(16);
    let mock = Router::new().fallback(move |request: Request| {
        let seen_tx = seen_tx.clone();
        async move {
            let (parts, body) = request.into_parts();
            let bytes = axum::body::to_bytes(body, 16 * 1024 * 1024).await.unwrap();
            seen_tx.send((parts, bytes)).await.unwrap();
            (
                StatusCode::TOO_MANY_REQUESTS,
                [
                    ("content-type", "text/plain"),
                    ("retry-after", "7"),
                    ("x-request-id", "up-id"),
                ],
                "upstream rate limit",
            )
        }
    });
    let (upstream, mock_task) = serve_test(mock).await;
    let dir = env::temp_dir().join(format!("native-bridge-{}", Uuid::new_v4()));
    fs::create_dir(&dir).unwrap();
    let listen = "127.0.0.1:18787".parse().unwrap();
    for (name, protocol, prefix) in [
        ("a", "openai", "/gateway/v2"),
        ("b", "gemini", "/google/v1beta"),
        ("c", "anthropic", "/claude"),
    ] {
        let p = json!({"protocol":protocol,"model":"model","api_key":"provider-key","base_url":format!("http://{upstream}{prefix}")});
        fs::write(dir.join(format!("{name}.json")), p.to_string()).unwrap();
    }
    let settings = dir.join("settings");
    fs::create_dir(&settings).unwrap();
    let (shutdown_tx, _) = tokio::sync::watch::channel(false);
    let state = Arc::new(AppState {
        openai_continuations: Default::default(),
        openai_diagnostics: Default::default(),
        gemini_continuations: Default::default(),
        routing: RwLock::new(ProviderRoutingState {
            profiles: load_profiles(&dir, &settings, listen, None).unwrap(),
            active_file: "a.json".into(),
            ..Default::default()
        }),
        listen,
        local_auth_token: "local-test-token".into(),
        fallback_api_key: None,
        settings_dir: settings.clone(),
        providers_dir: dir.clone(),
        bridge_state_path: settings.join("state"),
        shutdown_tx,
        gemini_proxy: None,
        admin_state_lock: Default::default(), deep_probe_in_flight: Default::default(),
    });
    let (bridge, task) = serve_test(native_router(state.clone())).await;
    let base = format!("http://{bridge}");
    let client = Client::builder().no_proxy().build().unwrap();
    let payload = b"{ \"model\": \"as-supplied\", \"tools\": [], \"stream\": true }";
    for (name, path, auth, target, provider_auth) in [
        (
            "a",
            "/v1/responses",
            "authorization",
            "/gateway/v2/responses",
            "authorization",
        ),
        (
            "a",
            "/v1/chat/completions",
            "authorization",
            "/gateway/v2/chat/completions",
            "authorization",
        ),
        (
            "b",
            "/v1beta/models/demo:streamGenerateContent?alt=sse&key=local-test-token",
            "query",
            "/google/v1beta/models/demo:streamGenerateContent?alt=sse",
            "x-goog-api-key",
        ),
        (
            "b",
            "/v1beta/interactions",
            "x-goog-api-key",
            "/google/v1beta/interactions",
            "x-goog-api-key",
        ),
        (
            "c",
            "/v1/messages?beta=true",
            "x-api-key",
            "/claude/v1/messages?beta=true",
            "x-api-key",
        ),
        (
            "c",
            "/v1/messages/count_tokens",
            "x-api-key",
            "/claude/v1/messages/count_tokens",
            "x-api-key",
        ),
    ] {
        let r = client
            .post(format!("{base}/admin/active-profile"))
            .bearer_auth("local-test-token")
            .json(&json!({"file":format!("{name}.json")}))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::OK);
        let mut call = client
            .post(format!("{base}{path}"))
            .header("content-type", "application/json")
            .header("x-client-request-id", "requested")
            .body(&payload[..]);
        call = match auth {
            "authorization" => call.bearer_auth("local-test-token"),
            "query" => call,
            _ => call.header(auth, "local-test-token"),
        };
        let r = call.send().await.unwrap();
        assert_eq!(r.status(), 429);
        assert_eq!(r.headers()["retry-after"], "7");
        assert_eq!(r.headers()["x-request-id"], "up-id");
        assert_eq!(r.text().await.unwrap(), "upstream rate limit");
        let (request, bytes) = seen_rx.recv().await.unwrap();
        assert_eq!(request.uri.path_and_query().unwrap().as_str(), target);
        assert_eq!(bytes.as_ref(), payload);
        assert_eq!(request.headers["x-client-request-id"], "requested");
        assert_eq!(
            request.headers[provider_auth],
            if provider_auth == "authorization" {
                "Bearer provider-key"
            } else {
                "provider-key"
            }
        );
        assert!(request
            .headers
            .values()
            .all(|v| !v.as_bytes().ends_with(b"local-test-token")));
    }
    let mismatch = client
        .post(format!("{base}/v1/responses"))
        .bearer_auth("local-test-token")
        .send()
        .await
        .unwrap();
    assert_eq!(mismatch.status(), StatusCode::BAD_REQUEST);
    for path in [
        "/mcp",
        "/admin/ls/model",
        "/admin/reasoning-effort",
        "/v1beta/openai/chat/completions",
        "/anything",
    ] {
        assert_eq!(
            client
                .post(format!("{base}{path}"))
                .bearer_auth("local-test-token")
                .send()
                .await
                .unwrap()
                .status(),
            404
        );
    }
    for path in ["/admin/profiles", "/v1/models", "/v1/messages"] {
        assert_eq!(
            client
                .get(format!("{base}{path}"))
                .send()
                .await
                .unwrap()
                .status(),
            401
        );
    }
    assert!(seen_rx.try_recv().is_err());
    assert_eq!(
        client
            .get(format!("{base}/health"))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    fs::write(dir.join("retired.json"), r#"{"protocol":"codex"}"#).unwrap();
    let reload = client
        .post(format!("{base}/admin/reload-profiles"))
        .bearer_auth("local-test-token")
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(reload["profile_count"], 3);
    assert_eq!(
        restore_profile_settings(
            &mut state.routing.read().unwrap().profiles.clone(),
            &state.bridge_state_path
        ),
        "c.json"
    );
    task.abort();
    mock_task.abort();
    fs::remove_dir_all(&dir).unwrap();
}

#[tokio::test]
async fn native_resource_routing_handles_shared_skills_chatkit_colon_ids_and_gemini_actions() {
    let (seen_tx, mut seen_rx) = tokio::sync::mpsc::channel(32);
    let mock = Router::new().fallback(move |request: Request| {
        let seen_tx = seen_tx.clone();
        async move {
            let (parts, body) = request.into_parts();
            let bytes = axum::body::to_bytes(body, 1024 * 1024).await.unwrap();
            let path = parts
                .uri
                .path_and_query()
                .map(|pq| pq.as_str().to_string())
                .unwrap_or_default();
            seen_tx.send((parts, bytes)).await.unwrap();
            Json(json!({"forwarded_path": path}))
        }
    });
    let (upstream, mock_task) = serve_test(mock).await;
    let dir = env::temp_dir().join(format!("native-routing-{}", Uuid::new_v4()));
    fs::create_dir(&dir).unwrap();
    let listen = "127.0.0.1:18787".parse().unwrap();
    fs::write(
        dir.join("openai.json"),
        json!({
            "protocol": "openai-responses",
            "model": "gpt-5",
            "api_key": "openai-upstream-key",
            "base_url": format!("http://{upstream}/oa/v1"),
            "endpoint": format!("http://{upstream}/oa-custom/responses?api-version=2025")
        })
        .to_string(),
    )
    .unwrap();
    fs::write(
        dir.join("anthropic.json"),
        json!({
            "protocol": "anthropic",
            "model": "claude-sonnet",
            "api_key": "anthropic-upstream-key",
            "base_url": format!("http://{upstream}/cl")
        })
        .to_string(),
    )
    .unwrap();
    fs::write(
        dir.join("gemini.json"),
        json!({
            "protocol": "gemini",
            "model": "gemini-2.5-pro",
            "api_key": "gemini-upstream-key",
            "base_url": format!("http://{upstream}/gm/v1beta")
        })
        .to_string(),
    )
    .unwrap();
    let settings = dir.join("settings");
    fs::create_dir(&settings).unwrap();
    let (shutdown_tx, _) = tokio::sync::watch::channel(false);
    let state = Arc::new(AppState {
        openai_continuations: Default::default(),
        openai_diagnostics: Default::default(),
        gemini_continuations: Default::default(),
        routing: RwLock::new(ProviderRoutingState {
            profiles: load_profiles(&dir, &settings, listen, None).unwrap(),
            active_file: "openai.json".into(),
            ..Default::default()
        }),
        listen,
        local_auth_token: "local-test-token-12345678901234567890".into(),
        fallback_api_key: None,
        settings_dir: settings.clone(),
        providers_dir: dir.clone(),
        bridge_state_path: settings.join("state"),
        shutdown_tx,
        gemini_proxy: None,
        admin_state_lock: Default::default(), deep_probe_in_flight: Default::default(),
    });
    let (bridge, task) = serve_test(native_router(state)).await;
    let base = format!("http://{bridge}");
    let client = Client::builder().no_proxy().build().unwrap();
    let token = "local-test-token-12345678901234567890";

    let activate = |file: &'static str| {
        let client = client.clone();
        let base = base.clone();
        async move {
            let r = client
                .post(format!("{base}/admin/active-profile"))
                .bearer_auth(token)
                .json(&json!({"file": file}))
                .send()
                .await
                .unwrap();
            assert_eq!(r.status(), StatusCode::OK);
        }
    };

    // 1. OpenAI profile: previously failed cases must now forward to OpenAI upstream.
    activate("openai.json").await;
    let res = client
        .get(format!("{base}/v1/skills?limit=10"))
        .bearer_auth(token)
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let (parts, _) = seen_rx.recv().await.unwrap();
    assert_eq!(
        parts.uri.path_and_query().unwrap().as_str(),
        "/oa/v1/skills?limit=10"
    );
    assert_eq!(parts.headers["authorization"], "Bearer openai-upstream-key");

    let res = client
        .post(format!("{base}/v1/chatkit/sessions"))
        .bearer_auth(token)
        .json(&json!({"workflow": {"id": "wf_1"}}))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let (parts, _) = seen_rx.recv().await.unwrap();
    assert_eq!(
        parts.uri.path_and_query().unwrap().as_str(),
        "/oa/v1/chatkit/sessions"
    );

    let checkpoint_path =
        "/v1/fine_tuning/checkpoints/ft:gpt-4o-mini-2024-07-18:my-org::8abc123/permissions?limit=5";
    let res = client
        .get(format!("{base}{checkpoint_path}"))
        .bearer_auth(token)
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let (parts, _) = seen_rx.recv().await.unwrap();
    assert_eq!(
        parts.uri.path_and_query().unwrap().as_str(),
        "/oa/v1/fine_tuning/checkpoints/ft:gpt-4o-mini-2024-07-18:my-org::8abc123/permissions?limit=5"
    );

    // OpenAI fine-tuned model ID with colons still routes to OpenAI.
    let res = client
        .get(format!(
            "{base}/v1/models/ft:gpt-4o-mini-2024-07-18:my-org::8abc123"
        ))
        .bearer_auth(token)
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let (parts, _) = seen_rx.recv().await.unwrap();
    assert_eq!(
        parts.uri.path_and_query().unwrap().as_str(),
        "/oa/v1/models/ft:gpt-4o-mini-2024-07-18:my-org::8abc123"
    );

    // Endpoint override still applies to creation_path (/v1/responses) and preserves fixed query.
    let res = client
        .post(format!("{base}/v1/responses?stream=false"))
        .bearer_auth(token)
        .json(&json!({"model": "gpt-5", "input": "hi"}))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let (parts, _) = seen_rx.recv().await.unwrap();
    assert_eq!(
        parts.uri.path_and_query().unwrap().as_str(),
        "/oa-custom/responses?api-version=2025&stream=false"
    );

    // Negative: Gemini model action while OpenAI is active must NOT go to OpenAI.
    let res = client
        .post(format!("{base}/v1/models/gemini-2.5-pro:generateContent"))
        .bearer_auth(token)
        .json(&json!({"contents": []}))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);

    // Negative: path traversal remains blocked.
    let res = client
        .get(format!("{base}/v1/skills/..%2fsecrets"))
        .bearer_auth(token)
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);

    // 2. Anthropic profile: GET /v1/skills must route to Anthropic upstream, chatkit rejected.
    activate("anthropic.json").await;
    let res = client
        .get(format!("{base}/v1/skills"))
        .header("x-api-key", token)
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let (parts, _) = seen_rx.recv().await.unwrap();
    assert_eq!(
        parts.uri.path_and_query().unwrap().as_str(),
        "/cl/v1/skills"
    );
    assert_eq!(parts.headers["x-api-key"], "anthropic-upstream-key");
    assert_eq!(parts.headers["anthropic-version"], "2023-06-01");

    let res = client
        .post(format!("{base}/v1/chatkit/sessions"))
        .header("x-api-key", token)
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);

    // 3. Gemini profile: Gemini model actions on both /v1 and /v1beta route to Gemini upstream; /v1/skills rejected.
    activate("gemini.json").await;
    for path in [
        "/v1/models/gemini-2.5-pro:generateContent",
        "/v1beta/models/gemini-2.5-pro:streamGenerateContent?alt=sse",
    ] {
        let res = client
            .post(format!("{base}{path}"))
            .header("x-goog-api-key", token)
            .json(&json!({"contents": []}))
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let (parts, _) = seen_rx.recv().await.unwrap();
        assert_eq!(
            parts.uri.path_and_query().unwrap().as_str(),
            format!("/gm{path}")
        );
        assert_eq!(parts.headers["x-goog-api-key"], "gemini-upstream-key");
    }

    let res = client
        .get(format!("{base}/v1/skills"))
        .bearer_auth(token)
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);
    assert!(seen_rx.try_recv().is_err());

    task.abort();
    mock_task.abort();
    fs::remove_dir_all(&dir).unwrap();
}

#[tokio::test]
async fn admin_profile_test_validates_consumable_output_and_reports_transport() {
    let mode = Arc::new(RwLock::new("ok".to_string()));
    let mode_clone = mode.clone();
    let mock = Router::new().fallback(move |request: Request| {
        let mode = mode_clone.clone();
        async move {
            let path = request.uri().path().to_string();
            let current = mode.read().unwrap().clone();
            match (path.as_str(), current.as_str()) {
                ("/v1/chat/completions", "ok") => (
                    StatusCode::OK,
                    Json(json!({
                        "id": "chatcmpl_1",
                        "object": "chat.completion",
                        "choices": [{
                            "index": 0,
                            "message": {"role": "assistant", "content": "OK"},
                            "finish_reason": "stop"
                        }]
                    })),
                ),
                ("/v1/chat/completions", "empty_choices") => (
                    StatusCode::OK,
                    Json(json!({
                        "id": "chatcmpl_empty",
                        "object": "chat.completion",
                        "choices": []
                    })),
                ),
                ("/v1/chat/completions", "empty_content") => (
                    StatusCode::OK,
                    Json(json!({
                        "id": "chatcmpl_blank",
                        "object": "chat.completion",
                        "choices": [{
                            "index": 0,
                            "message": {"role": "assistant", "content": "   "},
                            "finish_reason": "stop"
                        }]
                    })),
                ),
                ("/v1/chat/completions", "auth_error") => (
                    StatusCode::UNAUTHORIZED,
                    Json(json!({"error": {"message": "Invalid API key provided"}})),
                ),
                ("/v1/responses", "ok") => (
                    StatusCode::OK,
                    Json(json!({
                        "id": "resp_1",
                        "object": "response",
                        "status": "completed",
                        "error": null,
                        "output": [{
                            "type": "message",
                            "role": "assistant",
                            "content": [{"type": "output_text", "text": "OK"}]
                        }]
                    })),
                ),
                ("/v1/responses", "failed") => (
                    StatusCode::OK,
                    Json(json!({
                        "id": "resp_failed",
                        "object": "response",
                        "status": "failed",
                        "error": {"code": "server_error", "message": "upstream engine failed"},
                        "output": []
                    })),
                ),
                ("/v1/responses", "incomplete") => (
                    StatusCode::OK,
                    Json(json!({
                        "id": "resp_inc",
                        "object": "response",
                        "status": "incomplete",
                        "incomplete_details": {"reason": "max_output_tokens"},
                        "error": null,
                        "output": []
                    })),
                ),
                ("/v1/responses", "empty_output") => (
                    StatusCode::OK,
                    Json(json!({
                        "id": "resp_empty",
                        "object": "response",
                        "status": "completed",
                        "error": null,
                        "output": []
                    })),
                ),
                _ => (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(json!({"error": {"message": "unexpected test case"}})),
                ),
            }
        }
    });
    let (upstream, mock_task) = serve_test(mock).await;
    let dir = env::temp_dir().join(format!("admin-probe-{}", Uuid::new_v4()));
    fs::create_dir(&dir).unwrap();
    let listen = "127.0.0.1:18787".parse().unwrap();
    fs::write(
        dir.join("chat.json"),
        json!({
            "protocol": "openai",
            "model": "gpt-4o",
            "api_key": "k",
            "base_url": format!("http://{upstream}/v1")
        })
        .to_string(),
    )
    .unwrap();
    fs::write(
        dir.join("resp.json"),
        json!({
            "protocol": "openai-responses",
            "model": "gpt-5",
            "api_key": "k",
            "base_url": format!("http://{upstream}/v1")
        })
        .to_string(),
    )
    .unwrap();
    let settings = dir.join("settings");
    fs::create_dir(&settings).unwrap();
    let (shutdown_tx, _) = tokio::sync::watch::channel(false);
    let token = "local-probe-token-12345678901234567890";
    let state = Arc::new(AppState {
        openai_continuations: Default::default(),
        openai_diagnostics: Default::default(),
        gemini_continuations: Default::default(),
        routing: RwLock::new(ProviderRoutingState {
            profiles: load_profiles(&dir, &settings, listen, None).unwrap(),
            active_file: "chat.json".into(),
            ..Default::default()
        }),
        listen,
        local_auth_token: token.into(),
        fallback_api_key: None,
        settings_dir: settings.clone(),
        providers_dir: dir.clone(),
        bridge_state_path: settings.join("state"),
        shutdown_tx,
        gemini_proxy: None,
        admin_state_lock: Default::default(), deep_probe_in_flight: Default::default(),
    });
    let (bridge, task) = serve_test(native_router(state)).await;
    let base = format!("http://{bridge}");
    let client = Client::builder().no_proxy().build().unwrap();

    // Profiles list reports distinct openai-chat vs openai-responses transport.
    let list: Value = client
        .get(format!("{base}/admin/profiles"))
        .bearer_auth(token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let transports: Vec<_> = list["profiles"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| (p["file"].as_str().unwrap(), p["transport"].as_str().unwrap()))
        .collect();
    assert!(transports.contains(&("chat.json", "openai-chat")));
    assert!(transports.contains(&("resp.json", "openai-responses")));

    let run_probe = |file: &'static str, case: &'static str| {
        let client = client.clone();
        let base = base.clone();
        let mode = mode.clone();
        async move {
            *mode.write().unwrap() = case.to_string();
            client
                .post(format!("{base}/admin/profiles/test"))
                .bearer_auth(token)
                .json(&json!({"file": file}))
                .send()
                .await
                .unwrap()
                .json::<Value>()
                .await
                .unwrap()
        }
    };

    // Chat OK
    let res = run_probe("chat.json", "ok").await;
    assert_eq!(res["status"], "ok");
    assert_eq!(res["transport"], "openai-chat");
    assert_eq!(res["probe_endpoint"], "/v1/chat/completions");
    assert_eq!(res["reply_preview"], "OK");
    assert!(res["error"].is_null());

    // Chat empty choices
    let res = run_probe("chat.json", "empty_choices").await;
    assert_eq!(res["status"], "error");
    assert_eq!(res["transport"], "openai-chat");
    assert_eq!(res["error"]["stage"], "response");
    assert!(res["error"]["message"]
        .as_str()
        .unwrap()
        .contains("empty choices"));

    // Chat empty content
    let res = run_probe("chat.json", "empty_content").await;
    assert_eq!(res["status"], "error");
    assert_eq!(res["error"]["stage"], "response");
    assert!(res["error"]["message"]
        .as_str()
        .unwrap()
        .contains("no consumable assistant text"));

    // Chat upstream 401
    let res = run_probe("chat.json", "auth_error").await;
    assert_eq!(res["status"], "error");
    assert_eq!(res["upstream_status"], 401);
    assert_eq!(res["error"]["stage"], "auth");
    assert!(res["error"]["message"]
        .as_str()
        .unwrap()
        .contains("Invalid API key"));

    // Responses OK
    let res = run_probe("resp.json", "ok").await;
    assert_eq!(res["status"], "ok");
    assert_eq!(res["transport"], "openai-responses");
    assert_eq!(res["probe_endpoint"], "/v1/responses");
    assert_eq!(res["reply_preview"], "OK");

    // Responses failed
    let res = run_probe("resp.json", "failed").await;
    assert_eq!(res["status"], "error");
    assert_eq!(res["transport"], "openai-responses");
    assert_eq!(res["error"]["stage"], "response");
    assert!(res["error"]["message"]
        .as_str()
        .unwrap()
        .contains("upstream engine failed"));

    // Responses incomplete
    let res = run_probe("resp.json", "incomplete").await;
    assert_eq!(res["status"], "error");
    assert_eq!(res["error"]["stage"], "response");
    assert!(res["error"]["message"]
        .as_str()
        .unwrap()
        .contains("incomplete (max_output_tokens)"));

    // Responses empty output
    let res = run_probe("resp.json", "empty_output").await;
    assert_eq!(res["status"], "error");
    assert_eq!(res["error"]["stage"], "response");
    assert!(res["error"]["message"]
        .as_str()
        .unwrap()
        .contains("empty assistant output"));

    task.abort();
    mock_task.abort();
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn realtime_ws_subprotocol_auth_is_scoped_and_stripped_before_upstream() {
    let token = "local-ws-secret-token-12345678901234567890";
    let mut headers = HeaderMap::new();
    headers.insert("upgrade", HeaderValue::from_static("websocket"));
    headers.insert(
        "sec-websocket-protocol",
        HeaderValue::from_str(&format!(
            "realtime, openai-insecure-api-key.{token}, openai-organization.org_demo, openai-beta.realtime-v1"
        ))
        .unwrap(),
    );

    assert!(openai_realtime_ws_subprotocol_authorized(
        Protocol::OpenAi,
        &reqwest::Method::GET,
        "/v1/realtime",
        &headers,
        token
    ));
    // Scoped: rejected on /v1/responses, non-OpenAI, wrong method, non-WS, or wrong token.
    assert!(!openai_realtime_ws_subprotocol_authorized(
        Protocol::OpenAi,
        &reqwest::Method::GET,
        "/v1/responses",
        &headers,
        token
    ));
    assert!(!openai_realtime_ws_subprotocol_authorized(
        Protocol::Anthropic,
        &reqwest::Method::GET,
        "/v1/realtime",
        &headers,
        token
    ));
    assert!(!openai_realtime_ws_subprotocol_authorized(
        Protocol::OpenAi,
        &reqwest::Method::POST,
        "/v1/realtime",
        &headers,
        token
    ));
    assert!(!openai_realtime_ws_subprotocol_authorized(
        Protocol::OpenAi,
        &reqwest::Method::GET,
        "/v1/realtime",
        &headers,
        "wrong-token-1234567890123456789012345678"
    ));

    let mut plain_http = headers.clone();
    plain_http.remove("upgrade");
    assert!(!openai_realtime_ws_subprotocol_authorized(
        Protocol::OpenAi,
        &reqwest::Method::GET,
        "/v1/realtime",
        &plain_http,
        token
    ));

    // Stripping removes local token while keeping negotiated values intact.
    strip_openai_auth_subprotocols(&mut headers);
    let forwarded = headers["sec-websocket-protocol"].to_str().unwrap();
    assert_eq!(
        forwarded,
        "realtime, openai-organization.org_demo, openai-beta.realtime-v1"
    );
    assert!(!forwarded.contains(token));
    assert!(!forwarded.contains("openai-insecure-api-key"));

    // Header is removed completely if auth subprotocol was the only value.
    let mut only_auth = HeaderMap::new();
    only_auth.insert(
        "sec-websocket-protocol",
        HeaderValue::from_str(&format!("openai-insecure-api-key.{token}")).unwrap(),
    );
    strip_openai_auth_subprotocols(&mut only_auth);
    assert!(!only_auth.contains_key("sec-websocket-protocol"));
}

fn parse_anthropic_sse_events(body: &str) -> Vec<(String, Value)> {
    let mut events = Vec::new();
    let mut current_event = String::new();
    let mut data_lines = Vec::new();
    for raw_line in body.lines() {
        let line = raw_line.trim_end_matches('\r');
        if line.is_empty() {
            if !data_lines.is_empty() {
                let data = data_lines.join("\n");
                let parsed = serde_json::from_str::<Value>(&data).unwrap_or(json!({"raw": data}));
                events.push((std::mem::take(&mut current_event), parsed));
                data_lines.clear();
            } else {
                current_event.clear();
            }
            continue;
        }
        if let Some(ev) = line.strip_prefix("event:") {
            current_event = ev.trim().to_string();
        } else if let Some(d) = line.strip_prefix("data:") {
            data_lines.push(d.strip_prefix(' ').unwrap_or(d).to_string());
        }
    }
    if !data_lines.is_empty() {
        let data = data_lines.join("\n");
        let parsed = serde_json::from_str::<Value>(&data).unwrap_or(json!({"raw": data}));
        events.push((current_event, parsed));
    }
    events
}

#[tokio::test]
async fn openai_messages_adapter_maps_chat_and_responses_and_rejects_unsupported_inputs() {
    let (seen_tx, mut seen_rx) = tokio::sync::mpsc::channel::<(String, Value)>(32);
    let fail_next = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let fail_clone = fail_next.clone();
    let mock = Router::new().fallback(move |request: Request| {
        let seen_tx = seen_tx.clone();
        let fail_next = fail_clone.clone();
        async move {
            let path = request.uri().path().to_string();
            let bytes = axum::body::to_bytes(request.into_body(), 4 * 1024 * 1024)
                .await
                .unwrap();
            let body: Value = serde_json::from_slice(&bytes).unwrap();
            seen_tx.send((path.clone(), body.clone())).await.unwrap();

            if fail_next.swap(false, std::sync::atomic::Ordering::SeqCst) {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(json!({"error": {"message": "forced upstream 500"}})),
                )
                    .into_response();
            }

            match path.as_str() {
                "/v1/responses/input_tokens" => Json(json!({
                    "object": "response.input_tokens",
                    "input_tokens": 321
                }))
                .into_response(),
                "/v1/chat/completions" => {
                    let has_tool_result = body["messages"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|m| m["role"] == "tool");
                    if !has_tool_result {
                        Json(json!({
                            "id": "chatcmpl_turn1",
                            "object": "chat.completion",
                            "model": "gpt-4o-chat",
                            "choices": [{
                                "index": 0,
                                "message": {
                                    "role": "assistant",
                                    "content": "Checking both.",
                                    "tool_calls": [
                                        {
                                            "id": "call_chat_1",
                                            "type": "function",
                                            "function": {"name": "get_weather", "arguments": "{\"city\":\"Shanghai\"}"}
                                        },
                                        {
                                            "id": "call_chat_2",
                                            "type": "function",
                                            "function": {"name": "get_time", "arguments": "{\"tz\":\"Asia/Shanghai\"}"}
                                        }
                                    ]
                                },
                                "finish_reason": "tool_calls"
                            }],
                            "usage": {"prompt_tokens": 40, "completion_tokens": 18, "prompt_tokens_details": {"cached_tokens": 5}}
                        }))
                        .into_response()
                    } else {
                        Json(json!({
                            "id": "chatcmpl_turn2",
                            "object": "chat.completion",
                            "model": "gpt-4o-chat",
                            "choices": [{
                                "index": 0,
                                "message": {"role": "assistant", "content": "Shanghai is 22C at 10:00."},
                                "finish_reason": "stop"
                            }],
                            "usage": {"prompt_tokens": 60, "completion_tokens": 12}
                        }))
                        .into_response()
                    }
                }
                "/v1/responses" => {
                    let has_tool_output = body["input"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|item| item["type"] == "function_call_output");
                    if !has_tool_output {
                        Json(json!({
                            "id": "resp_turn1",
                            "object": "response",
                            "model": "gpt-5-resp",
                            "status": "completed",
                            "error": null,
                            "output": [
                                {
                                    "type": "function_call",
                                    "id": "fc_item_1",
                                    "call_id": "call_resp_1",
                                    "name": "get_weather",
                                    "arguments": "{\"city\":\"Beijing\"}"
                                },
                                {
                                    "type": "function_call",
                                    "id": "fc_item_2",
                                    "call_id": "call_resp_2",
                                    "name": "get_time",
                                    "arguments": "{\"tz\":\"Asia/Shanghai\"}"
                                }
                            ],
                            "usage": {"input_tokens": 55, "output_tokens": 21, "input_tokens_details": {"cached_tokens": 9}}
                        }))
                        .into_response()
                    } else {
                        Json(json!({
                            "id": "resp_turn2",
                            "object": "response",
                            "model": "gpt-5-resp",
                            "status": "completed",
                            "error": null,
                            "output": [{
                                "type": "message",
                                "role": "assistant",
                                "content": [{"type": "output_text", "text": "Beijing is 19C at 10:00."}]
                            }],
                            "usage": {"input_tokens": 80, "output_tokens": 14}
                        }))
                        .into_response()
                    }
                }
                _ => StatusCode::NOT_FOUND.into_response(),
            }
        }
    });
    let (upstream, mock_task) = serve_test(mock).await;
    let dir = env::temp_dir().join(format!("openai-msg-{}", Uuid::new_v4()));
    fs::create_dir(&dir).unwrap();
    let listen = "127.0.0.1:18787".parse().unwrap();
    fs::write(
        dir.join("chat.json"),
        json!({
            "protocol": "openai-chat",
            "model": "gpt-4o-chat",
            "api_key": "chat-key",
            "base_url": format!("http://{upstream}/v1")
        })
        .to_string(),
    )
    .unwrap();
    fs::write(
        dir.join("resp.json"),
        json!({
            "protocol": "openai-responses",
            "model": "gpt-5-resp",
            "api_key": "resp-key",
            "base_url": format!("http://{upstream}/v1")
        })
        .to_string(),
    )
    .unwrap();
    let settings = dir.join("settings");
    fs::create_dir(&settings).unwrap();
    let (shutdown_tx, _) = tokio::sync::watch::channel(false);
    let token = "openai-msg-local-token-12345678901234567890";
    let state = Arc::new(AppState {
        openai_continuations: Default::default(),
        openai_diagnostics: Default::default(),
        gemini_continuations: Default::default(),
        routing: RwLock::new(ProviderRoutingState {
            profiles: load_profiles(&dir, &settings, listen, None).unwrap(),
            active_file: "chat.json".into(),
            ..Default::default()
        }),
        listen,
        local_auth_token: token.into(),
        fallback_api_key: None,
        settings_dir: settings.clone(),
        providers_dir: dir.clone(),
        bridge_state_path: settings.join("state"),
        shutdown_tx,
        gemini_proxy: None,
        admin_state_lock: Default::default(), deep_probe_in_flight: Default::default(),
    });
    let (bridge, task) = serve_test(native_router(state)).await;
    let base = format!("http://{bridge}");
    let client = Client::builder().no_proxy().build().unwrap();

    let tools = json!([
        {
            "name": "get_weather",
            "description": "Lookup weather",
            "input_schema": {"type": "object", "properties": {"city": {"type": "string"}}, "required": ["city"]}
        },
        {
            "name": "get_time",
            "description": "Lookup time",
            "strict": true,
            "input_schema": {"type": "object", "properties": {"tz": {"type": "string"}}, "required": ["tz"]}
        }
    ]);
    let turn1_req = json!({
        "model": "claude-sonnet-4-5",
        "max_tokens": 256,
        "system": [{"type": "text", "text": "Be concise.", "cache_control": {"type": "ephemeral"}}],
        "tools": tools,
        "tool_choice": {"type": "auto", "disable_parallel_tool_use": false},
        "messages": [{
            "role": "user",
            "content": [
                {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "cGl4ZWxz"}},
                {"type": "text", "text": "Check weather and time."}
            ]
        }]
    });

    // --- Chat profile: full non-streaming round-trip + count_tokens fallback + no cross-endpoint retry ---
    let set_effort = |file: &str, effort: &str| {
        client.post(format!("{base}/admin/profiles/reasoning-effort"))
            .bearer_auth(token)
            .json(&json!({"file":file,"effort":effort}))
            .send()
    };
    set_effort("chat.json", "low").await.unwrap().error_for_status().unwrap();
    set_effort("resp.json", "high").await.unwrap().error_for_status().unwrap();
    assert_eq!(set_effort("resp.json", "typo").await.unwrap().status(), StatusCode::BAD_REQUEST);
    client.post(format!("{base}/admin/reload-profiles")).bearer_auth(token)
        .send().await.unwrap().error_for_status().unwrap();
    let r1 = client
        .post(format!("{base}/v1/messages"))
        .header("x-api-key", token)
        .json(&turn1_req)
        .send()
        .await
        .unwrap();
    assert_eq!(r1.status(), StatusCode::OK);
    let m1: Value = r1.json().await.unwrap();
    assert_eq!(m1["stop_reason"], "tool_use");
    assert_eq!(m1["usage"]["input_tokens"], 35);
    assert_eq!(m1["usage"]["output_tokens"], 18);
    assert_eq!(m1["usage"]["cache_read_input_tokens"], 5);
    assert_eq!(m1["content"][1]["type"], "tool_use");
    assert_eq!(m1["content"][1]["id"], "call_chat_1");
    assert_eq!(m1["content"][2]["id"], "call_chat_2");

    let (up_path, up_body) = seen_rx.recv().await.unwrap();
    assert_eq!(up_path, "/v1/chat/completions");
    assert_eq!(up_body["model"], "gpt-4o-chat");
    assert_eq!(up_body["max_completion_tokens"], 256);
    assert_eq!(up_body["reasoning_effort"], "low");
    assert_eq!(up_body["tools"][1]["function"]["strict"], true);
    assert_eq!(up_body["messages"][0]["role"], "system");
    assert_eq!(up_body["messages"][0]["content"], "Be concise.");
    assert_eq!(
        up_body["messages"][1]["content"][0]["image_url"]["url"],
        "data:image/png;base64,cGl4ZWxz"
    );

    let chat_turn2 = json!({
        "model": "claude-sonnet-4-5",
        "max_tokens": 128,
        "tools": tools,
        "messages": [
            turn1_req["messages"][0].clone(),
            {"role": "assistant", "content": m1["content"].clone()},
            {
                "role": "user",
                "content": [
                    {"type": "tool_result", "tool_use_id": "call_chat_1", "content": "22C"},
                    {"type": "tool_result", "tool_use_id": "call_chat_2", "content": "10:00"}
                ]
            }
        ]
    });
    let r2 = client
        .post(format!("{base}/v1/messages"))
        .header("x-api-key", token)
        .json(&chat_turn2)
        .send()
        .await
        .unwrap();
    assert_eq!(r2.status(), StatusCode::OK);
    let m2: Value = r2.json().await.unwrap();
    assert_eq!(m2["stop_reason"], "end_turn");
    assert_eq!(m2["content"][0]["text"], "Shanghai is 22C at 10:00.");
    let (up_path2, up_body2) = seen_rx.recv().await.unwrap();
    assert_eq!(up_path2, "/v1/chat/completions");
    assert_eq!(up_body2["messages"][2]["role"], "tool");
    assert_eq!(up_body2["messages"][2]["tool_call_id"], "call_chat_1");
    assert_eq!(up_body2["messages"][3]["tool_call_id"], "call_chat_2");

    // Chat count_tokens uses identifiable estimated-fallback.
    let chat_ct = client
        .post(format!("{base}/v1/messages/count_tokens"))
        .header("x-api-key", token)
        .json(&turn1_req)
        .send()
        .await
        .unwrap();
    assert_eq!(chat_ct.status(), StatusCode::OK);
    assert_eq!(
        chat_ct.headers()["x-claude-bridge-token-count"],
        "estimated-fallback"
    );
    let chat_ct_json: Value = chat_ct.json().await.unwrap();
    assert!(chat_ct_json["input_tokens"].as_u64().unwrap() > 0);
    assert!(seen_rx.try_recv().is_err());

    // Failure on Chat must NOT retry against /v1/responses.
    fail_next.store(true, std::sync::atomic::Ordering::SeqCst);
    let fail_res = client
        .post(format!("{base}/v1/messages"))
        .header("x-api-key", token)
        .json(&turn1_req)
        .send()
        .await
        .unwrap();
    assert_eq!(fail_res.status(), StatusCode::INTERNAL_SERVER_ERROR);
    let (failed_path, _) = seen_rx.recv().await.unwrap();
    assert_eq!(failed_path, "/v1/chat/completions");
    assert!(seen_rx.try_recv().is_err());

    // --- Switch to Responses profile ---
    client
        .post(format!("{base}/admin/active-profile"))
        .bearer_auth(token)
        .json(&json!({"file": "resp.json"}))
        .send()
        .await
        .unwrap();

    // Responses count_tokens calls /v1/responses/input_tokens with the exact same mapping!
    let resp_ct = client
        .post(format!("{base}/v1/messages/count_tokens"))
        .header("x-api-key", token)
        .json(&turn1_req)
        .send()
        .await
        .unwrap();
    assert_eq!(resp_ct.status(), StatusCode::OK);
    assert_eq!(
        resp_ct.headers()["x-claude-bridge-token-count"],
        "openai-native"
    );
    let resp_ct_json: Value = resp_ct.json().await.unwrap();
    assert_eq!(resp_ct_json["input_tokens"], 321);
    let (ct_path, ct_body) = seen_rx.recv().await.unwrap();
    assert_eq!(ct_path, "/v1/responses/input_tokens");

    // Responses turn 1
    let rr1 = client
        .post(format!("{base}/v1/messages"))
        .header("x-api-key", token)
        .json(&turn1_req)
        .send()
        .await
        .unwrap();
    assert_eq!(rr1.status(), StatusCode::OK);
    let rm1: Value = rr1.json().await.unwrap();
    assert_eq!(rm1["stop_reason"], "tool_use");
    assert_eq!(rm1["content"][0]["id"], "call_resp_1");
    assert_eq!(rm1["content"][1]["id"], "call_resp_2");
    assert_eq!(rm1["usage"]["input_tokens"], 46);
    assert_eq!(rm1["usage"]["cache_read_input_tokens"], 9);
    assert_eq!(rm1["usage"]["output_tokens"], 21);

    let (gen_path, gen_body) = seen_rx.recv().await.unwrap();
    assert_eq!(gen_path, "/v1/responses");
    assert_eq!(gen_body["max_output_tokens"], 256);
    assert_eq!(gen_body["reasoning"]["effort"], "high");
    assert!(ct_body.get("reasoning").is_none());
    assert_eq!(gen_body["tools"][0]["strict"], false);
    assert_eq!(gen_body["tools"][1]["strict"], true);
    // Verify input_tokens mapping matches generation mapping identically for system/input/tools/tool_choice!
    assert_eq!(ct_body["model"], gen_body["model"]);
    assert!(ct_body.get("instructions").is_none());
    assert!(gen_body.get("instructions").is_none());
    assert_eq!(gen_body["input"][0]["role"], "developer");
    assert_eq!(gen_body["input"][0]["content"][0]["text"], "Be concise.");
    assert_eq!(ct_body["input"], gen_body["input"]);
    assert_eq!(ct_body["tools"], gen_body["tools"]);
    assert_eq!(ct_body["tool_choice"], gen_body["tool_choice"]);

    // Responses turn 2 with call_id correlation
    set_effort("resp.json", "default").await.unwrap().error_for_status().unwrap();
    let resp_turn2 = json!({
        "model": "claude-sonnet-4-5",
        "max_tokens": 128,
        "tools": tools,
        "messages": [
            turn1_req["messages"][0].clone(),
            {"role": "assistant", "content": rm1["content"].clone()},
            {
                "role": "user",
                "content": [
                    {"type": "tool_result", "tool_use_id": "call_resp_1", "content": "19C"},
                    {"type": "tool_result", "tool_use_id": "call_resp_2", "content": "10:00"}
                ]
            }
        ]
    });
    let rr2 = client
        .post(format!("{base}/v1/messages"))
        .header("x-api-key", token)
        .json(&resp_turn2)
        .send()
        .await
        .unwrap();
    assert_eq!(rr2.status(), StatusCode::OK);
    let rm2: Value = rr2.json().await.unwrap();
    assert_eq!(rm2["stop_reason"], "end_turn");
    assert_eq!(rm2["content"][0]["text"], "Beijing is 19C at 10:00.");
    let (_, gen_body2) = seen_rx.recv().await.unwrap();
    assert!(gen_body2.get("reasoning").is_none());
    assert_eq!(gen_body2["input"][1]["type"], "function_call");
    assert_eq!(gen_body2["input"][1]["call_id"], "call_resp_1");
    assert_eq!(gen_body2["input"][3]["type"], "function_call_output");
    assert_eq!(gen_body2["input"][3]["call_id"], "call_resp_1");
    assert_eq!(gen_body2["input"][4]["call_id"], "call_resp_2");

    // Unsupported semantics return explicit 400 invalid_request_error without reaching upstream.
    for bad_req in [
        json!({
            "model": "claude-sonnet",
            "max_tokens": 64,
            "messages": [{"role": "user", "content": [{"type": "document", "source": {"type": "base64", "media_type": "application/pdf", "data": "AA=="}}]}]
        }),
        json!({
            "model": "claude-sonnet",
            "max_tokens": 64,
            "stop_sequences": ["END"],
            "messages": [{"role": "user", "content": "hi"}]
        }),
        json!({
            "model": "claude-sonnet",
            "max_tokens": 64,
            "tools": [{"type": "web_search_20250305", "name": "web_search"}],
            "messages": [{"role": "user", "content": "hi"}]
        }),
        json!({
            "model": "claude-sonnet",
            "max_tokens": 64,
            "top_k": 10,
            "messages": [{"role": "user", "content": "hi"}]
        }),
    ] {
        let r = client
            .post(format!("{base}/v1/messages"))
            .header("x-api-key", token)
            .json(&bad_req)
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::BAD_REQUEST);
        let body: Value = r.json().await.unwrap();
        assert_eq!(body["type"], "error");
        assert_eq!(body["error"]["type"], "invalid_request_error");
    }
    assert!(seen_rx.try_recv().is_err());

    task.abort();
    mock_task.abort();
    fs::remove_dir_all(&dir).unwrap();
}

#[tokio::test]
async fn openai_messages_streaming_handles_parallel_tools_split_utf8_failures_and_cancellation() {
    use futures_util::{stream, StreamExt as _};
    let cancel_notified = Arc::new(tokio::sync::Notify::new());
    let cancel_notified_server = cancel_notified.clone();

    let mock = Router::new().fallback(move |request: Request| {
        let cancel_notified = cancel_notified_server.clone();
        async move {
            let path = request.uri().path().to_string();
            let bytes = axum::body::to_bytes(request.into_body(), 1024 * 1024)
                .await
                .unwrap();
            let body: Value = serde_json::from_slice(&bytes).unwrap();
            let prompt = body.to_string();

            if prompt.contains("CASE_CANCEL") {
                struct DropNotify(Arc<tokio::sync::Notify>);
                impl Drop for DropNotify {
                    fn drop(&mut self) {
                        self.0.notify_one();
                    }
                }
                let guard = DropNotify(cancel_notified);
                let s = stream::unfold(Some(guard), |guard| async move {
                    let g = guard?;
                    let first = axum::body::Bytes::from_static(
                        b"data: {\"id\":\"c1\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"hi\"}}]}\n\n",
                    );
                    Some((Ok::<_, std::io::Error>(first), Some(g)))
                })
                .then(|item| async move {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    item
                });
                return (
                    StatusCode::OK,
                    [("content-type", "text/event-stream")],
                    Body::from_stream(s),
                )
                    .into_response();
            }

            if prompt.contains("CASE_REFUSAL") {
                let frames = if path == "/v1/chat/completions" {
                    "data: {\"choices\":[{\"delta\":{\"refusal\":\"Declined\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n"
                } else {
                    "data: {\"type\":\"response.refusal.delta\",\"delta\":\"Declined\"}\n\ndata: {\"type\":\"response.completed\"}\n\n"
                };
                // The provider can keep its HTTP stream open after the protocol terminator.
                let body = stream::iter([Ok::<_, std::io::Error>(axum::body::Bytes::from_static(frames.as_bytes()))])
                    .chain(stream::pending());
                return (StatusCode::OK, [("content-type", "text/event-stream")], Body::from_stream(body))
                    .into_response();
            }

            if path == "/v1/chat/completions" && prompt.contains("CASE_TRUNCATE") {
                let chunks = vec![Ok::<_, std::io::Error>(axum::body::Bytes::from_static(
                    b"data: {\"id\":\"c_trunc\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"partial\"}}]}\n\n",
                ))];
                return (
                    StatusCode::OK,
                    [("content-type", "text/event-stream")],
                    Body::from_stream(stream::iter(chunks)),
                )
                    .into_response();
            }

            if path == "/v1/chat/completions" {
                // Split multi-byte UTF-8 "你" (E4 BD A0) across 3 chunks AND interleave 2 parallel tool calls with split JSON!
                let line1 = "data: {\"id\":\"c1\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"你好\"}}]}\n\n";
                let bytes1 = line1.as_bytes();
                let split1 = bytes1.iter().position(|b| *b == 0xE4).unwrap() + 1; // right after first byte of 你!
                let split2 = split1 + 1; // right after second byte of 你!
                let chunks: Vec<Result<axum::body::Bytes, std::io::Error>> = vec![
                    Ok(axum::body::Bytes::copy_from_slice(&bytes1[..split1])),
                    Ok(axum::body::Bytes::copy_from_slice(&bytes1[split1..split2])),
                    Ok(axum::body::Bytes::copy_from_slice(&bytes1[split2..])),
                    Ok(axum::body::Bytes::from_static(
                        b"data: {\"id\":\"c1\",\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_a\",\"type\":\"function\",\"function\":{\"name\":\"tool_a\",\"arguments\":\"{\\\"k\\\":\\\"\"}}]}}]}\n\n",
                    )),
                    Ok(axum::body::Bytes::from_static(
                        b"data: {\"id\":\"c1\",\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":1,\"id\":\"call_b\",\"type\":\"function\",\"function\":{\"name\":\"tool_b\",\"arguments\":\"{\\\"n\\\":\"}}]}}]}\n\n",
                    )),
                    Ok(axum::body::Bytes::from_static(
                        b"data: {\"id\":\"c1\",\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"val\\\"}\"}}]}}]}\n\n",
                    )),
                    Ok(axum::body::Bytes::from_static(
                        b"data: {\"id\":\"c1\",\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":1,\"function\":{\"arguments\":\"42}\"}}]},\"finish_reason\":\"tool_calls\"}]}\n\n",
                    )),
                    Ok(axum::body::Bytes::from_static(
                        b"data: {\"id\":\"c1\",\"choices\":[],\"usage\":{\"prompt_tokens\":33,\"completion_tokens\":17}}\n\n",
                    )),
                    Ok(axum::body::Bytes::from_static(b"data: [DONE]\n\n")),
                ];
                return (
                    StatusCode::OK,
                    [("content-type", "text/event-stream")],
                    Body::from_stream(stream::iter(chunks)),
                )
                    .into_response();
            }

            if path == "/v1/responses" && prompt.contains("CASE_FAILED") {
                let chunks = vec![
                    Ok::<_, std::io::Error>(axum::body::Bytes::from_static(
                        b"event: response.created\ndata: {\"type\":\"response.created\",\"response\":{\"id\":\"r_fail\"}}\n\n",
                    )),
                    Ok(axum::body::Bytes::from_static(
                        b"event: response.failed\ndata: {\"type\":\"response.failed\",\"response\":{\"id\":\"r_fail\",\"status\":\"failed\",\"error\":{\"message\":\"upstream crashed\"}}}\n\n",
                    )),
                ];
                return (
                    StatusCode::OK,
                    [("content-type", "text/event-stream")],
                    Body::from_stream(stream::iter(chunks)),
                )
                    .into_response();
            }

            // Responses streaming: split UTF-8 + 2 parallel function calls with split JSON arguments!
            let line_text = "event: response.output_text.delta\ndata: {\"type\":\"response.output_text.delta\",\"output_index\":0,\"content_index\":0,\"delta\":\"世界\"}\n\n";
            let tb = line_text.as_bytes();
            let s1 = tb.iter().position(|b| *b == 0xE4).unwrap() + 1;
            let chunks: Vec<Result<axum::body::Bytes, std::io::Error>> = vec![
                Ok(axum::body::Bytes::from_static(
                    b"event: response.created\ndata: {\"type\":\"response.created\",\"response\":{\"id\":\"r1\"}}\n\n",
                )),
                Ok(axum::body::Bytes::copy_from_slice(&tb[..s1])),
                Ok(axum::body::Bytes::copy_from_slice(&tb[s1..])),
                Ok(axum::body::Bytes::from_static(
                    b"event: response.output_text.done\ndata: {\"type\":\"response.output_text.done\",\"output_index\":0,\"content_index\":0}\n\n",
                )),
                Ok(axum::body::Bytes::from_static(
                    b"event: response.output_item.added\ndata: {\"type\":\"response.output_item.added\",\"output_index\":1,\"item\":{\"type\":\"function_call\",\"id\":\"fc1\",\"call_id\":\"call_r1\",\"name\":\"fn_one\",\"arguments\":\"\"}}\n\n",
                )),
                Ok(axum::body::Bytes::from_static(
                    b"event: response.output_item.added\ndata: {\"type\":\"response.output_item.added\",\"output_index\":2,\"item\":{\"type\":\"function_call\",\"id\":\"fc2\",\"call_id\":\"call_r2\",\"name\":\"fn_two\",\"arguments\":\"\"}}\n\n",
                )),
                Ok(axum::body::Bytes::from_static(
                    b"event: response.function_call_arguments.delta\ndata: {\"type\":\"response.function_call_arguments.delta\",\"output_index\":1,\"delta\":\"{\\\"x\\\":\"}\n\n",
                )),
                Ok(axum::body::Bytes::from_static(
                    b"event: response.function_call_arguments.delta\ndata: {\"type\":\"response.function_call_arguments.delta\",\"output_index\":2,\"delta\":\"{\\\"y\\\":\"}\n\n",
                )),
                Ok(axum::body::Bytes::from_static(
                    b"event: response.function_call_arguments.delta\ndata: {\"type\":\"response.function_call_arguments.delta\",\"output_index\":1,\"delta\":\"1}\"}\n\n",
                )),
                Ok(axum::body::Bytes::from_static(
                    b"event: response.function_call_arguments.delta\ndata: {\"type\":\"response.function_call_arguments.delta\",\"output_index\":2,\"delta\":\"2}\"}\n\n",
                )),
                Ok(axum::body::Bytes::from_static(
                    b"event: response.function_call_arguments.done\ndata: {\"type\":\"response.function_call_arguments.done\",\"output_index\":1,\"arguments\":\"{\\\"x\\\":1}\"}\n\n",
                )),
                Ok(axum::body::Bytes::from_static(
                    b"event: response.function_call_arguments.done\ndata: {\"type\":\"response.function_call_arguments.done\",\"output_index\":2,\"arguments\":\"{\\\"y\\\":2}\"}\n\n",
                )),
                Ok(axum::body::Bytes::from_static(
                    b"event: response.completed\ndata: {\"type\":\"response.completed\",\"response\":{\"id\":\"r1\",\"status\":\"completed\",\"usage\":{\"input_tokens\":44,\"output_tokens\":19}}}\n\n",
                )),
            ];
            (
                StatusCode::OK,
                [("content-type", "text/event-stream")],
                Body::from_stream(stream::iter(chunks)),
            )
                .into_response()
        }
    });

    let (upstream, mock_task) = serve_test(mock).await;
    let dir = env::temp_dir().join(format!("openai-stream-{}", Uuid::new_v4()));
    fs::create_dir(&dir).unwrap();
    let listen = "127.0.0.1:18787".parse().unwrap();
    for (file, proto, model) in [
        ("chat.json", "openai-chat", "gpt-4o"),
        ("resp.json", "openai-responses", "gpt-5"),
    ] {
        fs::write(
            dir.join(file),
            json!({
                "protocol": proto,
                "model": model,
                "api_key": "k",
                "base_url": format!("http://{upstream}/v1")
            })
            .to_string(),
        )
        .unwrap();
    }
    let settings = dir.join("settings");
    fs::create_dir(&settings).unwrap();
    let (shutdown_tx, _) = tokio::sync::watch::channel(false);
    let token = "openai-stream-local-token-123456789012345678";
    let state = Arc::new(AppState {
        openai_continuations: Default::default(),
        openai_diagnostics: Default::default(),
        gemini_continuations: Default::default(),
        routing: RwLock::new(ProviderRoutingState {
            profiles: load_profiles(&dir, &settings, listen, None).unwrap(),
            active_file: "chat.json".into(),
            ..Default::default()
        }),
        listen,
        local_auth_token: token.into(),
        fallback_api_key: None,
        settings_dir: settings.clone(),
        providers_dir: dir.clone(),
        bridge_state_path: settings.join("state"),
        shutdown_tx,
        gemini_proxy: None,
        admin_state_lock: Default::default(), deep_probe_in_flight: Default::default(),
    });
    let (bridge, task) = serve_test(native_router(state)).await;
    let base = format!("http://{bridge}");
    let client = Client::builder().no_proxy().build().unwrap();

    // 1. Chat streaming: split UTF-8 + 2 interleaved parallel tools + trailing usage frame + exact Claude event ordering
    let chat_sse = client
        .post(format!("{base}/v1/messages"))
        .header("x-api-key", token)
        .json(&json!({"model":"claude","max_tokens":64,"stream":true,"messages":[{"role":"user","content":"go"}]}))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    let evs = parse_anthropic_sse_events(&chat_sse);
    assert_eq!(evs.first().unwrap().0, "message_start");
    assert_eq!(evs.last().unwrap().0, "message_stop");
    assert_eq!(evs[evs.len() - 2].0, "message_delta");
    assert_eq!(evs[evs.len() - 2].1["delta"]["stop_reason"], "tool_use");
    assert_eq!(evs[evs.len() - 2].1["usage"]["input_tokens"], 33);
    assert_eq!(evs[evs.len() - 2].1["usage"]["output_tokens"], 17);
    let text_deltas: String = evs
        .iter()
        .filter(|(t, _)| t == "content_block_delta")
        .filter_map(|(_, v)| v.pointer("/delta/text").and_then(Value::as_str))
        .collect();
    assert_eq!(text_deltas, "你好");
    let tool_starts: Vec<_> = evs
        .iter()
        .filter(|(t, v)| t == "content_block_start" && v["content_block"]["type"] == "tool_use")
        .collect();
    assert_eq!(tool_starts.len(), 2);
    assert_eq!(tool_starts[0].1["content_block"]["id"], "call_a");
    assert_eq!(tool_starts[1].1["content_block"]["id"], "call_b");

    // 2. Chat mid-stream truncation must emit error and NEVER message_stop
    let trunc_sse = client
        .post(format!("{base}/v1/messages"))
        .header("x-api-key", token)
        .json(&json!({"model":"claude","max_tokens":64,"stream":true,"messages":[{"role":"user","content":"CASE_TRUNCATE"}]}))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    let trunc_evs = parse_anthropic_sse_events(&trunc_sse);
    assert!(trunc_evs.iter().any(|(t, _)| t == "error"));
    assert!(!trunc_evs.iter().any(|(t, _)| t == "message_stop"));

    // 3. Client cancellation propagates upstream promptly
    let cancel_res = client
        .post(format!("{base}/v1/messages"))
        .header("x-api-key", token)
        .json(&json!({"model":"claude","max_tokens":64,"stream":true,"messages":[{"role":"user","content":"CASE_CANCEL"}]}))
        .send()
        .await
        .unwrap();
    let mut cancel_stream = cancel_res.bytes_stream();
    let _first = futures_util::StreamExt::next(&mut cancel_stream)
        .await
        .unwrap()
        .unwrap();
    drop(cancel_stream);
    tokio::time::timeout(Duration::from_secs(3), cancel_notified.notified())
        .await
        .expect("upstream stream must observe client cancellation");

    // 4. Switch to Responses profile: split UTF-8 + 2 parallel tools + usage + event ordering
    client
        .post(format!("{base}/admin/active-profile"))
        .bearer_auth(token)
        .json(&json!({"file": "resp.json"}))
        .send()
        .await
        .unwrap();
    let resp_sse = client
        .post(format!("{base}/v1/messages"))
        .header("x-api-key", token)
        .json(&json!({"model":"claude","max_tokens":64,"stream":true,"messages":[{"role":"user","content":"go"}]}))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    let revs = parse_anthropic_sse_events(&resp_sse);
    assert_eq!(revs.first().unwrap().0, "message_start");
    assert_eq!(revs.last().unwrap().0, "message_stop");
    assert_eq!(revs[revs.len() - 2].1["delta"]["stop_reason"], "tool_use");
    assert_eq!(revs[revs.len() - 2].1["usage"]["input_tokens"], 44);
    assert_eq!(revs[revs.len() - 2].1["usage"]["output_tokens"], 19);
    let r_text: String = revs
        .iter()
        .filter(|(t, _)| t == "content_block_delta")
        .filter_map(|(_, v)| v.pointer("/delta/text").and_then(Value::as_str))
        .collect();
    assert_eq!(r_text, "世界");

    // 5. Responses upstream response.failed emits error and NEVER message_stop
    let fail_sse = client
        .post(format!("{base}/v1/messages"))
        .header("x-api-key", token)
        .json(&json!({"model":"claude","max_tokens":64,"stream":true,"messages":[{"role":"user","content":"CASE_FAILED"}]}))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    let fevs = parse_anthropic_sse_events(&fail_sse);
    assert!(fevs
        .iter()
        .any(|(t, v)| t == "error" && v["error"]["message"].as_str().unwrap().contains("upstream crashed")));
    assert!(!fevs.iter().any(|(t, _)| t == "message_stop"));

    for profile in ["resp.json", "chat.json"] {
        client.post(format!("{base}/admin/active-profile")).bearer_auth(token)
            .json(&json!({"file": profile})).send().await.unwrap().error_for_status().unwrap();
        let body = client.post(format!("{base}/v1/messages")).header("x-api-key", token)
            .json(&json!({"max_tokens":32,"stream":true,"messages":[{"role":"user","content":"CASE_REFUSAL"}]}))
            .timeout(Duration::from_secs(3)).send().await.unwrap().text().await.unwrap();
        let events = parse_anthropic_sse_events(&body);
        assert!(events.iter().any(|(_, event)| event["delta"]["text"] == "Declined"));
        assert_eq!(events[events.len() - 2].1["delta"]["stop_reason"], "refusal");
        assert_eq!(events.last().unwrap().0, "message_stop");
    }

    task.abort();
    mock_task.abort();
    fs::remove_dir_all(&dir).unwrap();
}

#[tokio::test]
async fn deepseek_anthropic_reasoning_effort_controls_messages_probe_and_persistence() {
    let (tx, mut rx) = tokio::sync::mpsc::channel(16);
    let mock = Router::new().fallback(move |request: Request| {
        let tx = tx.clone();
        async move {
            let path = request.uri().path().to_owned();
            let bytes = axum::body::to_bytes(request.into_body(), 1024 * 1024)
                .await
                .unwrap();
            let body: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
            let _ = tx.send((path.clone(), body)).await;
            if path.ends_with("/count_tokens") {
                return Json(json!({"input_tokens": 12})).into_response();
            }
            Json(json!({
                "id": "msg_ds",
                "type": "message",
                "role": "assistant",
                "model": "deepseek-flash",
                "content": [{"type": "text", "text": "OK"}],
                "stop_reason": "end_turn",
                "usage": {"input_tokens": 5, "output_tokens": 2}
            }))
            .into_response()
        }
    });
    let (upstream, mock_task) = serve_test(mock).await;
    let dir = env::temp_dir().join(format!("deepseek-effort-{}", Uuid::new_v4()));
    let settings = dir.join("settings");
    fs::create_dir_all(&settings).unwrap();
    let state_path = settings.join("state");
    fs::write(
        dir.join("deepseek-flash.json"),
        json!({
            "name": "DeepSeek V4.1 Flash",
            "model": "deepseek-flash",
            "protocol": "anthropic",
            "base_url": format!("http://{upstream}/anthropic"),
            "api_key": "ds-key",
            "reasoning_effort": "max"
        })
        .to_string(),
    )
    .unwrap();
    fs::write(
        dir.join("claude-plain.json"),
        json!({
            "name": "Plain Anthropic",
            "model": "claude-sonnet-4-5",
            "protocol": "anthropic",
            "base_url": format!("http://{upstream}"),
            "api_key": "anth-key"
        })
        .to_string(),
    )
    .unwrap();

    let listen = "127.0.0.1:18787".parse().unwrap();
    let mut profiles = load_profiles(&dir, &settings, listen, None).unwrap();
    let active_file = restore_profile_settings(&mut profiles, &state_path);
    let (shutdown_tx, _) = tokio::sync::watch::channel(false);
    let state = Arc::new(AppState {
        openai_continuations: Default::default(),
        openai_diagnostics: Default::default(),
        gemini_continuations: Default::default(),
        routing: RwLock::new(ProviderRoutingState {
            profiles,
            active_file,
            ..Default::default()
        }),
        listen,
        local_auth_token: "test".into(),
        fallback_api_key: None,
        settings_dir: settings,
        providers_dir: dir.clone(),
        bridge_state_path: state_path.clone(),
        shutdown_tx,
        gemini_proxy: None,
        admin_state_lock: Default::default(), deep_probe_in_flight: Default::default(),
    });
    let (bridge, task) = serve_test(native_router(state)).await;
    let client = Client::builder().no_proxy().build().unwrap();
    let post = |path: &str, body: Value| {
        client
            .post(format!("http://{bridge}{path}"))
            .bearer_auth("test")
            .json(&body)
            .send()
    };

    // Initial state: deepseek-flash exposes DeepSeek choices, unlocked, defaulting to profile "max";
    // plain Anthropic profile keeps empty choices.
    let list: Value = client
        .get(format!("http://{bridge}/admin/profiles"))
        .bearer_auth("test")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let profiles_arr = list["profiles"].as_array().unwrap();
    let ds = profiles_arr
        .iter()
        .find(|p| p["file"] == "deepseek-flash.json")
        .unwrap();
    assert_eq!(ds["reasoning_effort"], "max");
    assert_eq!(
        ds["reasoning_effort_choices"],
        json!(["default", "none", "low", "high", "max"])
    );
    assert_eq!(ds["reasoning_effort_locked"], false);
    let plain = profiles_arr
        .iter()
        .find(|p| p["file"] == "claude-plain.json")
        .unwrap();
    assert!(plain["reasoning_effort"].is_null());
    assert_eq!(plain["reasoning_effort_choices"], json!([]));

    // Unsupported effort for DeepSeek ("xhigh") and plain Anthropic are rejected.
    assert_eq!(
        post(
            "/admin/profiles/reasoning-effort",
            json!({"file": "deepseek-flash.json", "effort": "xhigh"})
        )
        .await
        .unwrap()
        .status(),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        post(
            "/admin/profiles/reasoning-effort",
            json!({"file": "claude-plain.json", "effort": "low"})
        )
        .await
        .unwrap()
        .status(),
        StatusCode::BAD_REQUEST
    );

    // Activate deepseek-flash and verify default profile "max" applies to /v1/messages & probe.
    post(
        "/admin/active-profile",
        json!({"file": "deepseek-flash.json"}),
    )
    .await
    .unwrap()
    .error_for_status()
    .unwrap();

    post(
        "/v1/messages",
        json!({"model": "claude-opus-5-5", "max_tokens": 64, "messages": [{"role": "user", "content": "hi"}]}),
    )
    .await
    .unwrap()
    .error_for_status()
    .unwrap();
    let (path, wire) = rx.try_recv().unwrap();
    assert_eq!(path, "/anthropic/v1/messages");
    assert_eq!(wire["model"], "deepseek-flash");
    assert_eq!(wire["thinking"], json!({"type": "enabled"}));
    assert_eq!(wire["output_config"]["effort"], "max");

    // Probe uses sufficient max_tokens and selected effort.
    let probe: Value = post("/admin/profiles/test", json!({"file": "deepseek-flash.json"}))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(probe["status"], "ok");
    let (_, probe_wire) = rx.try_recv().unwrap();
    assert_eq!(probe_wire["max_tokens"], 4096);
    assert_eq!(probe_wire["thinking"], json!({"type": "enabled"}));
    assert_eq!(probe_wire["output_config"]["effort"], "max");

    // Hot-switch to "low", reload profiles, confirm persisted and applied to next request.
    let updated: Value = post(
        "/admin/profiles/reasoning-effort",
        json!({"file": "deepseek-flash.json", "effort": "low"}),
    )
    .await
    .unwrap()
    .json()
    .await
    .unwrap();
    assert_eq!(updated["reasoning_effort"], "low");
    post("/admin/reload-profiles", json!({}))
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    post(
        "/v1/messages",
        json!({"model": "claude-opus-5-5", "max_tokens": 64, "messages": [{"role": "user", "content": "hi"}]}),
    )
    .await
    .unwrap()
    .error_for_status()
    .unwrap();
    let (_, wire) = rx.try_recv().unwrap();
    assert_eq!(wire["thinking"], json!({"type": "enabled"}));
    assert_eq!(wire["output_config"]["effort"], "low");

    // Hot-switch to "none" disables thinking and strips output_config.effort.
    post(
        "/admin/profiles/reasoning-effort",
        json!({"file": "deepseek-flash.json", "effort": "none"}),
    )
    .await
    .unwrap()
    .error_for_status()
    .unwrap();
    post(
        "/v1/messages",
        json!({
            "model": "claude-opus-5-5",
            "max_tokens": 64,
            "output_config": {"effort": "high"},
            "messages": [{"role": "user", "content": "hi"}]
        }),
    )
    .await
    .unwrap()
    .error_for_status()
    .unwrap();
    let (_, wire) = rx.try_recv().unwrap();
    assert_eq!(wire["thinking"], json!({"type": "disabled"}));
    assert!(wire.get("output_config").is_none());

    // Hot-switch to "default" persists explicit default so reload does not snap back to JSON "max".
    post(
        "/admin/profiles/reasoning-effort",
        json!({"file": "deepseek-flash.json", "effort": "default"}),
    )
    .await
    .unwrap()
    .error_for_status()
    .unwrap();
    post("/admin/reload-profiles", json!({}))
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let status: Value = client
        .get(format!("http://{bridge}/admin/status"))
        .bearer_auth("test")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(status["active_profile"]["reasoning_effort"], "default");
    post(
        "/v1/messages",
        json!({
            "model": "claude-opus-5-5",
            "max_tokens": 64,
            "thinking": {"type": "adaptive"},
            "output_config": {"effort": "high"},
            "messages": [{"role": "user", "content": "hi"}]
        }),
    )
    .await
    .unwrap()
    .error_for_status()
    .unwrap();
    let (_, wire) = rx.try_recv().unwrap();
    assert_eq!(wire["thinking"], json!({"type": "adaptive"}));
    assert_eq!(wire["output_config"]["effort"], "high");

    // count_tokens still routes model without injecting thinking/output_config.
    post(
        "/v1/messages/count_tokens",
        json!({"model": "claude-opus-5-5", "messages": [{"role": "user", "content": "hi"}]}),
    )
    .await
    .unwrap()
    .error_for_status()
    .unwrap();
    let (path, wire) = rx.try_recv().unwrap();
    assert_eq!(path, "/anthropic/v1/messages/count_tokens");
    assert_eq!(wire["model"], "deepseek-flash");
    assert!(wire.get("thinking").is_none());
    assert!(wire.get("output_config").is_none());

    task.abort();
    mock_task.abort();
    fs::remove_dir_all(&dir).unwrap();
}

#[tokio::test]
async fn deepseek_trailing_slash_messages_routes_through_prepare_and_normalizes_upstream_path() {
    let (tx, mut rx) = tokio::sync::mpsc::channel(16);
    let mock = Router::new().fallback(move |request: Request| {
        let tx = tx.clone();
        async move {
            let path_and_query = request
                .uri()
                .path_and_query()
                .map(|pq| pq.as_str().to_owned())
                .unwrap_or_default();
            let bytes = axum::body::to_bytes(request.into_body(), 1024 * 1024)
                .await
                .unwrap();
            let body: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
            let _ = tx.send((path_and_query.clone(), body)).await;
            if path_and_query.starts_with("/anthropic/v1/messages/count_tokens") {
                return Json(json!({"input_tokens": 12})).into_response();
            }
            Json(json!({
                "id": "msg_ds_slash",
                "type": "message",
                "role": "assistant",
                "model": "deepseek-flash",
                "content": [{"type": "text", "text": "OK"}],
                "stop_reason": "end_turn",
                "usage": {"input_tokens": 5, "output_tokens": 2}
            }))
            .into_response()
        }
    });
    let (upstream, mock_task) = serve_test(mock).await;
    let dir = env::temp_dir().join(format!("deepseek-slash-{}", Uuid::new_v4()));
    let settings = dir.join("settings");
    fs::create_dir_all(&settings).unwrap();
    let state_path = settings.join("state");
    fs::write(
        dir.join("deepseek-flash.json"),
        json!({
            "name": "DeepSeek V4.1 Flash",
            "model": "deepseek-flash",
            "protocol": "anthropic",
            "base_url": format!("http://{upstream}/anthropic"),
            "api_key": "ds-key",
            "reasoning_effort": "max"
        })
        .to_string(),
    )
    .unwrap();

    let listen = "127.0.0.1:18787".parse().unwrap();
    let mut profiles = load_profiles(&dir, &settings, listen, None).unwrap();
    let active_file = restore_profile_settings(&mut profiles, &state_path);
    let profile_for_url = profiles[0].clone();
    let (shutdown_tx, _) = tokio::sync::watch::channel(false);
    let state = Arc::new(AppState {
        openai_continuations: Default::default(),
        openai_diagnostics: Default::default(),
        gemini_continuations: Default::default(),
        routing: RwLock::new(ProviderRoutingState {
            profiles,
            active_file,
            ..Default::default()
        }),
        listen,
        local_auth_token: "test".into(),
        fallback_api_key: None,
        settings_dir: settings,
        providers_dir: dir.clone(),
        bridge_state_path: state_path,
        shutdown_tx,
        gemini_proxy: None,
        admin_state_lock: Default::default(), deep_probe_in_flight: Default::default(),
    });
    let (bridge, task) = serve_test(native_router(state)).await;
    let client = Client::builder().no_proxy().build().unwrap();
    let post = |path: &str, body: Value| {
        client
            .post(format!("http://{bridge}{path}"))
            .header("x-api-key", "test")
            .json(&body)
            .send()
    };

    // Trailing-slash /v1/messages/ and normal /v1/messages both go through messages_route::prepare,
    // normalize upstream path without trailing slash, preserve query params, rewrite model/identity/effort,
    // and preserve tool_choice.
    for req_path in ["/v1/messages/?beta=true&x=1", "/v1/messages?beta=true&x=1"] {
        post(
            req_path,
            json!({
                "model": "claude-opus-5-5",
                "max_tokens": 64,
                "system": "You are powered by the model named Claude Opus 5.5. The exact model ID is claude-opus-5-5. Keep this.",
                "tool_choice": {"type": "tool", "name": "get_weather"},
                "messages": [{"role": "user", "content": "hi"}]
            }),
        )
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
        let (path_and_query, wire) = rx.try_recv().unwrap();
        assert_eq!(path_and_query, "/anthropic/v1/messages?beta=true&x=1");
        assert_eq!(wire["model"], "deepseek-flash");
        assert_eq!(wire["thinking"], json!({"type": "enabled"}));
        assert_eq!(wire["output_config"]["effort"], "max");
        assert_eq!(
            wire["tool_choice"],
            json!({"type": "tool", "name": "get_weather"})
        );
        let system = wire["system"].as_str().unwrap();
        assert_eq!(
            system.matches("Your upstream model is deepseek-flash.").count(),
            1
        );
        assert!(system.contains("<bridge_runtime_identity>"));
        assert!(system.contains("Keep this."));
        assert!(!system.contains("claude-opus-5-5"));
    }

    // Trailing-slash /v1/messages/count_tokens/ and normal /v1/messages/count_tokens both rewrite
    // model and identity, normalize upstream path, preserve query params, and do NOT inject thinking/output_config.
    for req_path in [
        "/v1/messages/count_tokens/?beta=true",
        "/v1/messages/count_tokens?beta=true",
    ] {
        post(
            req_path,
            json!({
                "model": "claude-opus-5-5",
                "messages": [{"role": "user", "content": "hi"}]
            }),
        )
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
        let (path_and_query, wire) = rx.try_recv().unwrap();
        assert_eq!(
            path_and_query,
            "/anthropic/v1/messages/count_tokens?beta=true"
        );
        assert_eq!(wire["model"], "deepseek-flash");
        assert!(wire.get("thinking").is_none());
        assert!(wire.get("output_config").is_none());
    }

    // Other paths keep existing behavior (trailing slash untouched; double slash still rejected).
    assert_eq!(
        forward_url(&profile_for_url, &"/v1/messages/batches/?limit=5".parse().unwrap())
            .unwrap()
            .path(),
        "/anthropic/v1/messages/batches/"
    );
    assert_eq!(
        post(
            "/v1/messages//",
            json!({"model": "claude-opus-5-5", "messages": []})
        )
        .await
        .unwrap()
        .status(),
        StatusCode::BAD_REQUEST
    );

    task.abort();
    mock_task.abort();
    fs::remove_dir_all(&dir).unwrap();
}
