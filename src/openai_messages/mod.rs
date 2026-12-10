//! Claude Code Messages ingress (`/v1/messages` and `/v1/messages/count_tokens`)
//! adapted to native OpenAI Responses or Chat Completions profiles.
use super::*;
use axum::http::HeaderValue;
use axum::response::sse::{Event, KeepAlive, Sse};
use futures_util::{stream, Stream, StreamExt};
use indexmap::IndexMap;
use std::collections::VecDeque;
use std::convert::Infallible;

include!("common.rs");
include!("chat.rs");
include!("responses.rs");
include!("continuation.rs");

#[cfg(test)]
mod continuation_tests;
#[cfg(test)]
mod audit_tests;

fn apply_provider_credential(
    builder: reqwest::RequestBuilder,
    profile: &ProviderProfile,
    key: &str,
) -> reqwest::RequestBuilder {
    if profile.credential_header == "authorization" {
        builder.bearer_auth(key)
    } else {
        builder.header(profile.credential_header, key)
    }
}

pub(super) async fn handle(native: &ProviderProfile, state: &AppState, req: Request) -> Response {
    let counting = req.uri().path().ends_with("/count_tokens");
    let session = req.headers().get("x-claude-bridge-session-id")
        .and_then(|v| v.to_str().ok()).map(str::to_owned);
    let key = match (native.credential.as_deref(), native.managed_key) {
        (Some(key), _) => Some(key),
        (None, true) => state.fallback_api_key.as_deref(),
        (None, false) => None,
    };
    let Some(key) = key else {
        return anthropic_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "api_error",
            "OpenAI provider credential is unavailable",
        );
    };

    let body = match axum::body::to_bytes(req.into_body(), MAX_MESSAGES_REQUEST_BYTES).await {
        Ok(bytes) => bytes,
        Err(_) => {
            return anthropic_error(
                StatusCode::PAYLOAD_TOO_LARGE,
                "request_too_large",
                "Cannot read Messages body within 64 MiB",
            )
        }
    };
    let request: Value = match serde_json::from_slice::<Value>(&body) {
        Ok(value) if value.is_object() => value,
        _ => {
            return anthropic_error(
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                "Expected a JSON object Messages request",
            )
        }
    };

    if counting {
        handle_count_tokens(native, key, &request, session.as_deref(), state.openai_continuations.clone()).await
    } else {
        handle_create_message(native, key, &request, session.as_deref(), state.openai_continuations.clone()).await
    }
}

async fn handle_count_tokens(
    profile: &ProviderProfile,
    key: &str,
    request: &Value,
    session: Option<&str>,
    cache: Arc<RwLock<ResponsesContinuationCache>>,
) -> Response {
    let is_responses = profile.creation_path == "responses";
    if !is_responses {
        // Validate the request with the exact Chat mapping rules so unsupported
        // content is surfaced rather than silently miscounted.
        if let Err(message) = build_chat_request(profile, request, false) {
            return anthropic_error(StatusCode::BAD_REQUEST, "invalid_request_error", &message);
        }
        return anthropic_token_count_response(
            estimate_anthropic_input_tokens(request),
            "estimated-fallback",
        );
    }

    let wire = match ResponsesReplay::prepare(profile, key, request, session, cache, false) {
        Ok(replay) => replay.count_wire(),
        Err(message) => {
            return anthropic_error(StatusCode::BAD_REQUEST, "invalid_request_error", &message)
        }
    };
    let count_url = match forward_url(profile, &Uri::from_static("/v1/responses/input_tokens")) {
        Ok(url) => url,
        Err(message) => {
            return anthropic_error(StatusCode::BAD_REQUEST, "invalid_request_error", message)
        }
    };

    let native_count = async {
        let response = apply_provider_credential(profile.client.post(count_url), profile, key)
            .json(&wire)
            .send()
            .await
            .ok()?
            .error_for_status()
            .ok()?;
        let bytes = read_response_bytes_limited(response, MAX_UPSTREAM_RESPONSE_BYTES)
            .await
            .ok()?;
        let value: Value = serde_json::from_slice(&bytes).ok()?;
        usize::try_from(value.get("input_tokens")?.as_u64()?).ok()
    };

    match tokio::time::timeout(COUNT_TOKENS_TIMEOUT, native_count).await {
        Ok(Some(tokens)) => anthropic_token_count_response(tokens, "openai-native"),
        _ => anthropic_token_count_response(
            estimate_anthropic_input_tokens(request),
            "estimated-fallback",
        ),
    }
}

