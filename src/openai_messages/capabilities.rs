// Model-aware OpenAI capability registry, effort normalization, Structured Outputs
// schema validation, and reasoning output-budget management.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OpenAiModelFamily {
    Gpt63Astra,
    Gpt62,
    Gpt6Other,
    Gpt5,
    OSeries,
    Gpt4Legacy,
    GenericCompatible,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct OpenAiModelCapabilities {
    pub(crate) family: OpenAiModelFamily,
    pub(crate) responses_efforts: &'static [&'static str],
    pub(crate) responses_effort_choices: &'static [&'static str],
    pub(crate) chat_efforts: &'static [&'static str],
    pub(crate) chat_effort_choices: &'static [&'static str],
    pub(crate) default_effort: Option<&'static str>,
    pub(crate) supports_max_effort_responses: bool,
    pub(crate) supports_max_effort_chat: bool,
    pub(crate) supports_append_updates: bool,
    pub(crate) supports_additional_tools: bool,
    pub(crate) supports_allowed_tools: bool,
    pub(crate) supports_structured_outputs: bool,
    pub(crate) supports_reasoning_context: bool,
    pub(crate) supports_persistent_reasoning: bool,
    pub(crate) supports_sampling_params: bool,
    pub(crate) context_window: Option<u64>,
    pub(crate) max_input_tokens: Option<u64>,
    pub(crate) max_output_tokens: Option<u64>,
    pub(crate) long_context_threshold: Option<u64>,
}

const EFFORTS_STANDARD: &[&str] = &["low", "medium", "high", "xhigh"];
const CHOICES_STANDARD: &[&str] = &["default", "low", "medium", "high", "xhigh"];
const EFFORTS_ASTRA_RESPONSES: &[&str] = &["low", "medium", "high", "xhigh", "max"];
const CHOICES_ASTRA_RESPONSES: &[&str] = &["default", "low", "medium", "high", "xhigh", "max"];
const EFFORTS_OSERIES: &[&str] = &["low", "medium", "high"];
const CHOICES_OSERIES: &[&str] = &["default", "low", "medium", "high"];
pub(crate) const OPENAI_REASONING_CONTEXTS: &[&str] = &["auto", "current_turn", "all_turns"];

fn matches_model_prefix(model_lower: &str, prefix: &str) -> bool {
    model_lower.strip_prefix(prefix).is_some_and(|suffix| {
        suffix.is_empty()
            || suffix.starts_with('-')
            || suffix.starts_with('.')
            || suffix.starts_with('_')
            || suffix.starts_with(':')
            || suffix.starts_with('/')
    })
}

fn strip_provider_namespace(model_lower: &str) -> &str {
    model_lower
        .rsplit_once('/')
        .map(|(_, tail)| tail)
        .unwrap_or(model_lower)
}

