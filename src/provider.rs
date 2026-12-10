fn is_provider_profile_file_name(file_name: &str) -> bool {
    let file_name = file_name.to_ascii_lowercase();
    file_name.starts_with("settings - ") && file_name.ends_with(".json")
}

fn is_native_provider_file_name(file_name: &str) -> bool {
    file_name.to_ascii_lowercase().ends_with(".json")
        && !file_name.to_ascii_lowercase().ends_with(".example.json")
}

fn provider_profile_paths(
    directory: &Path,
    predicate: fn(&str) -> bool,
) -> Result<Vec<PathBuf>, String> {
    let entries = fs::read_dir(directory)
        .map_err(|err| format!("Cannot read '{}': {err}", directory.display()))?;
    let mut paths = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|err| err.to_string())?;
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Some(file_name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        if predicate(file_name) {
            paths.push(path);
        }
    }
    paths.sort_by_key(|path| {
        path.file_name()
            .map(|name| name.to_string_lossy().to_lowercase())
            .unwrap_or_default()
    });
    Ok(paths)
}

fn read_profile_json(path: &Path) -> Result<Value, String> {
    let text = fs::read_to_string(path)
        .map_err(|err| format!("Cannot read '{}': {err}", path.display()))?;
    let json_text = text.strip_prefix('\u{feff}').unwrap_or(&text);
    serde_json::from_str(json_text)
        .map_err(|err| format!("Invalid JSON in '{}': {err}", path.display()))
}

fn profile_string(object: &Map<String, Value>, names: &[&str]) -> Option<String> {
    names.iter().find_map(|name| {
        object
            .get(*name)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
    })
}

fn redact_url_credentials(value: &str) -> String {
    let Ok(mut url) = url::Url::parse(value) else {
        return "<invalid URL>".to_string();
    };
    if !url.username().is_empty() || url.password().is_some() {
        let _ = url.set_username("");
        let _ = url.set_password(None);
    }
    url.set_query(None);
    url.set_fragment(None);
    url.to_string()
}

fn build_provider_client(file_name: &str, proxy_url: Option<&str>) -> Result<Client, String> {
    let mut client_builder = Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(UPSTREAM_CONNECT_TIMEOUT);
    if let Some(proxy_url) = proxy_url {
        client_builder = client_builder.proxy(
            Proxy::all(proxy_url)
                .map_err(|err| format!("Invalid proxy in '{file_name}': {err}"))?,
        );
    } else {
        client_builder = client_builder.no_proxy();
    }
    client_builder
        .build()
        .map_err(|err| format!("Cannot create HTTP client for '{file_name}': {err}"))
}

fn provider_config_stamp(providers_dir: &Path, legacy_settings_dir: &Path) -> String {
    let mut paths = Vec::new();
    if let Ok(entries) = fs::read_dir(providers_dir) {
        paths.extend(entries.flatten().map(|entry| entry.path()).filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(is_native_provider_file_name)
        }));
    }
    if let Ok(entries) = fs::read_dir(legacy_settings_dir) {
        paths.extend(entries.flatten().map(|entry| entry.path()).filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(is_provider_profile_file_name)
        }));
    }
    paths.sort_by_key(|path| path.to_string_lossy().to_ascii_lowercase());

    let mut hasher = DefaultHasher::new();
    for path in &paths {
        let Some(file_name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        file_name.hash(&mut hasher);
        let Ok(metadata) = fs::metadata(path) else {
            continue;
        };
        metadata.len().hash(&mut hasher);
        if let Ok(modified) = metadata.modified() {
            if let Ok(duration) = modified.duration_since(UNIX_EPOCH) {
                duration.as_nanos().hash(&mut hasher);
            }
        }
        if let Ok(contents) = fs::read(path) {
            contents.hash(&mut hasher);
        }
    }
    format!("{}:{:016x}", paths.len(), hasher.finish())
}

fn read_state_object(state_path: &Path) -> Map<String, Value> {
    fs::read_to_string(state_path)
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .and_then(|value| value.as_object().cloned())
        .unwrap_or_default()
}

