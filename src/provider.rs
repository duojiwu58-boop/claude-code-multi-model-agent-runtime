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

/// Sanitizes configuration/reload error text so API keys, bearer tokens, or secret
/// credential literals are never leaked into logs, admin JSON, or GUI error dialogs.
fn sanitize_profile_error_message(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len().min(512));
    let mut redact_next = false;
    for tok in raw.split_whitespace() {
        if !out.is_empty() {
            out.push(' ');
        }
        let trimmed = tok.trim_matches(|c: char| matches!(c, '"' | '\'' | ',' | ';' | '(' | ')' | '{' | '}'));
        if redact_next {
            out.push_str("[REDACTED]");
            redact_next = false;
        } else if trimmed.eq_ignore_ascii_case("bearer") {
            out.push_str(tok);
            redact_next = true;
        } else if trimmed.starts_with("sk-") && trimmed.len() >= 10 {
            out.push_str("sk-[REDACTED]");
        } else if trimmed.starts_with("AIza") && trimmed.len() >= 16 {
            out.push_str("AIza[REDACTED]");
        } else if trimmed.contains("://") && trimmed.contains('@') {
            out.push_str(&redact_url_credentials(trimmed));
        } else {
            out.push_str(tok);
        }
        if out.len() >= 512 {
            break;
        }
    }
    out.chars().take(512).collect()
}

#[derive(Debug, PartialEq, Eq)]
enum ProfileNameMatch<'a, T> {
    Exact(&'a T),
    CaseInsensitiveUnique(&'a T),
    Ambiguous,
    NotFound,
}

fn match_by_file_name_with_policy<'a, T, F>(
    items: &'a [T],
    target: &str,
    get_name: F,
    allow_case_insensitive: bool,
) -> ProfileNameMatch<'a, T>
where
    F: Fn(&T) -> &str,
{
    if let Some(item) = items.iter().find(|item| get_name(item) == target) {
        return ProfileNameMatch::Exact(item);
    }
    if allow_case_insensitive {
        let mut matches = items
            .iter()
            .filter(|item| get_name(item).eq_ignore_ascii_case(target));
        if let Some(first) = matches.next() {
            if matches.next().is_some() {
                return ProfileNameMatch::Ambiguous;
            }
            return ProfileNameMatch::CaseInsensitiveUnique(first);
        }
    }
    ProfileNameMatch::NotFound
}

fn find_profile_by_name<'a>(
    profiles: &'a [ProviderProfile],
    target: &str,
) -> ProfileNameMatch<'a, ProviderProfile> {
    match_by_file_name_with_policy(profiles, target, |p| p.file_name.as_str(), cfg!(windows))
}

fn find_profile_mut_by_name<'a>(
    profiles: &'a mut [ProviderProfile],
    target: &str,
) -> Option<&'a mut ProviderProfile> {
    if let Some(pos) = profiles.iter().position(|p| p.file_name == target) {
        return profiles.get_mut(pos);
    }
    #[cfg(windows)]
    {
        let mut positions = profiles
            .iter()
            .enumerate()
            .filter(|(_, p)| p.file_name.eq_ignore_ascii_case(target))
            .map(|(idx, _)| idx);
        if let Some(pos) = positions.next() {
            if positions.next().is_none() {
                return profiles.get_mut(pos);
            }
        }
    }
    None
}

fn lookup_state_map_entry_with_policy<'a>(
    map: &'a Map<String, Value>,
    canonical_name: &str,
    allow_case_insensitive: bool,
) -> Option<&'a Value> {
    if let Some(v) = map.get(canonical_name) {
        return Some(v);
    }
    if allow_case_insensitive {
        let mut matches = map
            .iter()
            .filter(|(k, _)| k.eq_ignore_ascii_case(canonical_name))
            .map(|(_, v)| v);
        if let Some(first) = matches.next() {
            if matches.next().is_none() {
                return Some(first);
            }
        }
    }
    None
}