pub(crate) fn capabilities_for_model(model: &str) -> OpenAiModelCapabilities {
    let lower = model.trim().to_ascii_lowercase();
    let base = strip_provider_namespace(&lower);

    if matches_model_prefix(base, "gpt-6.3-astra") {
        return OpenAiModelCapabilities {
            family: OpenAiModelFamily::Gpt63Astra,
            responses_efforts: EFFORTS_ASTRA_RESPONSES,
            responses_effort_choices: CHOICES_ASTRA_RESPONSES,
            // OpenAI official docs: Chat Completions caps gpt-6.3-astra at xhigh (max may 400).
            chat_efforts: EFFORTS_STANDARD,
            chat_effort_choices: CHOICES_STANDARD,
            default_effort: Some("medium"),
            supports_max_effort_responses: true,
            supports_max_effort_chat: false,
            supports_append_updates: true,
            supports_additional_tools: true,
            supports_allowed_tools: true,
            supports_structured_outputs: true,
            supports_reasoning_context: true,
            supports_persistent_reasoning: true,
            supports_sampling_params: false,
            context_window: Some(1_050_000),
            max_input_tokens: Some(922_000),
            max_output_tokens: Some(128_000),
            long_context_threshold: Some(272_000),
        };
    }

    if matches_model_prefix(base, "gpt-6.2") {
        return OpenAiModelCapabilities {
            family: OpenAiModelFamily::Gpt62,
            responses_efforts: EFFORTS_STANDARD,
            responses_effort_choices: CHOICES_STANDARD,
            chat_efforts: EFFORTS_STANDARD,
            chat_effort_choices: CHOICES_STANDARD,
            default_effort: Some("medium"),
            supports_max_effort_responses: false,
            supports_max_effort_chat: false,
            supports_append_updates: true,
            supports_additional_tools: true,
            supports_allowed_tools: true,
            supports_structured_outputs: true,
            supports_reasoning_context: true,
            supports_persistent_reasoning: false,
            supports_sampling_params: false,
            context_window: None,
            max_input_tokens: None,
            max_output_tokens: None,
            long_context_threshold: None,
        };
    }

    if matches_model_prefix(base, "gpt-6") {
        // Do not assume arbitrary unknown gpt-6 variants support append updates or max effort.
        return OpenAiModelCapabilities {
            family: OpenAiModelFamily::Gpt6Other,
            responses_efforts: EFFORTS_STANDARD,
            responses_effort_choices: CHOICES_STANDARD,
            chat_efforts: EFFORTS_STANDARD,
            chat_effort_choices: CHOICES_STANDARD,
            default_effort: Some("medium"),
            supports_max_effort_responses: false,
            supports_max_effort_chat: false,
            supports_append_updates: false,
            supports_additional_tools: false,
            supports_allowed_tools: true,
            supports_structured_outputs: true,
            supports_reasoning_context: false,
            supports_persistent_reasoning: false,
            supports_sampling_params: false,
            context_window: None,
            max_input_tokens: None,
            max_output_tokens: None,
            long_context_threshold: None,
        };
    }

    if matches_model_prefix(base, "gpt-5") {
        return OpenAiModelCapabilities {
            family: OpenAiModelFamily::Gpt5,
            responses_efforts: EFFORTS_STANDARD,
            responses_effort_choices: CHOICES_STANDARD,
            chat_efforts: EFFORTS_STANDARD,
            chat_effort_choices: CHOICES_STANDARD,
            default_effort: Some("medium"),
            supports_max_effort_responses: false,
            supports_max_effort_chat: false,
            supports_append_updates: false,
            supports_additional_tools: false,
            supports_allowed_tools: false,
            supports_structured_outputs: true,
            supports_reasoning_context: false,
            supports_persistent_reasoning: false,
            supports_sampling_params: false,
            context_window: Some(400_000),
            max_input_tokens: Some(272_000),
            max_output_tokens: Some(128_000),
            long_context_threshold: None,
        };
    }

    if matches_model_prefix(base, "o1")
        || matches_model_prefix(base, "o3")
        || matches_model_prefix(base, "o4")
    {
        let legacy_no_structured = matches_model_prefix(base, "o1-mini")
            || matches_model_prefix(base, "o1-preview");
        return OpenAiModelCapabilities {
            family: OpenAiModelFamily::OSeries,
            responses_efforts: EFFORTS_OSERIES,
            responses_effort_choices: CHOICES_OSERIES,
            chat_efforts: EFFORTS_OSERIES,
            chat_effort_choices: CHOICES_OSERIES,
            default_effort: Some("medium"),
            supports_max_effort_responses: false,
            supports_max_effort_chat: false,
            supports_append_updates: false,
            supports_additional_tools: false,
            supports_allowed_tools: false,
            supports_structured_outputs: !legacy_no_structured,
            supports_reasoning_context: false,
            supports_persistent_reasoning: false,
            supports_sampling_params: false,
            context_window: Some(200_000),
            max_input_tokens: None,
            max_output_tokens: Some(100_000),
            long_context_threshold: None,
        };
    }

    if matches_model_prefix(base, "gpt-3.5")
        || base == "gpt-4"
        || matches_model_prefix(base, "gpt-4-0")
        || matches_model_prefix(base, "gpt-4-32k")
        || matches_model_prefix(base, "gpt-4-turbo")
        || matches_model_prefix(base, "gpt-4-vision")
    {
        return OpenAiModelCapabilities {
            family: OpenAiModelFamily::Gpt4Legacy,
            responses_efforts: EFFORTS_STANDARD,
            responses_effort_choices: CHOICES_STANDARD,
            chat_efforts: EFFORTS_STANDARD,
            chat_effort_choices: CHOICES_STANDARD,
            default_effort: None,
            supports_max_effort_responses: false,
            supports_max_effort_chat: false,
            supports_append_updates: false,
            supports_additional_tools: false,
            supports_allowed_tools: false,
            supports_structured_outputs: false,
            supports_reasoning_context: false,
            supports_persistent_reasoning: false,
            supports_sampling_params: true,
            context_window: Some(128_000),
            max_input_tokens: None,
            max_output_tokens: Some(4_096),
            long_context_threshold: None,
        };
    }

    OpenAiModelCapabilities {
        family: OpenAiModelFamily::GenericCompatible,
        responses_efforts: EFFORTS_STANDARD,
        responses_effort_choices: CHOICES_STANDARD,
        chat_efforts: EFFORTS_STANDARD,
        chat_effort_choices: CHOICES_STANDARD,
        default_effort: None,
        supports_max_effort_responses: false,
        supports_max_effort_chat: false,
        supports_append_updates: false,
        supports_additional_tools: false,
        supports_allowed_tools: false,
        supports_structured_outputs: true,
        supports_reasoning_context: false,
        supports_persistent_reasoning: false,
        supports_sampling_params: true,
        context_window: None,
        max_input_tokens: None,
        max_output_tokens: None,
        long_context_threshold: None,
    }
}