fn load_persisted_gemini_proxy(state_path: &Path) -> Option<Option<String>> {
    let value = fs::read_to_string(state_path)
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())?;
    let proxy = value.as_object()?.get("gemini_proxy")?;
    match proxy {
        Value::Null => Some(None),
        Value::String(value) => Some((!value.trim().is_empty()).then(|| value.trim().to_string())),
        _ => None,
    }
}

fn record_listen_in_state(state_path: &Path, listen: &str) -> Result<(), String> {
    let mut state_json = read_state_object(state_path);
    state_json.insert("listen".to_string(), Value::String(listen.to_string()));
    write_state_atomically(state_path, &Value::Object(state_json).to_string())
}

fn write_state_atomically(state_path: &Path, contents: &str) -> Result<(), String> {
    let file_name = state_path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("bridge-state.json");
    let temporary_path =
        state_path.with_file_name(format!(".{file_name}.{}.tmp", Uuid::new_v4().simple()));
    let write_result = (|| -> std::io::Result<()> {
        let mut temporary = fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&temporary_path)?;
        temporary.write_all(contents.as_bytes())?;
        temporary.sync_all()?;
        drop(temporary);
        replace_file_atomically(&temporary_path, state_path)
    })();
    if let Err(err) = write_result {
        let _ = fs::remove_file(&temporary_path);
        return Err(format!(
            "Cannot atomically persist bridge state to '{}': {err}",
            state_path.display()
        ));
    }
    Ok(())
}

#[cfg(windows)]
fn replace_file_atomically(source: &Path, destination: &Path) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{
        MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
    };

    let source = source
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect::<Vec<_>>();
    let destination = destination
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect::<Vec<_>>();
    let result = unsafe {
        MoveFileExW(
            source.as_ptr(),
            destination.as_ptr(),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    };
    if result == 0 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(())
    }
}

async fn provider_config_stamp_async(
    providers_dir: PathBuf,
    legacy_settings_dir: PathBuf,
) -> Result<String, String> {
    tokio::task::spawn_blocking(move || provider_config_stamp(&providers_dir, &legacy_settings_dir))
        .await
        .map_err(|err| format!("Cannot inspect provider configuration: {err}"))
}

const OPENAI_EFFORTS: &[&str] = &["low", "medium", "high", "xhigh"];

fn restore_profile_settings(profiles: &mut [ProviderProfile], state_path: &Path) -> String {
    let saved = read_state_object(state_path);
    let gemini_level = saved.get("gemini_thinking_level").and_then(Value::as_str)
        .filter(|level| OPENAI_EFFORTS.contains(level));
    for profile in profiles.iter_mut().filter(|p| !gemini_messages::thinking_choices(p).is_empty()) {
        profile.reasoning_effort = gemini_level.map(str::to_owned);
    }
    for profile in profiles.iter_mut().filter(|p| p.protocol == Protocol::OpenAi) {
        profile.reasoning_effort = saved.get("openai_reasoning_efforts")
            .and_then(|values| values.get(&profile.file_name))
            .and_then(Value::as_str)
            .filter(|value| OPENAI_EFFORTS.contains(value))
            .map(str::to_owned);
    }
    if let Some(file_name) = saved.get("active_profile").and_then(Value::as_str) {
        if profiles
            .iter()
            .any(|profile| profile.file_name == file_name)
        {
            return file_name.to_owned();
        }
    }
    profiles
        .first()
        .map(|profile| profile.file_name.clone())
        .unwrap_or_default()
}

fn active_provider_profile(state: &AppState) -> Option<ProviderProfile> {
    let routing = match state.routing.read() {
        Ok(routing) => routing,
        Err(poisoned) => {
            error!("Provider routing read lock was poisoned; recovering current state");
            poisoned.into_inner()
        }
    };
    routing
        .profiles
        .iter()
        .find(|profile| profile.file_name == routing.active_file)
        .cloned()
}

