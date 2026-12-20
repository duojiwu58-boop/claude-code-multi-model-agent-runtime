const OPENAI_WS_AUTH_SUBPROTOCOL_PREFIX: &str = "openai-insecure-api-key.";
const NATIVE_HEADER_TIMEOUT: Duration = Duration::from_secs(20 * 60);
const NATIVE_STREAM_IDLE_TIMEOUT: Duration = Duration::from_secs(24 * 60 * 60);

fn upstream_with_idle_timeout<S, T, E>(upstream: S, idle: Duration)
    -> impl futures_util::Stream<Item = Result<T, std::io::Error>>
where
    S: futures_util::Stream<Item = Result<T, E>>,
    E: std::fmt::Display,
{
    use futures_util::StreamExt;
    futures_util::stream::unfold((Box::pin(upstream), false), move |(mut upstream, ended)| async move {
        if ended { return None; }
        match tokio::time::timeout(idle, upstream.next()).await {
            Ok(Some(Ok(chunk))) => Some((Ok(chunk), (upstream, false))),
            Ok(Some(Err(error))) => Some((Err(std::io::Error::other(error.to_string())), (upstream, true))),
            Ok(None) => None,
            Err(_) => Some((Err(std::io::Error::new(std::io::ErrorKind::TimedOut,
                "Upstream stream idle timeout")), (upstream, true))),
        }
    })
}

fn is_gemini_model_action(segment: &str) -> bool {
    segment.rsplit_once(':').is_some_and(|(model, action)| {
        !model.is_empty()
            && matches!(
                action,
                "generateContent"
                    | "streamGenerateContent"
                    | "countTokens"
                    | "embedContent"
                    | "batchEmbedContents"
                    | "batchGenerateContent"
                    | "asyncBatchEmbedContent"
                    | "predict"
                    | "predictLongRunning"
                    | "generateAnswer"
            )
    })
}

fn is_gemini_batch_action(segment: &str) -> bool {
    segment
        .rsplit_once(':')
        .is_some_and(|(id, action)| !id.is_empty() && action == "cancel")
}

// The route is selected from the incoming native resource and a snapshot of the
// active profile. Neither request bodies nor SSE events are translated.
fn accepts_path(protocol: Protocol, path: &str) -> bool {
    let parts: Vec<_> = path.trim_start_matches('/').split('/').collect();
    match (protocol, parts.as_slice()) {
        (Protocol::Gemini, ["ws", service]) => ["v1alpha", "v1beta", "v1"].iter().any(|version| {
            service
                == &format!(
                    "google.ai.generativelanguage.{version}.GenerativeService.BidiGenerateContent"
                )
        }),
        (
            Protocol::Gemini,
            ["upload" | "download", "v1" | "v1beta", "files" | "fileSearchStores", ..],
        ) => true,
        (Protocol::Gemini, ["v1" | "v1beta", "files:register"]) => true,
        // Google model actions share /v1/models with model discovery in OpenAI and Anthropic.
        // OpenAI fine-tuned model IDs can themselves contain colons (e.g. ft:gpt-4o:org::id),
        // so Gemini actions are identified by the resource segment's action suffix rather than
        // rejecting colons globally.
        (Protocol::Anthropic | Protocol::OpenAi, ["v1", "models", id, ..]) => {
            !is_gemini_model_action(id)
        }
        (Protocol::OpenAi, ["v1", "batches", id]) => !is_gemini_batch_action(id),
        (
            Protocol::Gemini,
            ["v1" | "v1beta" | "v1alpha", "models" | "files" | "interactions" | "cachedContents" | "batches" | "operations"
            | "fileSearchStores" | "tunedModels" | "corpora", ..],
        ) => true,
        (
            Protocol::Anthropic,
            ["v1", "messages" | "models" | "files" | "complete" | "skills", ..],
        ) => true,
        (Protocol::OpenAi, ["v1", "chat", "completions", ..]) => true,
        (
            Protocol::OpenAi,
            ["v1", "responses" | "conversations" | "completions" | "models" | "files" | "uploads"
            | "embeddings" | "audio" | "images" | "videos" | "moderations" | "batches"
            | "vector_stores" | "containers" | "realtime" | "fine_tuning" | "assistants"
            | "threads" | "evals" | "skills" | "chatkit", ..],
        ) => true,
        _ => false,
    }
}