impl OpenAiModelCapabilities {
    pub(crate) fn effort_choices(&self, is_responses: bool) -> &'static [&'static str] {
        if is_responses {
            self.responses_effort_choices
        } else {
            self.chat_effort_choices
        }
    }

    pub(crate) fn supported_efforts(&self, is_responses: bool) -> &'static [&'static str] {
        if is_responses {
            self.responses_efforts
        } else {
            self.chat_efforts
        }
    }

    pub(crate) fn supports_effort(&self, effort: &str, is_responses: bool) -> bool {
        self.supported_efforts(is_responses).contains(&effort)
    }

    pub(crate) fn family_name(&self) -> &'static str {
        match self.family {
            OpenAiModelFamily::Gpt63Astra => "gpt-6.3-astra",
            OpenAiModelFamily::Gpt62 => "gpt-6.2",
            OpenAiModelFamily::Gpt6Other => "gpt-6",
            OpenAiModelFamily::Gpt5 => "gpt-5",
            OpenAiModelFamily::OSeries => "o-series",
            OpenAiModelFamily::Gpt4Legacy => "gpt-4-legacy",
            OpenAiModelFamily::GenericCompatible => "generic-openai",
        }
    }

    pub(crate) fn to_json(self, is_responses: bool, profile_context_window: Option<u64>) -> Value {
        json!({
            "family": self.family_name(),
            "effort_choices": self.effort_choices(is_responses),
            "default_effort": self.default_effort,
            "supports_max_effort": if is_responses { self.supports_max_effort_responses } else { self.supports_max_effort_chat },
            "supports_append_updates": is_responses && self.supports_append_updates,
            "supports_additional_tools": is_responses && self.supports_additional_tools,
            "supports_allowed_tools": is_responses && self.supports_allowed_tools,
            "supports_structured_outputs": self.supports_structured_outputs,
            "supports_reasoning_context": is_responses && self.supports_reasoning_context,
            "supports_persistent_reasoning": is_responses && self.supports_persistent_reasoning,
            "supports_sampling_params": self.supports_sampling_params,
            "context_window": profile_context_window.or(self.context_window),
            "max_input_tokens": self.max_input_tokens,
            "max_output_tokens": self.max_output_tokens,
            "long_context_threshold": self.long_context_threshold,
        })
    }
}

pub(crate) const DEFAULT_REASONING_BUDGET_MIN_TOKENS: u64 = 2_048;
pub(crate) const DEFAULT_SYSTEM_UPDATE_MAX_BYTES: usize = 512 * 1024;
pub(crate) const DEFAULT_SYSTEM_UPDATE_MAX_COUNT: usize = 16;

#[derive(Clone, Debug)]
pub(crate) struct OpenAiProfileOptions {
    pub(crate) reasoning_context: Option<String>,
    pub(crate) expand_reasoning_budget: bool,
    pub(crate) reasoning_budget_min_tokens: u64,
    pub(crate) reasoning_budget_cap: Option<u64>,
    pub(crate) response_timeout_secs: Option<u64>,
    pub(crate) system_update_max_bytes: usize,
    pub(crate) system_update_max_count: usize,
}

impl Default for OpenAiProfileOptions {
    fn default() -> Self {
        Self {
            reasoning_context: None,
            expand_reasoning_budget: false,
            reasoning_budget_min_tokens: DEFAULT_REASONING_BUDGET_MIN_TOKENS,
            reasoning_budget_cap: None,
            response_timeout_secs: None,
            system_update_max_bytes: DEFAULT_SYSTEM_UPDATE_MAX_BYTES,
            system_update_max_count: DEFAULT_SYSTEM_UPDATE_MAX_COUNT,
        }
    }
}

