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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ProfileSource {
    Native,
    Legacy,
}

impl ProfileSource {
    fn as_str(self) -> &'static str {
        match self {
            Self::Native => "native",
            Self::Legacy => "legacy",
        }
    }

    fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "native" => Some(Self::Native),
            "legacy" => Some(Self::Legacy),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NativeSkipReason {
    Disabled,
    RetiredOrLoopback,
}

impl NativeSkipReason {
    fn as_str(self) -> &'static str {
        match self {
            Self::Disabled => "disabled",
            Self::RetiredOrLoopback => "skipped",
        }
    }
}

#[derive(Clone, Debug)]
struct SkippedNativeProfile {
    file_name: String,
    reason: NativeSkipReason,
    detail: String,
}

#[derive(Clone)]
struct ProviderProfile {
    file_name: String,
    source: ProfileSource,
    display_name: String,
    model: String,
    route_messages: bool,
    identity: Option<String>,
    default_identity: Option<String>,
    configured_identity_label: Option<String>,
    runtime_identity_override: Option<bool>,
    protocol: Protocol,
    base_url: Url,
    // A full endpoint override applies only to the configured creation method.
    endpoint: Option<Url>,
    creation_path: &'static str,
    default_reasoning_effort: Option<String>,
    reasoning_effort: Option<String>,
    credential_header: &'static str,
    credential: Option<String>,
    managed_key: bool,
    proxy_url: Option<String>,
    client: Client,
    gemini_options: Option<Arc<gemini_messages::GeminiOptions>>,
    openai_options: Option<Arc<openai_messages::OpenAiProfileOptions>>,
    context_window: Option<u64>,
}

impl ProviderProfile {
    fn is_deepseek_anthropic(&self) -> bool {
        self.protocol == Protocol::Anthropic
            && (self.model.to_ascii_lowercase().starts_with("deepseek-")
                || self.base_url.host_str().is_some_and(|host| {
                    host.trim_end_matches('.')
                        .eq_ignore_ascii_case("api.deepseek.com")
                }))
    }

    fn openai_capabilities(&self) -> openai_messages::OpenAiModelCapabilities {
        openai_messages::capabilities_for_model(&self.model)
    }

    fn effective_context_window(&self) -> Option<u64> {
        self.context_window.or_else(|| {
            (self.protocol == Protocol::OpenAi)
                .then(|| self.openai_capabilities().context_window)
                .flatten()
        })
    }

    fn apply_runtime_identity_override(&mut self, runtime_override: Option<bool>) {
        self.runtime_identity_override = runtime_override;
        self.identity = match runtime_override {
            Some(false) => None,
            Some(true) => Some(
                self.configured_identity_label
                    .clone()
                    .unwrap_or_else(|| self.model.clone()),
            ),
            None => self.default_identity.clone(),
        };
    }

    fn reasoning_effort_choices(&self) -> &'static [&'static str] {
        match self.protocol {
            Protocol::OpenAi => self
                .openai_capabilities()
                .effort_choices(self.creation_path == "responses"),
            Protocol::Gemini => gemini_messages::thinking_choices(self),
            Protocol::Anthropic if self.is_deepseek_anthropic() => DEEPSEEK_EFFORT_CHOICES,
            Protocol::Anthropic => &[],
        }
    }

    fn effective_openai_effort(&self) -> Option<&str> {
        if self.protocol != Protocol::OpenAi {
            return None;
        }
        let is_responses = self.creation_path == "responses";
        let caps = self.openai_capabilities();
        match self.reasoning_effort.as_deref() {
            Some("default") => None,
            Some(effort) if caps.supports_effort(effort, is_responses) => Some(effort),
            Some(_) => None,
            None => self
                .default_reasoning_effort
                .as_deref()
                .filter(|effort| caps.supports_effort(effort, is_responses)),
        }
    }

    fn effective_deepseek_effort(&self) -> Option<&str> {
        if !self.is_deepseek_anthropic() {
            return None;
        }
        match self.reasoning_effort.as_deref() {
            Some("default") => None,
            Some(effort) => Some(effort),
            None => self.default_reasoning_effort.as_deref(),
        }
    }

    fn selected_reasoning_effort(&self) -> Option<String> {
        match self.protocol {
            Protocol::OpenAi => Some(
                self.effective_openai_effort()
                    .unwrap_or("default")
                    .to_owned(),
            ),
            Protocol::Gemini => gemini_messages::selected_level(self),
            Protocol::Anthropic if self.is_deepseek_anthropic() => Some(
                self.effective_deepseek_effort()
                    .unwrap_or("default")
                    .to_owned(),
            ),
            Protocol::Anthropic => None,
        }
    }

    fn apply_reasoning_effort(&self, body: &mut Map<String, Value>) {
        if self.protocol == Protocol::Gemini {
            if let Some(level) = gemini_messages::effective_level(self) {
                if self.creation_path == "generateContent" {
                    let config = body.entry("generationConfig").or_insert_with(|| json!({}));
                    config["thinkingConfig"] = json!({"thinkingLevel":level.to_ascii_uppercase()});
                } else {
                    let config = body.entry("generation_config").or_insert_with(|| json!({}));
                    config["thinking_level"] = json!(level);
                }
            }
            return;
        }
        if self.protocol == Protocol::Anthropic {
            if let Some(effort) = self.effective_deepseek_effort() {
                apply_deepseek_effort_to_map(body, effort);
            }
            return;
        }
        let effort = self.effective_openai_effort();
        if self.creation_path == "responses" {
            let reasoning_context = self
                .openai_options
                .as_deref()
                .and_then(|opts| opts.reasoning_context.as_deref())
                .filter(|_| self.openai_capabilities().supports_reasoning_context);
            if effort.is_some() || reasoning_context.is_some() {
                let mut reasoning = body
                    .get("reasoning")
                    .and_then(Value::as_object)
                    .cloned()
                    .unwrap_or_default();
                if let Some(effort) = effort {
                    reasoning.insert("effort".into(), json!(effort));
                }
                if let Some(context) = reasoning_context {
                    reasoning.insert("context".into(), json!(context));
                }
                body.insert("reasoning".into(), Value::Object(reasoning));
            }
        } else if let Some(effort) = effort {
            body.insert("reasoning_effort".into(), json!(effort));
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

#[derive(Clone, Debug)]
struct ProfileLoadFailure {
    file_name: String,
    source: ProfileSource,
    error: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ActiveProfileIssue {
    code: &'static str,
    requested_file: Option<String>,
    message: String,
}

impl ActiveProfileIssue {
    fn to_json(&self) -> Value {
        json!({
            "code": self.code,
            "requested_file": self.requested_file,
            "message": self.message
        })
    }
}

struct AppState {
    openai_continuations: Arc<RwLock<openai_messages::ResponsesContinuationCache>>,
    openai_diagnostics: Arc<RwLock<openai_messages::OpenAiDiagnosticsStore>>,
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
    deep_probe_in_flight: std::sync::Mutex<std::collections::HashSet<String>>,
}

#[derive(Default)]
struct ProviderRoutingState {
    profiles: Vec<ProviderProfile>,
    active_file: String,
    active_issue: Option<ActiveProfileIssue>,
    failed_profiles: Vec<ProfileLoadFailure>,
    skipped_native_profiles: Vec<SkippedNativeProfile>,
}