fn is_websocket_upgrade_parts(method: &reqwest::Method, headers: &HeaderMap) -> bool {
    *method == reqwest::Method::GET
        && headers
            .get("upgrade")
            .is_some_and(|v| v.as_bytes().eq_ignore_ascii_case(b"websocket"))
}

fn split_ws_subprotocols(headers: &HeaderMap) -> Vec<String> {
    let mut values = Vec::new();
    for header in headers.get_all("sec-websocket-protocol") {
        let Ok(raw) = header.to_str() else {
            continue;
        };
        for item in raw.split(',') {
            let trimmed = item.trim();
            if !trimmed.is_empty() {
                values.push(trimmed.to_owned());
            }
        }
    }
    values
}

fn openai_realtime_ws_subprotocol_authorized(
    protocol: Protocol,
    method: &reqwest::Method,
    path: &str,
    headers: &HeaderMap,
    expected_token: &str,
) -> bool {
    if protocol != Protocol::OpenAi
        || path != "/v1/realtime"
        || !is_websocket_upgrade_parts(method, headers)
    {
        return false;
    }
    split_ws_subprotocols(headers).iter().any(|entry| {
        if entry.len() <= OPENAI_WS_AUTH_SUBPROTOCOL_PREFIX.len() {
            return false;
        }
        let (prefix, token) = entry.split_at(OPENAI_WS_AUTH_SUBPROTOCOL_PREFIX.len());
        prefix.eq_ignore_ascii_case(OPENAI_WS_AUTH_SUBPROTOCOL_PREFIX)
            && constant_time_token_eq(token, expected_token)
    })
}

fn strip_openai_auth_subprotocols(headers: &mut HeaderMap) {
    if !headers.contains_key("sec-websocket-protocol") {
        return;
    }
    let kept: Vec<String> = split_ws_subprotocols(headers)
        .into_iter()
        .filter(|entry| {
            !(entry.len() >= OPENAI_WS_AUTH_SUBPROTOCOL_PREFIX.len()
                && entry[..OPENAI_WS_AUTH_SUBPROTOCOL_PREFIX.len()]
                    .eq_ignore_ascii_case(OPENAI_WS_AUTH_SUBPROTOCOL_PREFIX))
        })
        .collect();
    headers.remove("sec-websocket-protocol");
    if !kept.is_empty() {
        if let Ok(value) = axum::http::HeaderValue::from_str(&kept.join(", ")) {
            headers.insert("sec-websocket-protocol", value);
        }
    }
}

fn native_router(state: Arc<AppState>) -> Router {
    let admin = Router::new()
        .route("/admin/status", get(admin_status))
        .route("/admin/profiles", get(admin_profiles))
        .route("/admin/profiles/reasoning-effort", post(admin_set_reasoning_effort))
        .route("/admin/profiles/identity-override", post(admin_set_identity_override))
        .route("/admin/gemini-thinking-level", post(admin_set_gemini_thinking_level))
        .route("/admin/active-profile", post(admin_set_active_profile))
        .route("/admin/reload-profiles", post(admin_reload_profiles))
        .route("/admin/profiles/test", post(admin_profile_test))
        .route("/admin/profiles/deep-test", post(admin_profile_deep_test))
        .route("/admin/openai/diagnostics", get(admin_openai_diagnostics))
        .route("/admin/shutdown", post(admin_shutdown))
        .route_layer(middleware::from_fn_with_state(state.clone(), admin_auth));
    Router::new()
        .merge(admin)
        .route("/health", get(health))
        .fallback(native_request)
        .with_state(state)
}

fn bearer_token(headers: &HeaderMap) -> Option<String> {
    if let Some((scheme, value)) = headers
        .get(AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split_once(' '))
    {
        if scheme.eq_ignore_ascii_case("bearer") {
            return Some(value.into());
        }
    }
    headers
        .get("x-api-key")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned)
}

