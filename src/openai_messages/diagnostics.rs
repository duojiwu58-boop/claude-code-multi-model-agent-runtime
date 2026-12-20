// Bounded, privacy-preserving in-memory OpenAI diagnostics and metrics.
//
// Never stores API keys, Authorization headers, user IDs, prompts, system text,
// tool arguments/outputs, or encrypted reasoning contents.

use std::collections::BTreeMap;

const MAX_DIAGNOSTIC_RECORDS: usize = 64;

#[derive(Clone, Debug, Default)]
pub(crate) struct OpenAiUsageMetrics {
    pub(crate) input_tokens: Option<u64>,
    pub(crate) output_tokens: Option<u64>,
    pub(crate) cached_tokens: Option<u64>,
    pub(crate) reasoning_tokens: Option<u64>,
}

impl OpenAiUsageMetrics {
    pub(crate) fn from_responses_usage(usage: Option<&Value>) -> Self {
        let Some(u) = usage.filter(|v| v.is_object()) else {
            return Self::default();
        };
        Self {
            input_tokens: u.get("input_tokens").and_then(Value::as_u64),
            output_tokens: u.get("output_tokens").and_then(Value::as_u64),
            cached_tokens: u
                .pointer("/input_tokens_details/cached_tokens")
                .and_then(Value::as_u64),
            reasoning_tokens: u
                .pointer("/output_tokens_details/reasoning_tokens")
                .and_then(Value::as_u64),
        }
    }

