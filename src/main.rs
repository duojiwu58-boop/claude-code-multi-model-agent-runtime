//! Authenticated loopback HTTP relay for native Gemini, OpenAI and Anthropic APIs.
mod gemini_messages;
mod messages_route;
mod openai_messages;
mod windows_service;

use axum::{
    body::Body,
    extract::{Request, State},
    http::{header::AUTHORIZATION, HeaderMap, StatusCode, Uri},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use reqwest::{Client, Proxy};
use serde_json::{json, Map, Value};
use std::{
    collections::hash_map::DefaultHasher,
    env, fs,
    hash::{Hash, Hasher},
    io::Write,
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::{Arc, RwLock},
    time::{Duration, Instant, UNIX_EPOCH},
};
use tracing::{error, info, warn};
use tracing_appender::non_blocking::WorkerGuard;
use url::Url;
use uuid::Uuid;

const UPSTREAM_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const GRACEFUL_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(30);

include!("core.rs");
include!("provider.rs");
include!("native_forward.rs");
include!("admin.rs");
include!("runtime.rs");

#[cfg(test)]
mod tests;