fn relay_error(protocol: Protocol, status: StatusCode, message: &str) -> Response {
    let kind = match status {
        StatusCode::UNAUTHORIZED => "authentication_error",
        StatusCode::NOT_FOUND => "not_found_error",
        s if s.is_client_error() => "invalid_request_error",
        _ => "api_error",
    };
    let value = match protocol {
        Protocol::Gemini => {
            json!({"error":{"code":status.as_u16(),"message":message,"status":match status {
            StatusCode::UNAUTHORIZED=>"UNAUTHENTICATED",StatusCode::NOT_FOUND=>"NOT_FOUND",StatusCode::BAD_REQUEST=>"INVALID_ARGUMENT",StatusCode::GATEWAY_TIMEOUT=>"DEADLINE_EXCEEDED",_=>"UNAVAILABLE"}}})
        }
        Protocol::OpenAi => {
            json!({"error":{"message":message,"type":kind,"param":null,"code":kind}})
        }
        Protocol::Anthropic => json!({"type":"error","error":{"type":kind,"message":message}}),
    };
    (status, Json(value)).into_response()
}

async fn admin_auth(State(state): State<Arc<AppState>>, req: Request, next: Next) -> Response {
    if local_request_authorized(req.headers(), &state.local_auth_token) {
        return next.run(req).await;
    }
    relay_error(
        Protocol::OpenAi,
        StatusCode::UNAUTHORIZED,
        "Missing or invalid local bridge token",
    )
}

fn canonical_messages_path(path: &str) -> Option<&'static str> {
    match path {
        "/v1/messages" | "/v1/messages/" => Some("/v1/messages"),
        "/v1/messages/count_tokens" | "/v1/messages/count_tokens/" => {
            Some("/v1/messages/count_tokens")
        }
        _ => None,
    }
}

async fn native_request(State(state): State<Arc<AppState>>, req: Request) -> Response {
    let path = req.uri().path();
    let Some(first) = [Protocol::OpenAi, Protocol::Anthropic, Protocol::Gemini]
        .into_iter()
        .find(|p| accepts_path(*p, path))
    else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let profile = active_provider_profile(&state);
    let protocol = profile
        .as_ref()
        .map(|p| p.protocol)
        .filter(|p| accepts_path(*p, path))
        .unwrap_or(first);
    let gemini_auth = protocol == Protocol::Gemini
        && (req
            .headers()
            .get("x-goog-api-key")
            .and_then(|h| h.to_str().ok())
            .is_some_and(|v| constant_time_token_eq(v, &state.local_auth_token))
            || url::form_urlencoded::parse(req.uri().query().unwrap_or("").as_bytes())
                .any(|(k, v)| k == "key" && constant_time_token_eq(&v, &state.local_auth_token)));
    let realtime_ws_auth = openai_realtime_ws_subprotocol_authorized(
        protocol,
        req.method(),
        path,
        req.headers(),
        &state.local_auth_token,
    );
    if !local_request_authorized(req.headers(), &state.local_auth_token)
        && !gemini_auth
        && !realtime_ws_auth
    {
        return relay_error(
            protocol,
            StatusCode::UNAUTHORIZED,
            "Missing or invalid local bridge token",
        );
    }
    let Some(profile) = profile else {
        let message = active_provider_issue(&state)
            .map(|issue| issue.message)
            .unwrap_or_else(|| "No active native provider".to_string());
        return relay_error(protocol, StatusCode::SERVICE_UNAVAILABLE, &message);
    };
    if profile.route_messages
        && req.method() == reqwest::Method::POST
        && canonical_messages_path(path).is_some()
    {
        return match messages_route::prepare(&profile, req).await {
            Ok(req) => forward_native(&profile, &state, req).await,
            Err(response) => response,
        };
    }
    if profile.protocol == Protocol::Gemini
        && matches!(path, "/v1/messages" | "/v1/messages/count_tokens")
    {
        if req.method() != reqwest::Method::POST {
            return relay_error(
                Protocol::Anthropic,
                StatusCode::METHOD_NOT_ALLOWED,
                "Use POST for Messages",
            );
        }
        return gemini_messages::handle(&profile, &state, req).await;
    }
    if profile.protocol == Protocol::OpenAi && canonical_messages_path(path).is_some() {
        if req.method() != reqwest::Method::POST {
            return relay_error(
                Protocol::Anthropic,
                StatusCode::METHOD_NOT_ALLOWED,
                "Use POST for Messages",
            );
        }
        return openai_messages::handle(&profile, &state, req).await;
    }
    if !accepts_path(profile.protocol, path) {
        return relay_error(
            protocol,
            StatusCode::BAD_REQUEST,
            "The active provider uses a different protocol",
        );
    }
    forward_native(&profile, &state, req).await
}

