#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Protocol {
    Gemini,
    OpenAi,
    Anthropic,
}

impl Protocol {
    fn as_str(self) -> &'static str {
        match self {
            Self::Gemini => "gemini",
            Self::OpenAi => "openai",
            Self::Anthropic => "anthropic",
        }
    }
}

#[derive(Clone)]
struct ProviderProfile {
    file_name: String,
    display_name: String,
    model: String,
    protocol: Protocol,
    base_url: Url,
    // A full endpoint override applies only to the configured creation method.
    endpoint: Option<Url>,
    creation_path: &'static str,
    reasoning_effort: Option<String>,
    credential_header: &'static str,
    credential: Option<String>,
    managed_key: bool,
    proxy_url: Option<String>,
    client: Client,
    gemini_options: Option<Arc<gemini_messages::GeminiOptions>>,
    context_window: Option<u64>,
}

impl ProviderProfile {
    fn apply_reasoning_effort(&self, body: &mut Map<String, Value>) {
        if self.protocol == Protocol::Gemini {
            if let Some(level) = gemini_messages::effective_level(self) {
                body.insert("generation_config".into(), json!({"thinking_level":level}));
            }
            return;
        }
        if let Some(effort) = &self.reasoning_effort {
            if self.creation_path == "responses" {
                body.insert("reasoning".into(), json!({"effort": effort}));
            } else {
                body.insert("reasoning_effort".into(), json!(effort));
            }
        }
    }

    fn transport_name(&self) -> &'static str {
        match (self.protocol, self.creation_path) {
            (Protocol::OpenAi, "responses") => "openai-responses",
            (Protocol::OpenAi, _) => "openai-chat",
            (Protocol::Gemini, "interactions") => "gemini-interactions",
            (Protocol::Gemini, _) => "gemini",
            (Protocol::Anthropic, _) => "anthropic",
        }
    }
}

struct AppState {
    openai_continuations: Arc<RwLock<openai_messages::ResponsesContinuationCache>>,
    gemini_continuations: Arc<RwLock<gemini_messages::InteractionContinuationCache>>,
    routing: RwLock<ProviderRoutingState>,
    shutdown_tx: tokio::sync::watch::Sender<bool>,
    local_auth_token: String,
    fallback_api_key: Option<String>,
    settings_dir: PathBuf,
    providers_dir: PathBuf,
    bridge_state_path: PathBuf,
    listen: SocketAddr,
    // Startup environment fallback; reload reads the current persisted override.
    gemini_proxy: Option<String>,
    admin_state_lock: tokio::sync::Mutex<()>,
}

struct ProviderRoutingState {
    profiles: Vec<ProviderProfile>,
    active_file: String,
}