pub(crate) fn parse_openai_options(
    config: &Map<String, Value>,
    model: &str,
    is_responses: bool,
    name: &str,
) -> Result<OpenAiProfileOptions, String> {
    let caps = capabilities_for_model(model);
    let mut opts = OpenAiProfileOptions::default();

    if let Some(rc) = profile_string(config, &["reasoning_context", "reasoningContext"]) {
        let lower = rc.to_ascii_lowercase();
        if !OPENAI_REASONING_CONTEXTS.contains(&lower.as_str()) {
            return Err(format!(
                "Invalid OpenAI reasoning_context '{rc}' in '{name}'; expected auto, current_turn, or all_turns"
            ));
        }
        if !is_responses || !caps.supports_reasoning_context {
            return Err(format!(
                "Model '{model}' on {} does not support reasoning_context in '{name}'",
                if is_responses { "Responses" } else { "Chat Completions" }
            ));
        }
        opts.reasoning_context = Some(lower);
    }

    if let Some(expand) = config
        .get("expand_reasoning_budget")
        .or_else(|| config.get("expandReasoningBudget"))
    {
        opts.expand_reasoning_budget = expand
            .as_bool()
            .ok_or_else(|| format!("Field 'expand_reasoning_budget' in '{name}' must be a boolean"))?;
    }

    if let Some(min_tokens) = config
        .get("reasoning_budget_min_tokens")
        .or_else(|| config.get("reasoningBudgetMinTokens"))
        .filter(|v| !v.is_null())
    {
        let value = min_tokens
            .as_u64()
            .filter(|v| *v > 0)
            .ok_or_else(|| {
                format!(
                    "Field 'reasoning_budget_min_tokens' in '{name}' must be a positive integer"
                )
            })?;
        opts.reasoning_budget_min_tokens = value;
    }

    if let Some(cap) = config
        .get("reasoning_budget_cap")
        .or_else(|| config.get("reasoningBudgetCap"))
        .filter(|v| !v.is_null())
    {
        let value = cap
            .as_u64()
            .filter(|v| *v > 0)
            .ok_or_else(|| format!("Field 'reasoning_budget_cap' in '{name}' must be a positive integer"))?;
        opts.reasoning_budget_cap = Some(value);
    }

    if let Some(timeout) = config
        .get("response_timeout_secs")
        .or_else(|| config.get("responseTimeoutSecs"))
        .filter(|v| !v.is_null())
    {
        let secs = timeout
            .as_u64()
            .filter(|v| (30..=7200).contains(v))
            .ok_or_else(|| format!("Field 'response_timeout_secs' in '{name}' must be between 30 and 7200 seconds"))?;
        opts.response_timeout_secs = Some(secs);
    }

    if let Some(max_bytes) = config
        .get("system_update_max_bytes")
        .or_else(|| config.get("systemUpdateMaxBytes"))
        .filter(|v| !v.is_null())
    {
        let value = max_bytes
            .as_u64()
            .and_then(|v| usize::try_from(v).ok())
            .filter(|v| *v >= 1024 && *v <= REPLAY_ENTRY_BYTES)
            .ok_or_else(|| {
                format!(
                    "Field 'system_update_max_bytes' in '{name}' must be between 1024 and {REPLAY_ENTRY_BYTES}"
                )
            })?;
        opts.system_update_max_bytes = value;
    }

    if let Some(max_count) = config
        .get("system_update_max_count")
        .or_else(|| config.get("systemUpdateMaxCount"))
        .filter(|v| !v.is_null())
    {
        let value = max_count
            .as_u64()
            .and_then(|v| usize::try_from(v).ok())
            .filter(|v| (1..=1024).contains(v))
            .ok_or_else(|| {
                format!(
                    "Field 'system_update_max_count' in '{name}' must be between 1 and 1024"
                )
            })?;
        opts.system_update_max_count = value;
    }

    Ok(opts)
}

#[derive(Clone, Debug)]
pub(super) struct StructuredOutputSpec {
    pub(super) name: String,
    pub(super) strict: bool,
    pub(super) schema: Value,
    pub(super) description: Option<String>,
}

fn sanitize_schema_name(raw: Option<&str>) -> String {
    let Some(raw) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return "response".to_string();
    };
    let filtered: String = raw
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
                ch
            } else {
                '_'
            }
        })
        .take(64)
        .collect();
    if filtered.is_empty() {
        "response".to_string()
    } else {
        filtered
    }
}

const MAX_STRICT_SCHEMA_DEPTH: usize = 64;