async fn handle_create_message(
    profile: &ProviderProfile,
    key: &str,
    request: &Value,
    session: Option<&str>,
    cache: Arc<RwLock<ResponsesContinuationCache>>,
) -> Response {
    let stream = request
        .get("stream")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let is_responses = profile.creation_path == "responses";

    // Select the single configured upstream endpoint strictly from profile.creation_path.
    // Never retry or fall back to the other OpenAI endpoint after a generation failure.
    let mut replay = None;
    let (target_uri, wire) = if is_responses {
        match ResponsesReplay::prepare(profile, key, request, session, cache, stream) {
            Ok(prepared) => {
                let wire = prepared.wire.clone();
                replay = Some(prepared);
                (Uri::from_static("/v1/responses"), wire)
            }
            Err(message) => {
                return anthropic_error(StatusCode::BAD_REQUEST, "invalid_request_error", &message)
            }
        }
    } else {
        match build_chat_request(profile, request, stream) {
            Ok(body) => (Uri::from_static("/v1/chat/completions"), body),
            Err(message) => {
                return anthropic_error(StatusCode::BAD_REQUEST, "invalid_request_error", &message)
            }
        }
    };

    let url = match forward_url(profile, &target_uri) {
        Ok(url) => url,
        Err(message) => {
            return anthropic_error(StatusCode::BAD_REQUEST, "invalid_request_error", message)
        }
    };

    let send = apply_provider_credential(profile.client.post(url), profile, key)
        .json(&wire)
        .send();
    let upstream = match tokio::time::timeout(OPENAI_RESPONSE_TIMEOUT, send).await {
        Ok(Ok(resp)) => resp,
        Err(_) => return anthropic_error(StatusCode::GATEWAY_TIMEOUT, "api_error", "OpenAI response headers timed out"),
        Ok(Err(err)) => {
            let status = if err.is_timeout() {
                StatusCode::GATEWAY_TIMEOUT
            } else {
                StatusCode::BAD_GATEWAY
            };
            return anthropic_error(status, "api_error", "Cannot reach OpenAI upstream");
        }
    };

    let status = upstream.status();
    if !status.is_success() {
        let bytes = read_response_bytes_limited(upstream, MAX_UPSTREAM_RESPONSE_BYTES)
            .await
            .unwrap_or_default();
        let message = serde_json::from_slice::<Value>(&bytes)
            .ok()
            .map(|v| safe_error_message(&v))
            .unwrap_or_else(|| {
                let text = String::from_utf8_lossy(&bytes);
                let trimmed = text.trim();
                if trimmed.is_empty() {
                    format!("Upstream OpenAI returned HTTP {}", status.as_u16())
                } else {
                    trimmed.chars().take(400).collect()
                }
            });
        let (mapped_status, error_type) = map_upstream_error_status(status, &message);
        return anthropic_error(mapped_status, error_type, &message);
    }

    if !stream {
        let bytes = match read_response_bytes_limited(upstream, MAX_UPSTREAM_RESPONSE_BYTES).await {
            Ok(bytes) => bytes,
            Err(message) => return anthropic_error(StatusCode::BAD_GATEWAY, "api_error", &message),
        };
        let value: Value = match serde_json::from_slice(&bytes) {
            Ok(value) => value,
            Err(err) => {
                return anthropic_error(
                    StatusCode::BAD_GATEWAY,
                    "api_error",
                    &format!("Invalid JSON in upstream OpenAI response: {err}"),
                )
            }
        };
        let translated = if is_responses {
            translate_responses_response(&profile.model, &value)
        } else {
            translate_chat_response(&profile.model, &value)
        };
        return match translated {
            Ok(message) => {
                if let Some(replay) = &replay {
                    replay.remember(&value, &message);
                }
                let mut response = Json(message).into_response();
                if let Some(replay) = &replay {
                    response.headers_mut().insert("x-claude-bridge-reasoning", HeaderValue::from_static(replay.status));
                    response.headers_mut().insert("x-claude-bridge-replayed-reasoning-items",
                        HeaderValue::from_str(&replay.replayed_reasoning_items().to_string()).unwrap());
                }
                response
            }
            Err(message) => anthropic_error(StatusCode::BAD_GATEWAY, "api_error", &message),
        };
    }

    if is_responses {
        let replay_status = replay.as_ref().map(|r| r.status).unwrap_or("fresh");
        let replayed_items = replay.as_ref().map_or(0, ResponsesReplay::replayed_reasoning_items);
        let mut translator = ResponsesStreamTranslator::new(profile.model.clone());
        translator.replay = replay;
        let initial = match translator.start_events() {
            Ok(events) => events,
            Err(message) => {
                return anthropic_error(StatusCode::INTERNAL_SERVER_ERROR, "api_error", &message)
            }
        };
        let mut response = Sse::new(build_anthropic_sse_stream(
            upstream,
            initial,
            StreamTranslator::Responses(Box::new(translator)),
        ))
        .keep_alive(KeepAlive::default())
        .into_response();
        response.headers_mut().insert("x-claude-bridge-reasoning", HeaderValue::from_static(replay_status));
        response.headers_mut().insert("x-claude-bridge-replayed-reasoning-items",
            HeaderValue::from_str(&replayed_items.to_string()).unwrap());
        response
    } else {
        let translator = ChatStreamTranslator::new(profile.model.clone());
        let initial = match translator.start_events() {
            Ok(events) => events,
            Err(message) => {
                return anthropic_error(StatusCode::INTERNAL_SERVER_ERROR, "api_error", &message)
            }
        };
        Sse::new(build_anthropic_sse_stream(
            upstream,
            initial,
            StreamTranslator::Chat(translator),
        ))
        .keep_alive(KeepAlive::default())
        .into_response()
    }
}