fn parse_http_url(value: &str, listen: SocketAddr) -> Result<Url, String> {
    let url = Url::parse(value).map_err(|_| "Invalid upstream URL")?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
    {
        return Err("Expected an HTTP(S) upstream URL without userinfo or fragment".into());
    }
    let local = match url.host() {
        Some(url::Host::Ipv4(ip)) => ip.is_loopback() || ip.is_unspecified(),
        Some(url::Host::Ipv6(ip)) => {
            ip.is_loopback()
                || ip.is_unspecified()
                || ip.to_ipv4_mapped().is_some_and(|v| v.is_loopback())
        }
        Some(url::Host::Domain(d)) => d.trim_end_matches('.').eq_ignore_ascii_case("localhost"),
        _ => false,
    };
    if local && url.port_or_known_default() == Some(listen.port()) {
        return Err("Profile points back at this bridge".into());
    }
    Ok(url)
}

fn parse_profile(
    name: String,
    config: &Map<String, Value>,
    listen: SocketAddr,
    gemini_proxy: Option<&str>,
) -> Result<Option<ProviderProfile>, String> {
    if config.get("enabled") == Some(&Value::Bool(false)) {
        return Ok(None);
    }
    let method = profile_string(config, &["protocol"]).unwrap_or_else(|| "openai".into());
    let (protocol, creation_path) = match method.to_ascii_lowercase().as_str() {
        "openai" | "openai-chat" | "chat-completions" => (Protocol::OpenAi, "chat/completions"),
        "openai-responses" | "responses" => (Protocol::OpenAi, "responses"),
        "claude" | "anthropic" | "messages" => (Protocol::Anthropic, "messages"),
        "gemini" => (Protocol::Gemini, "generateContent"),
        "gemini-interactions" => (Protocol::Gemini, "interactions"),
        "local-gemini" | "codex" | "antigravity-ls" => return Ok(None),
        _ => return Err(format!("Unknown protocol '{method}'")),
    };
    let base = profile_string(config, &["base_url", "baseURL"]).ok_or("Missing base_url")?;
    let mut base_url = match parse_http_url(&base, listen) {
        Err(e) if protocol == Protocol::Gemini && e == "Profile points back at this bridge" => {
            return Ok(None)
        }
        result => result?,
    };
    let mut endpoint = profile_string(config, &["endpoint"])
        .map(|s| parse_http_url(&s, listen))
        .transpose()?;
    // Existing profiles may use the full creation URL as their base URL.
    let base_path = base_url.path().trim_end_matches('/').to_owned();
    if let Some(root) = base_path.strip_suffix(&format!("/{creation_path}")) {
        if endpoint.is_none() {
            endpoint = Some(base_url.clone());
        }
        base_url.set_path(root);
    }
    let managed_key = config.get("bridge_managed_credentials") == Some(&Value::Bool(true));
    let official = |url: &Url| {
        url.scheme() == "https"
            && url.host_str() == Some("generativelanguage.googleapis.com")
            && url.port_or_known_default() == Some(443)
    };
    if managed_key
        && (protocol != Protocol::Gemini
            || !official(&base_url)
            || endpoint.as_ref().is_some_and(|url| !official(url)))
    {
        return Err("Bridge-managed credentials require an official Gemini endpoint".into());
    }
    let credential = match profile_string(config, &["api_key", "apiKey"]) {
        Some(key) => Some(key),
        None => profile_string(config, &["api_key_env", "apiKeyEnv"])
            .map(|key| {
                env::var(&key)
                    .ok()
                    .filter(|v| !v.trim().is_empty())
                    .ok_or_else(|| format!("Missing credential variable '{key}'"))
            })
            .transpose()?,
    };
    if credential.is_none() && !managed_key {
        return Err("Missing API credential".into());
    }
    let scheme = profile_string(config, &["auth_scheme", "authScheme"])
        .map(|scheme| scheme.to_ascii_lowercase());
    let credential_header = match (scheme.as_deref(), protocol) {
        (Some("bearer"), _) | (None, Protocol::OpenAi) => "authorization",
        (Some("x-goog-api-key" | "x-api-key") | None, Protocol::Gemini) => "x-goog-api-key",
        (Some("x-api-key"), _) | (None, Protocol::Anthropic) => "x-api-key",
        _ => return Err("Unsupported auth_scheme".into()),
    };
    let model = profile_string(config, &["model"]).ok_or("Missing model")?;
    let proxy_url = profile_string(config, &["proxy", "proxy_url"]).or_else(|| {
        (protocol == Protocol::Gemini)
            .then(|| gemini_proxy.map(str::to_owned))
            .flatten()
    });
    let client = build_provider_client(&name, proxy_url.as_deref())?;
    let gemini_options = if protocol == Protocol::Gemini {
        Some(Arc::new(gemini_messages::options(config, &name)?))
    } else {
        None
    };
    Ok(Some(ProviderProfile {
        gemini_options,
        context_window: config.get("context_window").and_then(Value::as_u64),
        file_name: name,
        display_name: profile_string(config, &["name"]).unwrap_or_else(|| model.clone()),
        model,
        protocol,
        base_url,
        creation_path,
        reasoning_effort: None,
        endpoint,
        credential_header,
        credential,
        managed_key,
        proxy_url,
        client,
    }))
}