/// Validates that a JSON Schema conforms to OpenAI Structured Outputs (`strict: true`)
/// per OpenAI's official Structured Outputs specification without mutating or stripping
/// any user-defined fields.
///
/// NOTE: Only applied to Structured Outputs (`output_config.format` / `output_format`
/// with `strict: true`). Ordinary non-strict function tool schemas are NOT validated
/// through this function.
fn validate_openai_strict_schema(schema: &Value, path: &str, is_root: bool) -> Result<(), String> {
    let root_obj = schema.as_object().ok_or_else(|| {
        format!("Structured Outputs JSON schema at '{path}' must be a JSON object")
    })?;
    let root_defs = root_obj.get("$defs").and_then(Value::as_object);
    let root_definitions = root_obj.get("definitions").and_then(Value::as_object);
    validate_openai_strict_schema_inner(schema, path, is_root, 0, root_defs, root_definitions)
}

fn is_valid_json_schema_type(name: &str) -> bool {
    matches!(
        name,
        "string" | "number" | "integer" | "boolean" | "object" | "array" | "null"
    )
}

fn validate_openai_strict_schema_inner(
    schema: &Value,
    path: &str,
    is_root: bool,
    depth: usize,
    root_defs: Option<&Map<String, Value>>,
    root_definitions: Option<&Map<String, Value>>,
) -> Result<(), String> {
    if depth > MAX_STRICT_SCHEMA_DEPTH {
        return Err(format!(
            "Structured Outputs JSON schema at '{path}' exceeds maximum supported nesting depth"
        ));
    }
    let Some(obj) = schema.as_object() else {
        return Err(format!(
            "Structured Outputs JSON schema at '{path}' must be a JSON object"
        ));
    };

    // OpenAI Structured Outputs unsupported keywords (verified against official docs:
    // https://developers.openai.com/api/docs/guides/structured-outputs#supported-schemas).
    const UNSUPPORTED_STRICT_KEYWORDS: &[&str] = &[
        "allOf",
        "oneOf",
        "not",
        "dependentRequired",
        "dependentSchemas",
        "dependencies",
        "if",
        "then",
        "else",
        "patternProperties",
        "unevaluatedProperties",
        "unevaluatedItems",
        "propertyNames",
        "contains",
        "minContains",
        "maxContains",
        "prefixItems",
    ];
    for keyword in UNSUPPORTED_STRICT_KEYWORDS {
        if obj.contains_key(*keyword) {
            return Err(format!(
                "Structured Outputs JSON schema at '{path}' uses '{keyword}', which is unsupported by OpenAI strict json_schema"
            ));
        }
    }

    if is_root {
        if obj.contains_key("$ref") {
            return Err(
                "OpenAI Structured Outputs does not support a top-level '$ref' at the schema root"
                    .to_string(),
            );
        }
        if obj.contains_key("anyOf") {
            return Err(
                "OpenAI Structured Outputs does not support top-level 'anyOf' at the schema root"
                    .to_string(),
            );
        }
        let root_type = obj.get("type").and_then(Value::as_str);
        if root_type != Some("object") {
            return Err(
                "OpenAI Structured Outputs requires the root JSON schema to have type \"object\""
                    .to_string(),
            );
        }
    }

    // Validate local `$ref` nodes (recursive `#`, `#/$defs/<name>`, `#/definitions/<name>`).
    if let Some(ref_val) = obj.get("$ref") {
        let ref_str = ref_val.as_str().ok_or_else(|| {
            format!("Structured Outputs schema '$ref' at '{path}' must be a string")
        })?;
        if obj.len() > 1 {
            return Err(format!(
                "OpenAI strict Structured Outputs does not allow sibling keywords alongside '$ref' at '{path}'"
            ));
        }
        if ref_str == "#" {
            return Ok(());
        } else if let Some(name) = ref_str.strip_prefix("#/$defs/") {
            if name.is_empty() || root_defs.is_none_or(|defs| !defs.contains_key(name)) {
                return Err(format!(
                    "Structured Outputs schema '$ref' at '{path}' references missing definition '{ref_str}'"
                ));
            }
            return Ok(());
        } else if let Some(name) = ref_str.strip_prefix("#/definitions/") {
            if name.is_empty() || root_definitions.is_none_or(|defs| !defs.contains_key(name)) {
                return Err(format!(
                    "Structured Outputs schema '$ref' at '{path}' references missing definition '{ref_str}'"
                ));
            }
            return Ok(());
        } else {
            return Err(format!(
                "OpenAI strict Structured Outputs '$ref' at '{path}' must be a local reference ('#', '#/$defs/...', or '#/definitions/...'), got '{ref_str}'"
            ));
        }
    }

    // Validate `type` if present, and reject untyped empty schemas.
    let mut is_object = false;
    let mut is_array = false;
    match obj.get("type") {
        Some(Value::String(s)) => {
            if !is_valid_json_schema_type(s) {
                return Err(format!(
                    "Structured Outputs JSON schema at '{path}' has unsupported type '{s}'"
                ));
            }
            is_object = s == "object";
            is_array = s == "array";
        }
        Some(Value::Array(arr)) => {
            if arr.is_empty() {
                return Err(format!(
                    "Structured Outputs JSON schema 'type' array at '{path}' must not be empty"
                ));
            }
            let mut seen = std::collections::HashSet::with_capacity(arr.len());
            for item in arr {
                let Some(t) = item.as_str() else {
                    return Err(format!(
                        "Structured Outputs JSON schema 'type' array at '{path}' must contain only strings"
                    ));
                };
                if !is_valid_json_schema_type(t) {
                    return Err(format!(
                        "Structured Outputs JSON schema at '{path}' has unsupported type '{t}'"
                    ));
                }
                if !seen.insert(t) {
                    return Err(format!(
                        "Structured Outputs JSON schema 'type' array at '{path}' contains duplicate type '{t}'"
                    ));
                }
                if t == "object" {
                    is_object = true;
                }
                if t == "array" {
                    is_array = true;
                }
            }
        }
        Some(_) => {
            return Err(format!(
                "Structured Outputs JSON schema 'type' at '{path}' must be a string or array of strings"
            ));
        }
        None => {
            if obj.contains_key("properties") {
                is_object = true;
            }
            if obj.contains_key("items") {
                is_array = true;
            }
            if !is_object
                && !is_array
                && !obj.contains_key("anyOf")
                && !obj.contains_key("enum")
                && !obj.contains_key("const")
            {
                return Err(format!(
                    "Structured Outputs JSON schema at '{path}' is missing 'type', 'anyOf', 'enum', 'const', or '$ref'"
                ));
            }
        }
    }

    if is_object {
        if obj.get("additionalProperties") != Some(&Value::Bool(false)) {
            return Err(format!(
                "OpenAI strict Structured Outputs requires 'additionalProperties: false' on object schema at '{path}'"
            ));
        }
        let props_obj = obj
            .get("properties")
            .and_then(Value::as_object)
            .ok_or_else(|| {
                format!(
                    "OpenAI strict Structured Outputs requires object field 'properties' at '{path}'"
                )
            })?;
        let required = obj
            .get("required")
            .and_then(Value::as_array)
            .ok_or_else(|| {
                format!(
                    "OpenAI strict Structured Outputs requires a 'required' array listing all properties at '{path}'"
                )
            })?;
        let mut required_names = std::collections::HashSet::with_capacity(required.len());
        for req_item in required {
            let Some(name) = req_item.as_str() else {
                return Err(format!(
                    "Structured Outputs schema 'required' at '{path}' must contain only strings"
                ));
            };
            if !required_names.insert(name) {
                return Err(format!(
                    "OpenAI strict Structured Outputs 'required' at '{path}' lists property '{name}' more than once"
                ));
            }
            if !props_obj.contains_key(name) {
                return Err(format!(
                    "OpenAI strict Structured Outputs 'required' at '{path}' references undeclared property '{name}'"
                ));
            }
        }
        for (prop_name, prop_schema) in props_obj {
            if !required_names.contains(prop_name.as_str()) {
                return Err(format!(
                    "OpenAI strict Structured Outputs requires property '{prop_name}' at '{path}' to be listed in 'required'"
                ));
            }
            validate_openai_strict_schema_inner(
                prop_schema,
                &format!("{path}.properties.{prop_name}"),
                false,
                depth + 1,
                root_defs,
                root_definitions,
            )?;
        }
    }

    if is_array {
        let items = obj.get("items").ok_or_else(|| {
            format!(
                "OpenAI strict Structured Outputs requires 'items' schema on array at '{path}'"
            )
        })?;
        if !items.is_object() {
            return Err(format!(
                "OpenAI strict Structured Outputs requires 'items' at '{path}' to be a schema object"
            ));
        }
        validate_openai_strict_schema_inner(
            items,
            &format!("{path}.items"),
            false,
            depth + 1,
            root_defs,
            root_definitions,
        )?;
    }

    if let Some(list) = obj.get("anyOf") {
        let arr = list.as_array().ok_or_else(|| {
            format!("Structured Outputs schema 'anyOf' at '{path}' must be an array")
        })?;
        if arr.is_empty() {
            return Err(format!(
                "Structured Outputs schema 'anyOf' at '{path}' must not be empty"
            ));
        }
        for (idx, sub) in arr.iter().enumerate() {
            validate_openai_strict_schema_inner(
                sub,
                &format!("{path}.anyOf[{idx}]"),
                false,
                depth + 1,
                root_defs,
                root_definitions,
            )?;
        }
    }

    if let Some(enum_val) = obj.get("enum") {
        let arr = enum_val.as_array().ok_or_else(|| {
            format!("Structured Outputs schema 'enum' at '{path}' must be an array")
        })?;
        if arr.is_empty() {
            return Err(format!(
                "Structured Outputs schema 'enum' at '{path}' must not be empty"
            ));
        }
    }

    for defs_key in ["$defs", "definitions"] {
        if let Some(defs) = obj.get(defs_key) {
            let defs_obj = defs.as_object().ok_or_else(|| {
                format!("Structured Outputs schema '{defs_key}' at '{path}' must be an object")
            })?;
            for (def_name, def_schema) in defs_obj {
                validate_openai_strict_schema_inner(
                    def_schema,
                    &format!("{path}.{defs_key}.{def_name}"),
                    false,
                    depth + 1,
                    root_defs,
                    root_definitions,
                )?;
            }
        }
    }

    Ok(())
}