enum StreamTranslator {
    Chat(ChatStreamTranslator),
    Responses(Box<ResponsesStreamTranslator>),
}

impl StreamTranslator {
    fn finished(&self) -> bool {
        match self {
            Self::Chat(t) => t.finished,
            Self::Responses(t) => t.finished,
        }
    }

    fn process_frame(&mut self, frame: &SseFrame) -> Result<Vec<Event>, String> {
        match self {
            Self::Chat(t) => t.process_frame(frame),
            Self::Responses(t) => t.process_frame(frame),
        }
    }

    fn finish_eof(&mut self) -> Result<Vec<Event>, String> {
        match self {
            Self::Chat(t) => t.finish_eof(),
            Self::Responses(t) => t.finish_eof(),
        }
    }
}

struct OpenAiSseDriver<S> {
    upstream: S,
    decoder: SseFrameDecoder,
    translator: StreamTranslator,
    queue: VecDeque<Event>,
    done: bool,
}

fn build_anthropic_sse_stream(
    upstream: reqwest::Response,
    initial_events: Vec<Event>,
    translator: StreamTranslator,
) -> impl Stream<Item = Result<Event, Infallible>> + Send + 'static {
    let driver = OpenAiSseDriver {
        upstream: Box::pin(upstream_with_idle_timeout(upstream.bytes_stream(), OPENAI_RESPONSE_TIMEOUT)),
        decoder: SseFrameDecoder::default(),
        translator,
        queue: initial_events.into_iter().collect(),
        done: false,
    };

    stream::unfold(driver, |mut driver| async move {
        loop {
            if let Some(event) = driver.queue.pop_front() {
                return Some((Ok(event), driver));
            }
            if driver.done {
                return None;
            }
            match driver.upstream.next().await {
                Some(Ok(bytes)) => match driver.decoder.push_bytes(&bytes) {
                    Ok(frames) => {
                        for frame in frames {
                            match driver.translator.process_frame(&frame) {
                                Ok(events) => {
                                    driver.queue.extend(events);
                                    if driver.translator.finished() {
                                        driver.done = true;
                                        break;
                                    }
                                }
                                Err(message) => {
                                    driver
                                        .queue
                                        .push_back(anthropic_stream_error_event("api_error", &message));
                                    driver.done = true;
                                    break;
                                }
                            }
                        }
                    }
                    Err(message) => {
                        driver
                            .queue
                            .push_back(anthropic_stream_error_event("api_error", &message));
                        driver.done = true;
                    }
                },
                Some(Err(err)) => {
                    driver.queue.push_back(anthropic_stream_error_event(
                        "api_error",
                        &format!("Upstream stream transport failed: {err}"),
                    ));
                    driver.done = true;
                }
                None => {
                    driver.done = true;
                    match driver.decoder.finish() {
                        Ok(frames) => {
                            let mut failed = false;
                            for frame in frames {
                                match driver.translator.process_frame(&frame) {
                                    Ok(events) => driver.queue.extend(events),
                                    Err(message) => {
                                        driver.queue.push_back(anthropic_stream_error_event(
                                            "api_error",
                                            &message,
                                        ));
                                        failed = true;
                                        break;
                                    }
                                }
                            }
                            if !failed {
                                match driver.translator.finish_eof() {
                                    Ok(events) => driver.queue.extend(events),
                                    Err(message) => {
                                        driver.queue.push_back(anthropic_stream_error_event(
                                            "api_error",
                                            &message,
                                        ));
                                    }
                                }
                            }
                        }
                        Err(message) => {
                            driver
                                .queue
                                .push_back(anthropic_stream_error_event("api_error", &message));
                        }
                    }
                }
            }
        }
    })
}