    pub(crate) fn from_chat_usage(usage: Option<&Value>) -> Self {
        let Some(u) = usage.filter(|v| v.is_object()) else {
            return Self::default();
        };
        Self {
            input_tokens: u.get("prompt_tokens").and_then(Value::as_u64),
            output_tokens: u.get("completion_tokens").and_then(Value::as_u64),
            cached_tokens: u
                .pointer("/prompt_tokens_details/cached_tokens")
                .and_then(Value::as_u64),
            reasoning_tokens: u
                .pointer("/completion_tokens_details/reasoning_tokens")
                .and_then(Value::as_u64),
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct OpenAiDiagnosticRecord {
    pub(crate) timestamp_epoch_ms: u128,
    pub(crate) profile_file: String,
    pub(crate) configured_model: String,
    pub(crate) response_model: Option<String>,
    pub(crate) effective_effort: String,
    pub(crate) transport: &'static str,
    pub(crate) endpoint_kind: &'static str, // "messages" | "count_tokens"
    pub(crate) streaming: bool,
    pub(crate) usage: OpenAiUsageMetrics,
    pub(crate) total_ms: u64,
    pub(crate) first_event_ms: Option<u64>,
    pub(crate) first_text_ms: Option<u64>,
    pub(crate) continuation_status: &'static str,
    pub(crate) cache_hit: bool,
    pub(crate) cache_miss_reason: Option<&'static str>,
    pub(crate) replay_reset_reason: Option<&'static str>,
    pub(crate) system_update_count: usize,
    pub(crate) system_update_bytes: usize,
    pub(crate) replay_input_estimated_tokens: Option<u64>,
    pub(crate) replay_entry_bytes: Option<usize>,
    pub(crate) long_context_warning: bool,
    pub(crate) returned_reasoning_items: usize,
    pub(crate) replayed_reasoning_items: usize,
    pub(crate) replay_store_outcome: Option<&'static str>, // "stored" | "incomplete" | "oversized" | "upstream-transformed" | "unencrypted" | "no-session"
    pub(crate) token_count_source: Option<&'static str>,   // "openai-native" | "estimated-fallback"
    pub(crate) stop_reason: Option<String>,
    pub(crate) truncation_reason: Option<&'static str>,
    pub(crate) diagnostic_flags: Vec<&'static str>,
    pub(crate) tool_call_count: usize,
    pub(crate) structured_output: bool,
    pub(crate) requested_max_tokens: Option<u64>,
    pub(crate) effective_max_output_tokens: Option<u64>,
    pub(crate) budget_expanded: bool,
    pub(crate) budget_skipped_small_request: bool,
    pub(crate) budget_clamped: bool,
    pub(crate) budget_cancelled_for_context: bool,
    pub(crate) upstream_status: Option<u16>,
    pub(crate) error_category: Option<&'static str>,
}

#[derive(Default)]
pub(crate) struct OpenAiDiagnosticsStore {
    recent: VecDeque<OpenAiDiagnosticRecord>,
    total_requests: u64,
    total_count_tokens: u64,
    native_token_counts: u64,
    estimated_token_counts: u64,
    continuation_counts: BTreeMap<&'static str, u64>,
    store_outcome_counts: BTreeMap<&'static str, u64>,
    truncation_counts: BTreeMap<&'static str, u64>,
    error_category_counts: BTreeMap<&'static str, u64>,
}

impl OpenAiDiagnosticsStore {
    pub(crate) fn record(&mut self, entry: OpenAiDiagnosticRecord) {
        if entry.endpoint_kind == "count_tokens" {
            self.total_count_tokens += 1;
            match entry.token_count_source {
                Some("openai-native") => self.native_token_counts += 1,
                Some("estimated-fallback") => self.estimated_token_counts += 1,
                _ => {}
            }
        } else {
            self.total_requests += 1;
            *self
                .continuation_counts
                .entry(entry.continuation_status)
                .or_insert(0) += 1;
            if let Some(outcome) = entry.replay_store_outcome {
                *self.store_outcome_counts.entry(outcome).or_insert(0) += 1;
            }
            if let Some(reason) = entry.truncation_reason {
                *self.truncation_counts.entry(reason).or_insert(0) += 1;
            }
            if let Some(cat) = entry.error_category {
                *self.error_category_counts.entry(cat).or_insert(0) += 1;
            }
        }
        if self.recent.len() >= MAX_DIAGNOSTIC_RECORDS {
            self.recent.pop_front();
        }
        self.recent.push_back(entry);
    }

    pub(crate) fn snapshot_json(&self) -> Value {
        let replayed = *self.continuation_counts.get("replayed").unwrap_or(&0);
        // Eligible multi-turn lookup denominator excludes first turns ("fresh") and stateless ("no-session") requests.
        let non_fresh_session_lookups: u64 = self
            .continuation_counts
            .iter()
            .filter(|(k, _)| !matches!(**k, "fresh" | "no-session" | "n/a"))
            .map(|(_, v)| *v)
            .sum();
        let replay_hit_rate = if non_fresh_session_lookups > 0 {
            Some(replayed as f64 / non_fresh_session_lookups as f64)
        } else {
            None
        };

        let recent: Vec<Value> = self
            .recent
            .iter()
            .rev()
            .map(|r| {
                json!({
                    "timestamp_epoch_ms": r.timestamp_epoch_ms,
                    "profile": r.profile_file,
                    "configured_model": r.configured_model,
                    "response_model": r.response_model,
                    "effective_effort": r.effective_effort,
                    "transport": r.transport,
                    "endpoint_kind": r.endpoint_kind,
                    "streaming": r.streaming,
                    "usage": {
                        "input_tokens": r.usage.input_tokens,
                        "output_tokens": r.usage.output_tokens,
                        "cached_tokens": r.usage.cached_tokens,
                        "reasoning_tokens": r.usage.reasoning_tokens,
                        "note": "reasoning_tokens is already included in output_tokens"
                    },
                    "timing_ms": {
                        "total": r.total_ms,
                        "first_event": r.first_event_ms,
                        "first_text": r.first_text_ms
                    },
                    "continuation": {
                        "status": r.continuation_status,
                        "cache_hit": r.cache_hit,
                        "miss_reason": r.cache_miss_reason,
                        "replay_reset_reason": r.replay_reset_reason,
                        "system_update_count": r.system_update_count,
                        "system_update_bytes": r.system_update_bytes,
                        "replay_input_estimated_tokens": r.replay_input_estimated_tokens,
                        "replay_entry_bytes": r.replay_entry_bytes,
                        "long_context_warning": r.long_context_warning,
                        "returned_reasoning_items": r.returned_reasoning_items,
                        "replayed_reasoning_items": r.replayed_reasoning_items,
                        "store_outcome": r.replay_store_outcome,
                        "replayed_note": "replayed_reasoning_items reflects items sent upstream; upstream adoption is not guaranteed"
                    },
                    "budget": {
                        "requested_max_tokens": r.requested_max_tokens,
                        "effective_max_output_tokens": r.effective_max_output_tokens,
                        "expanded": r.budget_expanded,
                        "skipped_small_request": r.budget_skipped_small_request,
                        "clamped_to_model_limit": r.budget_clamped,
                        "cancelled_for_context": r.budget_cancelled_for_context,
                        "estimated_input_tokens": r.replay_input_estimated_tokens,
                        "long_context_warning": r.long_context_warning
                    },
                    "token_count_source": r.token_count_source,
                    "stop_reason": r.stop_reason,
                    "truncation_reason": r.truncation_reason,
                    "diagnostic_flags": r.diagnostic_flags,
                    "tool_call_count": r.tool_call_count,
                    "structured_output": r.structured_output,
                    "budget_expanded": r.budget_expanded,
                    "upstream_status": r.upstream_status,
                    "error_category": r.error_category
                })
            })
            .collect();

        json!({
            "summary": {
                "total_messages_requests": self.total_requests,
                "total_count_tokens_requests": self.total_count_tokens,
                "token_count_sources": {
                    "openai_native": self.native_token_counts,
                    "estimated_fallback": self.estimated_token_counts
                },
                "continuation_outcomes": self.continuation_counts,
                "continuation_store_outcomes": self.store_outcome_counts,
                "continuation_eligible_lookups": non_fresh_session_lookups,
                "continuation_replayed": replayed,
                "continuation_hit_rate": replay_hit_rate,
                "truncations": self.truncation_counts,
                "error_categories": self.error_category_counts
            },
            "recent_limit": MAX_DIAGNOSTIC_RECORDS,
            "recent": recent
        })
    }
}

pub(crate) fn now_epoch_ms() -> u128 {
    std::time::SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

pub(crate) fn classify_error_category(status: StatusCode, message: &str) -> &'static str {
    let lower = message.to_ascii_lowercase();
    if [
        "context length",
        "context_length",
        "context window",
        "maximum context",
        "too many tokens",
        "prompt is too long",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
    {
        return "context_length_exceeded";
    }
    match status.as_u16() {
        400 => "invalid_request",
        401 => "authentication",
        403 => "permission",
        404 => "not_found",
        408 => "timeout",
        409 => "conflict",
        413 => "payload_too_large",
        429 => "rate_limited",
        500..=599 => "upstream_5xx",
        _ if status.is_client_error() => "client_error",
        _ => "api_error",
    }
}