pub(super) fn extract_structured_output(
    request: &Value,
    caps: &OpenAiModelCapabilities,
    model: &str,
) -> Result<Option<StructuredOutputSpec>, String> {
    let format_from_config = request
        .get("output_config")
        .filter(|v| !v.is_null())
        .map(|cfg| {
            cfg.as_object()
                .ok_or_else(|| "Field 'output_config' must be a JSON object".to_string())
        })
        .transpose()?
        .and_then(|cfg| cfg.get("format"))
        .filter(|v| !v.is_null());

    let format_legacy = request
        .get("output_format")
        .filter(|v| !v.is_null());

    if format_from_config.is_some() && format_legacy.is_some() {
        return Err(
            "Specify only one of 'output_config.format' or 'output_format', not both".to_string(),
        );
    }

    let Some(raw_format) = format_from_config.or(format_legacy) else {
        return Ok(None);
    };

    if !caps.supports_structured_outputs {
        return Err(format!(
            "Model '{model}' does not support Structured Outputs (json_schema); refusing to silently downgrade to plain text"
        ));
    }

    let obj = raw_format
        .as_object()
        .ok_or_else(|| "Structured output format must be a JSON object".to_string())?;
    let kind = obj
        .get("type")
        .and_then(Value::as_str)
        .ok_or_else(|| "Structured output format is missing string field 'type'".to_string())?;

    if kind != "json_schema" {
        return Err(format!(
            "Unsupported structured output format type '{kind}'; OpenAI Messages adapter supports 'json_schema'"
        ));
    }

    let schema = obj
        .get("schema")
        .filter(|v| v.is_object())
        .cloned()
        .ok_or_else(|| {
            "Structured output format of type 'json_schema' requires a JSON object field 'schema'"
                .to_string()
        })?;

    let strict = match obj.get("strict") {
        None | Some(Value::Null) => true,
        Some(Value::Bool(b)) => *b,
        _ => return Err("Structured output field 'strict' must be a boolean".to_string()),
    };

    if strict {
        validate_openai_strict_schema(&schema, "$", true)?;
    }

    let name = sanitize_schema_name(
        obj.get("name")
            .and_then(Value::as_str)
            .or_else(|| schema.get("title").and_then(Value::as_str)),
    );
    let description = match obj.get("description") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if !s.trim().is_empty() => Some(s.clone()),
        Some(Value::String(_)) => None,
        _ => return Err("Structured output field 'description' must be a string".to_string()),
    };

    Ok(Some(StructuredOutputSpec {
        name,
        strict,
        schema,
        description,
    }))
}