fn safe_path(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    !path.contains("//")
        && !path.contains('\\')
        && !path.split('/').any(|p| p == "." || p == "..")
        && !["%2e", "%2f", "%5c", "%25"]
            .iter()
            .any(|escape| lower.contains(escape))
}

fn forward_url(profile: &ProviderProfile, uri: &Uri) -> Result<Url, &'static str> {
    let path = uri.path();
    if !safe_path(path) {
        return Err("Invalid native resource path");
    }
    let path = canonical_messages_path(path).unwrap_or(path);
    let base_path = profile.base_url.path().trim_end_matches('/');
    let mut url = profile.base_url.clone();
    let method_path = path
        .strip_prefix("/v1/")
        .unwrap_or("")
        .trim_end_matches('/');
    let override_suffix = match profile.protocol {
        Protocol::Gemini
            if profile.creation_path == "generateContent" && path.ends_with(":generateContent") =>
        {
            Some("generateContent")
        }
        Protocol::Gemini => path.splitn(3, '/').nth(2),
        _ => Some(method_path),
    }
    .and_then(|p| p.strip_prefix(profile.creation_path))
    .filter(|suffix| suffix.is_empty() || suffix.starts_with('/'));
    if let (Some(endpoint), Some(suffix)) = (&profile.endpoint, override_suffix) {
        url = endpoint.clone();
        let full = format!("{}{suffix}", url.path().trim_end_matches('/'));
        url.set_path(&full);
    } else {
        let full = match profile.protocol {
            Protocol::OpenAi if base_path.is_empty() => format!("{base_path}{path}"),
            Protocol::OpenAi => format!("{base_path}/{method_path}"),
            Protocol::Anthropic if base_path.ends_with("/v1") => {
                format!("{base_path}/{method_path}")
            }
            Protocol::Anthropic => format!("{base_path}{path}"),
            Protocol::Gemini => {
                let root = base_path
                    .rsplit_once('/')
                    .and_then(|(prefix, last)| {
                        matches!(last, "v1beta" | "v1alpha" | "v1").then_some(prefix)
                    })
                    .unwrap_or(base_path);
                format!("{root}{path}")
            }
        };
        url.set_path(&full);
    }
    if let Some(query) = uri.query() {
        // Keep native query bytes (including ordering, repeats and escaping).
        // Never send the local credential, or override a configured query key.
        let fixed: Vec<String> = url.query_pairs().map(|(k, _)| k.into_owned()).collect();
        let forwarded: Vec<_> = query
            .split('&')
            .filter(|pair| {
                let Some((key, _)) = url::form_urlencoded::parse(pair.as_bytes()).next() else {
                    return false;
                };
                !matches!(key.as_ref(), "key" | "api_key" | "api-key" | "access_token")
                    && !fixed.contains(&key.to_string())
            })
            .collect();
        if !forwarded.is_empty() {
            let mut raw = url.query().unwrap_or("").to_string();
            if !raw.is_empty() {
                raw.push('&');
            }
            raw.push_str(&forwarded.join("&"));
            url.set_query(Some(&raw));
        }
    }
    Ok(url)
}

fn relay_headers(headers: &HeaderMap, websocket: bool) -> HeaderMap {
    let mut out = headers.clone();
    for value in headers.get_all("connection") {
        if let Ok(list) = value.to_str() {
            for name in list.split(',') {
                out.remove(name.trim());
            }
        }
    }
    for name in [
        "authorization",
        "x-api-key",
        "api-key",
        "x-goog-api-key",
        "proxy-authorization",
        "cookie",
        "set-cookie",
        "host",
        "connection",
        "keep-alive",
        "proxy-authenticate",
        "proxy-connection",
        "te",
        "trailer",
        "transfer-encoding",
        "upgrade",
        "forwarded",
        "x-forwarded-for",
        "x-forwarded-host",
        "x-forwarded-proto",
    ] {
        out.remove(name);
    }
    if websocket {
        out.insert("upgrade", axum::http::HeaderValue::from_static("websocket"));
        out.insert(
            "connection",
            axum::http::HeaderValue::from_static("upgrade"),
        );
    }
    out
}