fn remove_state_map_case_variants(map: &mut Map<String, Value>, canonical_name: &str) {
    #[cfg(windows)]
    {
        let stale_keys: Vec<String> = map
            .keys()
            .filter(|k| k.as_str() != canonical_name && k.eq_ignore_ascii_case(canonical_name))
            .cloned()
            .collect();
        for key in stale_keys {
            map.remove(&key);
        }
    }
    #[cfg(not(windows))]
    {
        let _ = (map, canonical_name);
    }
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

enum BridgeStateRead {
    Missing,
    Loaded(Map<String, Value>),
    Invalid(String),
}

fn read_state_checked(state_path: &Path) -> BridgeStateRead {
    match fs::read_to_string(state_path) {
        Ok(text) => {
            let trimmed = text.strip_prefix('\u{feff}').unwrap_or(&text);
            match serde_json::from_str::<Value>(trimmed) {
                Ok(Value::Object(map)) => BridgeStateRead::Loaded(map),
                Ok(_) => BridgeStateRead::Invalid(
                    "Bridge state file must contain a JSON object".to_string(),
                ),
                Err(err) => {
                    BridgeStateRead::Invalid(format!("Bridge state file contains invalid JSON: {err}"))
                }
            }
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => BridgeStateRead::Missing,
        Err(err) => BridgeStateRead::Invalid(format!("Cannot read bridge state file: {err}")),
    }
}

#[cfg(test)]
fn read_state_object(state_path: &Path) -> Map<String, Value> {
    match read_state_checked(state_path) {
        BridgeStateRead::Loaded(map) => map,
        BridgeStateRead::Missing | BridgeStateRead::Invalid(_) => Map::new(),
    }
}

fn load_persisted_gemini_proxy(state_path: &Path) -> Option<Option<String>> {
    let BridgeStateRead::Loaded(map) = read_state_checked(state_path) else {
        return None;
    };
    let proxy = map.get("gemini_proxy")?;
    match proxy {
        Value::Null => Some(None),
        Value::String(value) => Some((!value.trim().is_empty()).then(|| value.trim().to_string())),
        _ => None,
    }
}

fn record_listen_in_state(state_path: &Path, listen: &str) -> Result<(), String> {
    let mut state_json = match read_state_checked(state_path) {
        BridgeStateRead::Missing => Map::new(),
        BridgeStateRead::Loaded(map) => map,
        BridgeStateRead::Invalid(reason) => {
            warn!(
                path = %state_path.display(),
                reason = %reason,
                "Refusing to overwrite invalid bridge state file when recording listen address"
            );
            return Err(format!(
                "Refusing to overwrite invalid bridge state file: {reason}"
            ));
        }
    };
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

// Decoupled from OpenAI effort capabilities so OpenAI model upgrades (e.g. Astra max)
// never leak into Gemini thinking-level restoration.
const GEMINI_PERSISTED_LEVELS: &[&str] = &["low", "medium", "high", "xhigh"];
const DEEPSEEK_EFFORT_CHOICES: &[&str] = &["default", "none", "low", "high", "max"];

fn normalize_deepseek_effort(value: &str) -> Option<&'static str> {
    match value.trim().to_ascii_lowercase().as_str() {
        "none" | "off" | "disabled" => Some("none"),
        "minimal" | "low" => Some("low"),
        "medium" | "high" | "xhigh" => Some("high"),
        "max" => Some("max"),
        _ => None,
    }
}

fn apply_deepseek_effort_to_map(body: &mut Map<String, Value>, effort: &str) {
    if effort == "none" {
        body.insert("thinking".into(), json!({"type": "disabled"}));
        if let Some(output_config) = body.get_mut("output_config").and_then(Value::as_object_mut) {
            output_config.remove("effort");
            if output_config.is_empty() {
                body.remove("output_config");
            }
        }
        return;
    }
    let thinking = body.entry("thinking".to_string()).or_insert_with(|| json!({}));
    if !thinking.is_object() {
        *thinking = json!({});
    }
    if let Some(obj) = thinking.as_object_mut() {
        obj.insert("type".into(), json!("enabled"));
        obj.remove("budget_tokens");
    }
    let output_config = body
        .entry("output_config".to_string())
        .or_insert_with(|| json!({}));
    if !output_config.is_object() {
        *output_config = json!({});
    }
    if let Some(obj) = output_config.as_object_mut() {
        obj.insert("effort".into(), json!(effort));
    }
}

struct ProfileRestoreOutcome {
    active_file: String,
    active_source: Option<ProfileSource>,
    active_issue: Option<ActiveProfileIssue>,
    should_persist_initial_selection: bool,
}

struct ProfileLoadReport {
    profiles: Vec<ProviderProfile>,
    failures: Vec<ProfileLoadFailure>,
    skipped_native: Vec<SkippedNativeProfile>,
}

enum ParsedProfile {
    Loaded(Box<ProviderProfile>),
    Disabled,
    Skipped(String),
}

#[cfg(test)]
fn restore_profile_settings(profiles: &mut [ProviderProfile], state_path: &Path) -> String {
    restore_profile_settings_checked(profiles, &[], state_path).active_file
}

#[cfg_attr(not(test), allow(dead_code))]
fn restore_profile_settings_checked(
    profiles: &mut [ProviderProfile],
    failed_profiles: &[ProfileLoadFailure],
    state_path: &Path,
) -> ProfileRestoreOutcome {
    restore_profile_settings_full_with_policy(
        profiles,
        failed_profiles,
        &[],
        state_path,
        cfg!(windows),
    )
}

fn restore_profile_settings_full(
    profiles: &mut [ProviderProfile],
    failed_profiles: &[ProfileLoadFailure],
    skipped_native: &[SkippedNativeProfile],
    state_path: &Path,
) -> ProfileRestoreOutcome {
    restore_profile_settings_full_with_policy(
        profiles,
        failed_profiles,
        skipped_native,
        state_path,
        cfg!(windows),
    )
}

#[cfg_attr(not(test), allow(dead_code))]
fn restore_profile_settings_with_policy(
    profiles: &mut [ProviderProfile],
    failed_profiles: &[ProfileLoadFailure],
    state_path: &Path,
    allow_case_insensitive: bool,
) -> ProfileRestoreOutcome {
    restore_profile_settings_full_with_policy(
        profiles,
        failed_profiles,
        &[],
        state_path,
        allow_case_insensitive,
    )
}

fn restore_profile_settings_full_with_policy(
    profiles: &mut [ProviderProfile],
    failed_profiles: &[ProfileLoadFailure],
    skipped_native: &[SkippedNativeProfile],
    state_path: &Path,
    allow_case_insensitive: bool,
) -> ProfileRestoreOutcome {
    let state_read = read_state_checked(state_path);
    if let BridgeStateRead::Loaded(ref saved) = state_read {
        let gemini_level = saved
            .get("gemini_thinking_level")
            .and_then(Value::as_str)
            .filter(|level| GEMINI_PERSISTED_LEVELS.contains(level));
        for profile in profiles
            .iter_mut()
            .filter(|p| !gemini_messages::thinking_choices(p).is_empty())
        {
            profile.reasoning_effort = gemini_level.map(str::to_owned);
        }
        for profile in profiles
            .iter_mut()
            .filter(|p| p.protocol == Protocol::OpenAi)
        {
            let choices = profile.reasoning_effort_choices();
            let saved_effort = saved
                .get("openai_reasoning_efforts")
                .and_then(Value::as_object)
                .and_then(|values| {
                    lookup_state_map_entry_with_policy(
                        values,
                        &profile.file_name,
                        allow_case_insensitive,
                    )
                })
                .and_then(Value::as_str);
            profile.reasoning_effort = match saved_effort {
                Some("default") if profile.default_reasoning_effort.is_some() => {
                    Some("default".to_owned())
                }
                Some("default") => None,
                Some(value) if choices.contains(&value) => Some(value.to_owned()),
                Some(value) => {
                    warn!(
                        profile = %profile.file_name,
                        model = %profile.model,
                        saved_effort = %value,
                        "Ignoring persisted OpenAI reasoning effort unsupported by current model or transport"
                    );
                    None
                }
                None => None,
            };
        }
        for profile in profiles.iter_mut().filter(|p| p.is_deepseek_anthropic()) {
            profile.reasoning_effort = saved
                .get("anthropic_reasoning_efforts")
                .and_then(Value::as_object)
                .and_then(|values| {
                    lookup_state_map_entry_with_policy(
                        values,
                        &profile.file_name,
                        allow_case_insensitive,
                    )
                })
                .and_then(Value::as_str)
                .filter(|value| DEEPSEEK_EFFORT_CHOICES.contains(value))
                .map(str::to_owned);
        }
        if let Some(overrides) = saved.get("identity_overrides").and_then(Value::as_object) {
            for profile in profiles.iter_mut() {
                let runtime_override = lookup_state_map_entry_with_policy(
                    overrides,
                    &profile.file_name,
                    allow_case_insensitive,
                )
                .and_then(Value::as_bool);
                profile.apply_runtime_identity_override(runtime_override);
            }
        }
    }

    match state_read {
        BridgeStateRead::Invalid(reason) => {
            let safe_reason = sanitize_profile_error_message(&reason);
            error!(
                path = %state_path.display(),
                reason = %safe_reason,
                "Bridge state file could not be read; refusing automatic fallback to another provider"
            );
            ProfileRestoreOutcome {
                active_file: String::new(),
                active_source: None,
                active_issue: Some(ActiveProfileIssue {
                    code: "state_file_corrupted",
                    requested_file: None,
                    message: format!(
                        "Bridge state file could not be loaded ({safe_reason}). Automatic provider fallback is disabled; explicitly select a provider."
                    ),
                }),
                should_persist_initial_selection: false,
            }
        }
        BridgeStateRead::Loaded(ref saved) => match saved.get("active_profile") {
            Some(Value::String(file_name)) if !file_name.trim().is_empty() => {
                let saved_source = match saved.get("active_profile_source") {
                    None | Some(Value::Null) => Ok(None),
                    Some(Value::String(s)) => ProfileSource::parse(s)
                        .map(Some)
                        .ok_or_else(|| format!("Invalid persisted active_profile_source '{s}'")),
                    Some(_) => Err("Persisted 'active_profile_source' must be a string".to_string()),
                };
                let saved_source = match saved_source {
                    Ok(src) => src,
                    Err(reason) => {
                        let safe_reason = sanitize_profile_error_message(&reason);
                        error!(
                            path = %state_path.display(),
                            reason = %safe_reason,
                            "Persisted active_profile_source is invalid; refusing automatic failover"
                        );
                        return ProfileRestoreOutcome {
                            active_file: String::new(),
                            active_source: None,
                            active_issue: Some(ActiveProfileIssue {
                                code: "state_file_corrupted",
                                requested_file: Some(file_name.clone()),
                                message: format!(
                                    "Persisted provider source metadata is invalid ({safe_reason}). Automatic provider fallback is disabled; explicitly select a provider."
                                ),
                            }),
                            should_persist_initial_selection: false,
                        };
                    }
                };

                let valid_match = match_by_file_name_with_policy(
                    profiles,
                    file_name,
                    |p| p.file_name.as_str(),
                    allow_case_insensitive,
                );
                let failed_match = match_by_file_name_with_policy(
                    failed_profiles,
                    file_name,
                    |f| f.file_name.as_str(),
                    allow_case_insensitive,
                );
                let skipped_match = match_by_file_name_with_policy(
                    skipped_native,
                    file_name,
                    |s| s.file_name.as_str(),
                    allow_case_insensitive,
                );

                // Never allow a broken or disabled/skipped native profile to be silently
                // taken over by another profile (even an Exact-named legacy profile).
                match failed_match {
                    ProfileNameMatch::Exact(failure)
                    | ProfileNameMatch::CaseInsensitiveUnique(failure)
                        if failure.source == ProfileSource::Native =>
                    {
                        let safe_err = sanitize_profile_error_message(&failure.error);
                        error!(
                            requested_profile = %file_name,
                            matched_file = %failure.file_name,
                            reason = %safe_err,
                            "Previously selected active native provider failed to load; refusing automatic failover"
                        );
                        return ProfileRestoreOutcome {
                            active_file: String::new(),
                            active_source: None,
                            active_issue: Some(ActiveProfileIssue {
                                code: "active_profile_load_failed",
                                requested_file: Some(failure.file_name.clone()),
                                message: format!(
                                    "Previously active provider '{}' failed to load ({safe_err}). Automatic failover to another provider is disabled; fix the configuration or explicitly select another provider.",
                                    failure.file_name
                                ),
                            }),
                            should_persist_initial_selection: false,
                        };
                    }
                    ProfileNameMatch::Ambiguous => {
                        error!(
                            requested_profile = %file_name,
                            "Multiple failed provider profiles match active_profile; refusing automatic selection"
                        );
                        return ProfileRestoreOutcome {
                            active_file: String::new(),
                            active_source: None,
                            active_issue: Some(ActiveProfileIssue {
                                code: "active_profile_ambiguous",
                                requested_file: Some(file_name.clone()),
                                message: format!(
                                    "Previously active provider '{}' matched multiple failed files with different casing. Automatic failover is disabled; explicitly select the intended provider.",
                                    file_name
                                ),
                            }),
                            should_persist_initial_selection: false,
                        };
                    }
                    _ => {}
                }

                match skipped_match {
                    ProfileNameMatch::Exact(skipped)
                    | ProfileNameMatch::CaseInsensitiveUnique(skipped) => {
                        let (code, msg) = match skipped.reason {
                            NativeSkipReason::Disabled => (
                                "active_profile_disabled",
                                format!(
                                    "Previously active provider '{}' is disabled (enabled: false). Automatic failover to another provider is disabled; re-enable the profile or explicitly select another provider.",
                                    skipped.file_name
                                ),
                            ),
                            NativeSkipReason::RetiredOrLoopback => (
                                "active_profile_missing",
                                format!(
                                    "Previously active provider '{}' was skipped ({}). Automatic failover to another provider is disabled; restore the profile or explicitly select another provider.",
                                    skipped.file_name,
                                    sanitize_profile_error_message(&skipped.detail)
                                ),
                            ),
                        };
                        error!(
                            requested_profile = %file_name,
                            matched_file = %skipped.file_name,
                            code = %code,
                            "Previously selected native provider is disabled or skipped; refusing automatic failover"
                        );
                        return ProfileRestoreOutcome {
                            active_file: String::new(),
                            active_source: None,
                            active_issue: Some(ActiveProfileIssue {
                                code,
                                requested_file: Some(skipped.file_name.clone()),
                                message: msg,
                            }),
                            should_persist_initial_selection: false,
                        };
                    }
                    ProfileNameMatch::Ambiguous => {
                        return ProfileRestoreOutcome {
                            active_file: String::new(),
                            active_source: None,
                            active_issue: Some(ActiveProfileIssue {
                                code: "active_profile_ambiguous",
                                requested_file: Some(file_name.clone()),
                                message: format!(
                                    "Previously active provider '{}' matched multiple disabled/skipped native files. Automatic failover is disabled; explicitly select the intended provider.",
                                    file_name
                                ),
                            }),
                            should_persist_initial_selection: false,
                        };
                    }
                    ProfileNameMatch::NotFound => {}
                }

                match (valid_match, failed_match) {
                    (
                        ProfileNameMatch::Exact(profile)
                        | ProfileNameMatch::CaseInsensitiveUnique(profile),
                        ProfileNameMatch::NotFound,
                    ) => {
                        if let Some(expected_source) = saved_source {
                            if profile.source != expected_source {
                                error!(
                                    requested_profile = %file_name,
                                    expected_source = expected_source.as_str(),
                                    found_source = profile.source.as_str(),
                                    "Persisted active provider source conflicts with loaded profile source; refusing automatic failover"
                                );
                                return ProfileRestoreOutcome {
                                    active_file: String::new(),
                                    active_source: None,
                                    active_issue: Some(ActiveProfileIssue {
                                        code: "active_profile_source_conflict",
                                        requested_file: Some(file_name.clone()),
                                        message: format!(
                                            "Previously active {} provider '{}' is unavailable and will not be replaced by a {} provider of the same name. Automatic failover is disabled; restore the original provider or explicitly select another provider.",
                                            expected_source.as_str(),
                                            file_name,
                                            profile.source.as_str()
                                        ),
                                    }),
                                    should_persist_initial_selection: false,
                                };
                            }
                        }
                        if profile.file_name != *file_name {
                            info!(
                                saved_name = %file_name,
                                canonical_name = %profile.file_name,
                                "Restored active provider using unique case-insensitive filename match"
                            );
                        }
                        ProfileRestoreOutcome {
                            active_file: profile.file_name.clone(),
                            active_source: Some(profile.source),
                            active_issue: None,
                            should_persist_initial_selection: false,
                        }
                    }
                    (
                        ProfileNameMatch::Exact(profile),
                        ProfileNameMatch::Exact(failure)
                        | ProfileNameMatch::CaseInsensitiveUnique(failure),
                    )
                    | (
                        ProfileNameMatch::CaseInsensitiveUnique(profile),
                        ProfileNameMatch::Exact(failure)
                        | ProfileNameMatch::CaseInsensitiveUnique(failure),
                    ) => {
                        let safe_err = sanitize_profile_error_message(&failure.error);
                        error!(
                            requested_profile = %file_name,
                            valid_file = %profile.file_name,
                            failed_file = %failure.file_name,
                            reason = %safe_err,
                            "Active provider matched both a valid profile and a failed profile; refusing automatic selection"
                        );
                        ProfileRestoreOutcome {
                            active_file: String::new(),
                            active_source: None,
                            active_issue: Some(ActiveProfileIssue {
                                code: "active_profile_source_conflict",
                                requested_file: Some(file_name.clone()),
                                message: format!(
                                    "Previously active provider '{}' conflicts with a failed configuration '{}' ({safe_err}). Automatic failover is disabled; resolve the conflict or explicitly select a provider.",
                                    file_name, failure.file_name
                                ),
                            }),
                            should_persist_initial_selection: false,
                        }
                    }
                    (ProfileNameMatch::Ambiguous, _) | (_, ProfileNameMatch::Ambiguous) => {
                        error!(
                            requested_profile = %file_name,
                            "Multiple provider profiles match active_profile case-insensitively; refusing automatic selection"
                        );
                        ProfileRestoreOutcome {
                            active_file: String::new(),
                            active_source: None,
                            active_issue: Some(ActiveProfileIssue {
                                code: "active_profile_ambiguous",
                                requested_file: Some(file_name.clone()),
                                message: format!(
                                    "Previously active provider '{}' matched multiple files with different casing. Automatic failover is disabled; explicitly select the intended provider.",
                                    file_name
                                ),
                            }),
                            should_persist_initial_selection: false,
                        }
                    }
                    (
                        ProfileNameMatch::NotFound,
                        ProfileNameMatch::Exact(failure)
                        | ProfileNameMatch::CaseInsensitiveUnique(failure),
                    ) => {
                        let safe_err = sanitize_profile_error_message(&failure.error);
                        error!(
                            requested_profile = %file_name,
                            matched_file = %failure.file_name,
                            reason = %safe_err,
                            "Previously selected active provider failed to load; refusing automatic failover to another provider"
                        );
                        ProfileRestoreOutcome {
                            active_file: String::new(),
                            active_source: None,
                            active_issue: Some(ActiveProfileIssue {
                                code: "active_profile_load_failed",
                                requested_file: Some(failure.file_name.clone()),
                                message: format!(
                                    "Previously active provider '{}' failed to load ({safe_err}). Automatic failover to another provider is disabled; fix the configuration or explicitly select another provider.",
                                    failure.file_name
                                ),
                            }),
                            should_persist_initial_selection: false,
                        }
                    }
                    (ProfileNameMatch::NotFound, ProfileNameMatch::NotFound) => {
                        error!(
                            requested_profile = %file_name,
                            "Previously selected active provider is missing or disabled; refusing automatic failover to another provider"
                        );
                        ProfileRestoreOutcome {
                            active_file: String::new(),
                            active_source: None,
                            active_issue: Some(ActiveProfileIssue {
                                code: "active_profile_missing",
                                requested_file: Some(file_name.clone()),
                                message: format!(
                                    "Previously active provider '{}' was not found or is disabled. Automatic failover to another provider is disabled; restore the profile or explicitly select another provider.",
                                    file_name
                                ),
                            }),
                            should_persist_initial_selection: false,
                        }
                    }
                }
            }
            Some(Value::Null) | None => select_initial_profile(profiles),
            Some(Value::String(_)) => select_initial_profile(profiles),
            Some(_) => {
                error!(
                    path = %state_path.display(),
                    "Persisted active_profile value is invalid; refusing automatic failover to another provider"
                );
                ProfileRestoreOutcome {
                    active_file: String::new(),
                    active_source: None,
                    active_issue: Some(ActiveProfileIssue {
                        code: "state_file_corrupted",
                        requested_file: None,
                        message: "Persisted 'active_profile' in bridge state file is invalid. Automatic provider fallback is disabled; explicitly select a provider.".to_string(),
                    }),
                    should_persist_initial_selection: false,
                }
            }
        },
        BridgeStateRead::Missing => select_initial_profile(profiles),
    }
}

fn select_initial_profile(profiles: &[ProviderProfile]) -> ProfileRestoreOutcome {
    if let Some(first) = profiles.first() {
        ProfileRestoreOutcome {
            active_file: first.file_name.clone(),
            active_source: Some(first.source),
            active_issue: None,
            should_persist_initial_selection: true,
        }
    } else {
        ProfileRestoreOutcome {
            active_file: String::new(),
            active_source: None,
            active_issue: Some(ActiveProfileIssue {
                code: "no_profiles_available",
                requested_file: None,
                message: "No valid provider profiles are available".to_string(),
            }),
            should_persist_initial_selection: false,
        }
    }
}

fn active_provider_profile(state: &AppState) -> Option<ProviderProfile> {
    let routing = match state.routing.read() {
        Ok(routing) => routing,
        Err(poisoned) => {
            error!("Provider routing read lock was poisoned; recovering current state");
            poisoned.into_inner()
        }
    };
    if routing.active_file.is_empty() {
        return None;
    }
    match find_profile_by_name(&routing.profiles, &routing.active_file) {
        ProfileNameMatch::Exact(profile) | ProfileNameMatch::CaseInsensitiveUnique(profile) => {
            Some(profile.clone())
        }
        ProfileNameMatch::Ambiguous | ProfileNameMatch::NotFound => None,
    }
}

fn active_provider_issue(state: &AppState) -> Option<ActiveProfileIssue> {
    let routing = match state.routing.read() {
        Ok(routing) => routing,
        Err(poisoned) => poisoned.into_inner(),
    };
    routing.active_issue.clone()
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

#[cfg_attr(not(test), allow(dead_code))]
fn parse_profile(
    name: String,
    config: &Map<String, Value>,
    listen: SocketAddr,
    gemini_proxy: Option<&str>,
) -> Result<Option<ProviderProfile>, String> {
    match parse_profile_detailed(name, ProfileSource::Native, config, listen, gemini_proxy)? {
        ParsedProfile::Loaded(p) => Ok(Some(*p)),
        ParsedProfile::Disabled | ParsedProfile::Skipped(_) => Ok(None),
    }
}

fn parse_profile_detailed(
    name: String,
    source: ProfileSource,
    config: &Map<String, Value>,
    listen: SocketAddr,
    gemini_proxy: Option<&str>,
) -> Result<ParsedProfile, String> {
    if config.get("enabled") == Some(&Value::Bool(false)) {
        return Ok(ParsedProfile::Disabled);
    }
    let method = profile_string(config, &["protocol"]).unwrap_or_else(|| "openai".into());
    let (protocol, creation_path) = match method.to_ascii_lowercase().as_str() {
        "openai" | "openai-chat" | "chat-completions" => (Protocol::OpenAi, "chat/completions"),
        "openai-responses" | "responses" => (Protocol::OpenAi, "responses"),
        "claude" | "anthropic" | "messages" => (Protocol::Anthropic, "messages"),
        "gemini" => (Protocol::Gemini, "generateContent"),
        "gemini-interactions" => (Protocol::Gemini, "interactions"),
        "local-gemini" | "codex" | "antigravity-ls" => {
            return Ok(ParsedProfile::Skipped(format!(
                "Retired protocol '{method}'"
            )));
        }
        _ => return Err(format!("Unknown protocol '{method}'")),
    };
    let base = profile_string(config, &["base_url", "baseURL"]).ok_or("Missing base_url")?;
    let mut base_url = match parse_http_url(&base, listen) {
        Err(e) if protocol == Protocol::Gemini && e == "Profile points back at this bridge" => {
            return Ok(ParsedProfile::Skipped(e));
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
    // DeepSeek accepts Claude aliases but may silently select a different
    // model with different image support. Keep plain Anthropic profiles native.
    let label = profile_string(config, &["identity"]);
    let identity_override = config.get("identity_override").and_then(Value::as_bool);
    let is_deepseek_anthropic = protocol == Protocol::Anthropic
        && (model.to_ascii_lowercase().starts_with("deepseek-")
            || base_url.host_str().is_some_and(|host| {
                host.trim_end_matches('.')
                    .eq_ignore_ascii_case("api.deepseek.com")
            }));
    let default_reasoning_effort = if is_deepseek_anthropic {
        profile_string(config, &["reasoning_effort", "reasoningEffort"])
            .map(|value| {
                normalize_deepseek_effort(&value)
                    .map(str::to_owned)
                    .ok_or_else(|| format!("Invalid DeepSeek reasoning_effort '{value}' in '{name}'"))
            })
            .transpose()?
    } else if protocol == Protocol::OpenAi {
        let caps = openai_messages::capabilities_for_model(&model);
        let is_responses = creation_path == "responses";
        profile_string(config, &["reasoning_effort", "reasoningEffort"])
            .map(|value| {
                let lower = value.to_ascii_lowercase();
                if lower == "default" {
                    Ok(None)
                } else if caps.supports_effort(&lower, is_responses) {
                    Ok(Some(lower))
                } else {
                    Err(format!(
                        "Invalid OpenAI reasoning_effort '{value}' for model '{model}' on {} in '{name}'",
                        if is_responses { "Responses" } else { "Chat Completions" }
                    ))
                }
            })
            .transpose()?
            .flatten()
    } else {
        None
    };
    let route_messages = protocol == Protocol::Anthropic
        && (label.is_some() || identity_override == Some(true) || is_deepseek_anthropic);
    let default_identity = identity_override
        .unwrap_or(route_messages || label.is_some())
        .then(|| label.clone().unwrap_or_else(|| model.clone()));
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
    let openai_options = if protocol == Protocol::OpenAi {
        Some(Arc::new(openai_messages::parse_openai_options(
            config,
            &model,
            creation_path == "responses",
            &name,
        )?))
    } else {
        None
    };
    Ok(ParsedProfile::Loaded(Box::new(ProviderProfile {
        gemini_options,
        openai_options,
        context_window: config.get("context_window").and_then(Value::as_u64),
        file_name: name,
        source,
        display_name: profile_string(config, &["name"]).unwrap_or_else(|| model.clone()),
        route_messages,
        identity: default_identity.clone(),
        default_identity,
        configured_identity_label: label,
        runtime_identity_override: None,
        model,
        protocol,
        base_url,
        creation_path,
        default_reasoning_effort,
        reasoning_effort: None,
        endpoint,
        credential_header,
        credential,
        managed_key,
        proxy_url,
        client,
    })))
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

#[cfg_attr(not(test), allow(dead_code))]
fn load_profiles(
    dir: &Path,
    settings: &Path,
    listen: SocketAddr,
    gemini_proxy: Option<&str>,
) -> Result<Vec<ProviderProfile>, String> {
    load_profiles_report(dir, settings, listen, gemini_proxy, false).map(|r| r.profiles)
}

#[allow(dead_code)]
fn load_profiles_with_policy(
    dir: &Path,
    settings: &Path,
    listen: SocketAddr,
    gemini_proxy: Option<&str>,
    skip_invalid: bool,
) -> Result<Vec<ProviderProfile>, String> {
    load_profiles_report(dir, settings, listen, gemini_proxy, skip_invalid).map(|r| r.profiles)
}

#[cfg_attr(not(test), allow(dead_code))]
fn load_profiles_detailed(
    dir: &Path,
    settings: &Path,
    listen: SocketAddr,
    gemini_proxy: Option<&str>,
    skip_invalid: bool,
) -> Result<(Vec<ProviderProfile>, Vec<ProfileLoadFailure>), String> {
    let report = load_profiles_report(dir, settings, listen, gemini_proxy, skip_invalid)?;
    Ok((report.profiles, report.failures))
}

fn load_profiles_report(
    dir: &Path,
    settings: &Path,
    listen: SocketAddr,
    gemini_proxy: Option<&str>,
    skip_invalid: bool,
) -> Result<ProfileLoadReport, String> {
    load_profiles_report_with_policy(dir, settings, listen, gemini_proxy, skip_invalid, cfg!(windows))
}

fn load_profiles_report_with_policy(
    dir: &Path,
    settings: &Path,
    listen: SocketAddr,
    gemini_proxy: Option<&str>,
    skip_invalid: bool,
    allow_case_insensitive: bool,
) -> Result<ProfileLoadReport, String> {
    let native_paths = provider_profile_paths(dir, is_native_provider_file_name)?;
    // Claim EVERY native provider filename upfront BEFORE parsing so a broken,
    // disabled (`enabled: false`), unsupported, or skipped native file can NEVER
    // be silently hijacked by an auto-imported legacy settings file.
    let mut native_claimed_exact = std::collections::HashSet::with_capacity(native_paths.len());
    let mut native_claimed_lower = std::collections::HashSet::with_capacity(native_paths.len());
    for path in &native_paths {
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        native_claimed_lower.insert(name.to_ascii_lowercase());
        native_claimed_exact.insert(name);
    }

    let mut profiles = Vec::new();
    let mut failures = Vec::new();
    let mut skipped_native = Vec::new();

    for path in native_paths {
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        let result = read_profile_json(&path).and_then(|json| {
            let object = json.as_object().ok_or("Expected a profile object")?;
            parse_profile_detailed(name.clone(), ProfileSource::Native, object, listen, gemini_proxy)
        });
        match result {
            Ok(ParsedProfile::Loaded(profile)) => profiles.push(*profile),
            Ok(ParsedProfile::Disabled) => {
                skipped_native.push(SkippedNativeProfile {
                    file_name: name,
                    reason: NativeSkipReason::Disabled,
                    detail: "Profile is disabled (enabled: false)".to_string(),
                });
            }
            Ok(ParsedProfile::Skipped(detail)) => {
                skipped_native.push(SkippedNativeProfile {
                    file_name: name,
                    reason: NativeSkipReason::RetiredOrLoopback,
                    detail,
                });
            }
            Err(error) if skip_invalid => {
                let safe_error = sanitize_profile_error_message(&error);
                warn!("Skipping invalid profile '{name}': {safe_error}");
                failures.push(ProfileLoadFailure {
                    file_name: name,
                    source: ProfileSource::Native,
                    error: safe_error,
                });
            }
            Err(error) => {
                let safe_error = sanitize_profile_error_message(&error);
                return Err(format!("Profile '{name}': {safe_error}"));
            }
        }
    }

    for path in provider_profile_paths(settings, is_provider_profile_file_name)? {
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        let shadowed_by_native = if allow_case_insensitive {
            native_claimed_lower.contains(&name.to_ascii_lowercase())
        } else {
            native_claimed_exact.contains(&name)
        };
        if shadowed_by_native {
            info!(
                file = %name,
                "Skipping legacy settings profile shadowed by native provider file"
            );
            continue;
        }
        let result = read_profile_json(&path).and_then(|v| match legacy_config(&v, listen) {
            Some(config) => {
                parse_profile_detailed(name.clone(), ProfileSource::Legacy, &config, listen, gemini_proxy)
            }
            None => Ok(ParsedProfile::Skipped(
                "Not a usable legacy settings profile".to_string(),
            )),
        });
        match result {
            Ok(ParsedProfile::Loaded(p))
                if !profiles.iter().any(|other| {
                    let same_name = if allow_case_insensitive {
                        other.file_name.eq_ignore_ascii_case(&name)
                    } else {
                        other.file_name == name
                    };
                    same_name || (other.base_url == p.base_url && other.model == p.model)
                }) =>
            {
                profiles.push(*p)
            }
            Err(e) => {
                let safe_error = sanitize_profile_error_message(&e);
                warn!("Skipping optional legacy profile '{name}': {safe_error}");
                failures.push(ProfileLoadFailure {
                    file_name: name,
                    source: ProfileSource::Legacy,
                    error: safe_error,
                });
            }
            _ => (),
        }
    }
    Ok(ProfileLoadReport {
        profiles,
        failures,
        skipped_native,
    })
}