fn legacy_config(settings: &Value, listen: SocketAddr) -> Option<Map<String, Value>> {
    let e = settings["env"].as_object()?;
    let base = profile_string(e, &["ANTHROPIC_BASE_URL"])?;
    let url = parse_http_url(&base, listen).ok()?;
    let configured = profile_string(e, &["CLAUDE_BRIDGE_TRANSPORT"]);
    let protocol = match configured.as_deref() {
        None | Some("auto") => "anthropic",
        Some(s) => s,
    };
    let token = profile_string(e, &["ANTHROPIC_AUTH_TOKEN"]);
    let key = token
        .clone()
        .or_else(|| profile_string(e, &["ANTHROPIC_API_KEY"]))?;
    let openai = matches!(
        protocol,
        "openai" | "openai-chat" | "chat-completions" | "openai-responses" | "responses"
    );
    let config = json!({"protocol":protocol,"model":profile_string(e,&["ANTHROPIC_MODEL","ANTHROPIC_DEFAULT_SONNET_MODEL"])?,
        "base_url":url.as_str(),"endpoint":profile_string(e,&["CLAUDE_BRIDGE_UPSTREAM_URL"]),
        "api_key":key,"auth_scheme":if token.is_some() || openai {"bearer"} else {"x-api-key"},
        "proxy":profile_string(e,&["HTTPS_PROXY","HTTP_PROXY","ALL_PROXY"])});
    config.as_object().cloned()
}

fn load_profiles(
    dir: &Path,
    settings: &Path,
    listen: SocketAddr,
    gemini_proxy: Option<&str>,
) -> Result<Vec<ProviderProfile>, String> {
    let mut profiles = Vec::new();
    for path in provider_profile_paths(dir, is_native_provider_file_name)? {
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        let json = read_profile_json(&path)?;
        let object = json
            .as_object()
            .ok_or_else(|| format!("Profile '{name}' must be an object"))?;
        if let Some(profile) = parse_profile(name.clone(), object, listen, gemini_proxy)
            .map_err(|e| format!("Profile '{name}': {e}"))?
        {
            profiles.push(profile);
        }
    }
    for path in provider_profile_paths(settings, is_provider_profile_file_name)? {
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        let result = read_profile_json(&path).and_then(|v| match legacy_config(&v, listen) {
            Some(config) => parse_profile(name.clone(), &config, listen, gemini_proxy),
            None => Ok(None),
        });
        match result {
            Ok(Some(p))
                if !profiles.iter().any(|other| {
                    other.file_name.eq_ignore_ascii_case(&name)
                        || (other.base_url == p.base_url && other.model == p.model)
                }) =>
            {
                profiles.push(p)
            }
            Err(e) => warn!("Skipping optional legacy profile '{name}': {e}"),
            _ => (),
        }
    }
    Ok(profiles)
}
