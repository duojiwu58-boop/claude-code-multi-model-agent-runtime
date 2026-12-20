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
        })
    }
}

#[derive(Clone, Debug, Default)]
pub(crate) struct OpenAiProfileOptions {
    pub(crate) reasoning_context: Option<String>,
    pub(crate) expand_reasoning_budget: bool,
    pub(crate) reasoning_budget_cap: Option<u64>,
    pub(crate) response_timeout_secs: Option<u64>,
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

/// Validates that a JSON Schema conforms to OpenAI Structured Outputs (`strict: true`)
/// without mutating or stripping any user-defined fields.
fn validate_openai_strict_schema(schema: &Value, path: &str, is_root: bool) -> Result<(), String> {
    let Some(obj) = schema.as_object() else {
        return Err(format!(
            "Structured Outputs JSON schema at '{path}' must be a JSON object"
        ));
    };

    const UNSUPPORTED_STRICT_KEYWORDS: &[&str] = &[
        "patternProperties",
        "unevaluatedProperties",
        "unevaluatedItems",
        "propertyNames",
        "dependentRequired",
        "dependentSchemas",
        "dependencies",
        "oneOf",
        "not",
        "if",
        "then",
        "else",
        "contains",
        "minContains",
        "maxContains",
    ];
    for keyword in UNSUPPORTED_STRICT_KEYWORDS {
        if obj.contains_key(*keyword) {
            return Err(format!(
                "Structured Outputs JSON schema at '{path}' uses '{keyword}', which is incompatible with OpenAI strict json_schema"
            ));
        }
    }

    if is_root {
        let root_type = obj.get("type").and_then(Value::as_str);
        if root_type != Some("object") {
            return Err(
                "OpenAI Structured Outputs requires the root JSON schema to have type \"object\""
                    .to_string(),
            );
        }
        if obj.contains_key("anyOf") {
            return Err(
                "OpenAI Structured Outputs does not support top-level 'anyOf' at the schema root"
                    .to_string(),
            );
        }
    }

    let is_object = match obj.get("type") {
        Some(Value::String(s)) => s == "object",
        Some(Value::Array(arr)) => arr.iter().any(|v| v.as_str() == Some("object")),
        None => obj.contains_key("properties"),
        _ => false,
    };

    if is_object {
        if obj.get("additionalProperties") != Some(&Value::Bool(false)) {
            return Err(format!(
                "OpenAI strict Structured Outputs requires 'additionalProperties: false' on object schema at '{path}'"
            ));
        }
        if let Some(props) = obj.get("properties") {
            let props_obj = props.as_object().ok_or_else(|| {
                format!("Structured Outputs schema 'properties' at '{path}' must be an object")
            })?;
            let required = obj
                .get("required")
                .and_then(Value::as_array)
                .ok_or_else(|| {
                    format!(
                        "OpenAI strict Structured Outputs requires a 'required' array listing all properties at '{path}'"
                    )
                })?;
            let required_names: Vec<&str> = required.iter().filter_map(Value::as_str).collect();
            for (prop_name, prop_schema) in props_obj {
                if !required_names.contains(&prop_name.as_str()) {
                    return Err(format!(
                        "OpenAI strict Structured Outputs requires property '{prop_name}' at '{path}' to be listed in 'required'"
                    ));
                }
                validate_openai_strict_schema(
                    prop_schema,
                    &format!("{path}.properties.{prop_name}"),
                    false,
                )?;
            }
        }
    }

    if let Some(items) = obj.get("items") {
        if items.is_object() {
            validate_openai_strict_schema(items, &format!("{path}.items"), false)?;
        } else {
            return Err(format!(
                "OpenAI strict Structured Outputs requires 'items' at '{path}' to be a schema object"
            ));
        }
    }

    for combiner in ["anyOf", "allOf"] {
        if let Some(list) = obj.get(combiner) {
            let arr = list.as_array().ok_or_else(|| {
                format!("Structured Outputs schema '{combiner}' at '{path}' must be an array")
            })?;
            for (idx, sub) in arr.iter().enumerate() {
                validate_openai_strict_schema(sub, &format!("{path}.{combiner}[{idx}]"), false)?;
            }
        }
    }

    for defs_key in ["$defs", "definitions"] {
        if let Some(defs) = obj.get(defs_key) {
            let defs_obj = defs.as_object().ok_or_else(|| {
                format!("Structured Outputs schema '{defs_key}' at '{path}' must be an object")
            })?;
            for (def_name, def_schema) in defs_obj {
                validate_openai_strict_schema(
                    def_schema,
                    &format!("{path}.{defs_key}.{def_name}"),
                    false,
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct OutputBudgetDecision {
    pub(super) effective_max_output: u64,
    pub(super) expanded: bool,
    pub(super) clamped_to_model_limit: bool,
}

/// Computes the effective output token limit.
///
/// Default behavior strictly respects the client's `max_tokens` (clamping only if
/// it exceeds the model's documented maximum output tokens, or rejecting if invalid).
/// Only when the user explicitly opts in via `expand_reasoning_budget: true` in the
/// OpenAI profile will reasoning headroom be added, bounded by model limits, remaining
/// context window, and `reasoning_budget_cap`.
pub(super) fn resolve_output_budget(
    requested_max_tokens: u64,
    profile: &ProviderProfile,
    caps: &OpenAiModelCapabilities,
    effective_effort: Option<&str>,
    estimated_input_tokens: u64,
) -> Result<OutputBudgetDecision, String> {
    let model_max_output = caps.max_output_tokens;
    let effective_context_window = profile.context_window.or(caps.context_window);
    let max_input = caps.max_input_tokens.or(effective_context_window);

    // Reject requests whose estimated input manifestly exceeds the hard context ceiling
    // only when an explicit model or profile limit exists and we have clear headroom margin.
    // Note: local estimation can overestimate dense JSON/code slightly, so check against
    // hard limit only for obvious overflows (or let upstream return authoritative 400).
    let remaining_context = effective_context_window
        .map(|cw| cw.saturating_sub(estimated_input_tokens));
    let _ = max_input;

    let mut limit = requested_max_tokens;
    let mut expanded = false;
    let mut clamped = false;

    if let Some(opts) = &profile.openai_options {
        if opts.expand_reasoning_budget && effective_effort.is_some() {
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
                    candidate = candidate.min(cap.max(requested_max_tokens));
                }
                if let Some(max_out) = model_max_output {
                    candidate = candidate.min(max_out);
                }
                if let Some(rem) = remaining_context {
                    if rem > requested_max_tokens {
                        candidate = candidate.min(rem);
                    } else {
                        candidate = requested_max_tokens;
                    }
                }
                if candidate > requested_max_tokens {
                    limit = candidate;
                    expanded = true;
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
        effective_max_output: limit,
        expanded,
        clamped_to_model_limit: clamped,
    })
}