async fn forward_native(profile: &ProviderProfile, state: &AppState, mut req: Request) -> Response {
    let url = match forward_url(profile, req.uri()) {
        Ok(url) => url,
        Err(e) => return relay_error(profile.protocol, StatusCode::BAD_REQUEST, e),
    };
    let credential = match (profile.credential.as_deref(), profile.managed_key) {
        (Some(key), _) => Some(key),
        (None, true) => state.fallback_api_key.as_deref(),
        (None, false) => None,
    };
    let Some(key) = credential else {
        return relay_error(
            profile.protocol,
            StatusCode::SERVICE_UNAVAILABLE,
            "Provider credential is unavailable",
        );
    };
    let websocket = is_websocket_upgrade_parts(req.method(), req.headers());
    if websocket
        && !matches!(req.uri().path(), "/v1/responses" | "/v1/realtime")
        && !req.uri().path().starts_with("/ws/")
    {
        return relay_error(
            profile.protocol,
            StatusCode::BAD_REQUEST,
            "Unsupported WebSocket resource",
        );
    }
    let client_upgrade = websocket.then(|| hyper::upgrade::on(&mut req));
    let (parts, body) = req.into_parts();
    let mut headers = relay_headers(&parts.headers, websocket);
    strip_openai_auth_subprotocols(&mut headers);
    if profile.protocol == Protocol::Anthropic {
        headers
            .entry("anthropic-version")
            .or_insert(axum::http::HeaderValue::from_static("2023-06-01"));
    }
    let mut builder = profile
        .client
        .request(parts.method.clone(), url)
        .headers(headers);
    if profile.credential_header == "authorization" {
        builder = builder.bearer_auth(key);
    } else {
        builder = builder.header(profile.credential_header, key);
    }
    if websocket {
        builder = builder.version(reqwest::Version::HTTP_11);
    }
    if !websocket
        && (!matches!(parts.method, reqwest::Method::GET | reqwest::Method::HEAD)
            || parts.headers.contains_key("transfer-encoding")
            || parts.headers.contains_key("content-length"))
    {
        builder = builder.body(reqwest::Body::wrap_stream(body.into_data_stream()));
    }
    let upstream = match tokio::time::timeout(NATIVE_HEADER_TIMEOUT, builder.send()).await {
        Ok(Ok(r)) => r,
        Err(_) => return relay_error(profile.protocol, StatusCode::GATEWAY_TIMEOUT,
            "Native upstream response headers timed out"),
        Ok(Err(e)) => {
            return relay_error(
                profile.protocol,
                if e.is_timeout() {
                    StatusCode::GATEWAY_TIMEOUT
                } else {
                    StatusCode::BAD_GATEWAY
                },
                "Cannot reach native upstream",
            )
        }
    };
    let status = upstream.status();
    let switching = status == StatusCode::SWITCHING_PROTOCOLS;
    let mut headers = relay_headers(upstream.headers(), switching);
    // Same-origin Gemini resumable upload sessions must continue through this bridge.
    if profile.protocol == Protocol::Gemini {
        if let Some(raw) = headers
            .get("x-goog-upload-url")
            .and_then(|v| v.to_str().ok())
        {
            if let Ok(session) = Url::parse(raw) {
                if session.origin() == profile.base_url.origin() {
                    if let Some(pos) = session.path().find("/upload/") {
                        let mut local =
                            format!("http://{}{}", state.listen, &session.path()[pos..]);
                        if let Some(query) = session.query() {
                            local.push('?');
                            local.push_str(query);
                        }
                        if let Ok(value) = local.parse() {
                            headers.insert("x-goog-upload-url", value);
                        }
                    }
                }
            }
        }
    }
    let mut response = if switching {
        let Some(client_upgrade) = client_upgrade else {
            return relay_error(
                profile.protocol,
                StatusCode::BAD_GATEWAY,
                "Unexpected upstream upgrade",
            );
        };
        tokio::spawn(async move {
            if let (Ok(client), Ok(mut remote)) = tokio::join!(client_upgrade, upstream.upgrade()) {
                let mut local = hyper_util::rt::TokioIo::new(client);
                let _ = tokio::io::copy_bidirectional(&mut local, &mut remote).await;
            }
        });
        Response::new(Body::empty())
    } else {
        Response::new(Body::from_stream(upstream_with_idle_timeout(
            upstream.bytes_stream(), NATIVE_STREAM_IDLE_TIMEOUT)))
    };
    *response.status_mut() = status;
    *response.headers_mut() = headers;
    response
}