impl StructuredOutputSpec {
    pub(super) fn to_responses_text_format(&self) -> Value {
        let mut fmt = Map::new();
        fmt.insert("type".into(), json!("json_schema"));
        fmt.insert("name".into(), json!(self.name));
        fmt.insert("strict".into(), json!(self.strict));
        fmt.insert("schema".into(), self.schema.clone());
        if let Some(desc) = &self.description {
            fmt.insert("description".into(), json!(desc));
        }
        Value::Object(fmt)
    }

    pub(super) fn to_chat_response_format(&self) -> Value {
        let mut inner = Map::new();
        inner.insert("name".into(), json!(self.name));
        inner.insert("strict".into(), json!(self.strict));
        inner.insert("schema".into(), self.schema.clone());
        if let Some(desc) = &self.description {
            inner.insert("description".into(), json!(desc));
        }
        json!({
            "type": "json_schema",
            "json_schema": Value::Object(inner)
        })
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct OutputBudgetDecision {
    pub(super) requested_max_tokens: u64,
    pub(super) effective_max_output: u64,
    pub(super) expanded: bool,
    pub(super) skipped_small_request: bool,
    pub(super) clamped_to_model_limit: bool,
    pub(super) cancelled_for_context: bool,
    pub(super) input_near_or_over_limit: bool,
    pub(super) long_context_warning: bool,
}

/// Computes the effective output token limit from the final wire request's estimated
/// input size and model/profile constraints.
///
/// - Default (`expand_reasoning_budget: false`) strictly respects client `max_tokens`,
///   clamping only to the model's hard maximum output limit.
/// - Even when `expand_reasoning_budget: true`, requests below `reasoning_budget_min_tokens`
///   (default `2048`) are never expanded so auxiliary small requests stay cheap.
/// - `reasoning_budget_cap` bounds only automatic expansion and never lowers a larger
///   client-requested budget (only the model's hard `max_output_tokens` clamps it).
/// - Conservative local input estimates (`estimated_input_tokens`) constrain automatic
///   expansion against BOTH `max_input_tokens` and `context_window` without falsely
///   rejecting legitimate upstream requests.
pub(super) fn resolve_output_budget(
    requested_max_tokens: u64,
    profile: &ProviderProfile,
    caps: &OpenAiModelCapabilities,
    effective_effort: Option<&str>,
    estimated_input_tokens: u64,
) -> Result<OutputBudgetDecision, String> {
    if requested_max_tokens == 0 {
        return Err("Field 'max_tokens' must be a positive integer".to_string());
    }
    let model_max_output = caps.max_output_tokens;
    let effective_context_window = profile.context_window.or(caps.context_window);
    let effective_max_input = match (caps.max_input_tokens, effective_context_window) {
        (Some(mi), Some(cw)) => Some(mi.min(cw)),
        (Some(mi), None) => Some(mi),
        (None, Some(cw)) => Some(cw),
        (None, None) => None,
    };
    let remaining_context =
        effective_context_window.map(|cw| cw.saturating_sub(estimated_input_tokens));
    let input_near_or_over_limit =
        effective_max_input.is_some_and(|mi| estimated_input_tokens >= mi);
    let long_context_warning = caps
        .long_context_threshold
        .is_some_and(|threshold| estimated_input_tokens > threshold);

    let mut limit = requested_max_tokens;
    let mut expanded = false;
    let mut skipped_small_request = false;
    let mut clamped = false;
    let mut cancelled_for_context = false;

    if let Some(opts) = &profile.openai_options {
        if opts.expand_reasoning_budget && effective_effort.is_some() {
            if requested_max_tokens < opts.reasoning_budget_min_tokens {
                skipped_small_request = true;
            } else {
                // Effort-scaled reasoning headroom (never an arbitrary blind multiplier):
                // low: +4096, medium: +8192, high: +16384, xhigh: +32768, max: +49152.
                let headroom: u64 = match effective_effort {
                    Some("low") => 4_096,
                    Some("medium") => 8_192,
                    Some("high") => 16_384,
                    Some("xhigh") => 32_768,
                    Some("max") => 49_152,
                    _ => 0,
                };
                if headroom > 0 {
                    let mut candidate = requested_max_tokens.saturating_add(headroom);
                    if let Some(cap) = opts.reasoning_budget_cap {
                        // Cap limits automatic expansion without lowering the client's original budget.
                        candidate = candidate.min(cap.max(requested_max_tokens));
                    }
                    if let Some(max_out) = model_max_output {
                        candidate = candidate.min(max_out);
                    }
                    if input_near_or_over_limit {
                        cancelled_for_context = true;
                        candidate = requested_max_tokens;
                    } else if let Some(rem) = remaining_context {
                        if rem <= requested_max_tokens {
                            cancelled_for_context = true;
                            candidate = requested_max_tokens;
                        } else if rem < candidate {
                            candidate = rem;
                        }
                    }
                    if candidate > requested_max_tokens {
                        limit = candidate;
                        expanded = true;
                    }
                }
            }
        }
    }

    if let Some(max_out) = model_max_output {
        if limit > max_out {
            limit = max_out;
            clamped = true;
        }
    }

    Ok(OutputBudgetDecision {
        requested_max_tokens,
        effective_max_output: limit,
        expanded,
        skipped_small_request,
        clamped_to_model_limit: clamped,
        cancelled_for_context,
        input_near_or_over_limit,
        long_context_warning,
    })
}
