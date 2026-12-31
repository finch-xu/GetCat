//! Structured LLM response inspector: split thinking/tool/answer blocks, normalized cross-provider
//! token usage and per-block attribution, JSON tool-argument diagnostics, citations, logprobs,
//! provider JSONPath ledger, and HTTP gateway rate-limit telemetry.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::time::Duration;

use serde::Serialize;
use serde_json::Value;

use crate::sse::{LlmStream, Usage};

/// Maximum number of logprob tokens retained per response so UI rendering stays bounded.
pub const MAX_LOGPROB_TOKENS: usize = 512;

/// Recognized LLM API wire format / provider family.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LlmProvider {
    OpenAiChat,
    OpenAiResponses,
    Anthropic,
    Gemini,
    GeminiInteractions,
    Ollama,
    #[default]
    Unknown,
}

impl LlmProvider {
    /// Short human-readable provider protocol name.
    pub fn label(self) -> &'static str {
        match self {
            LlmProvider::OpenAiChat => "OpenAI Chat Completions",
            LlmProvider::OpenAiResponses => "OpenAI Responses API",
            LlmProvider::Anthropic => "Anthropic Messages API",
            LlmProvider::Gemini => "Google Gemini",
            LlmProvider::GeminiInteractions => "Google Gemini Interactions",
            LlmProvider::Ollama => "Ollama",
            LlmProvider::Unknown => "LLM",
        }
    }
}

/// Classification of a tool invocation inside an LLM response.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolCallKind {
    Function,
    Custom,
    ServerTool { category: String },
}

/// A single assembled tool call (client function call or hosted server-side tool).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LlmToolCall {
    /// 1-based display index in emission order.
    pub index: usize,
    /// Internal stream slot key (OpenAI `index` or Anthropic content block `index`).
    #[serde(skip)]
    pub stream_index: Option<usize>,
    pub call_id: String,
    pub kind: ToolCallKind,
    pub name: String,
    pub raw_arguments: String,
    pub pretty_arguments: Option<String>,
    pub argument_pairs: Vec<(String, String)>,
    pub json_valid: bool,
    pub json_error: Option<String>,
    pub server_result: Option<String>,
}

impl LlmToolCall {
    /// Finalizes JSON validation, pretty-printed output, and top-level key-value pairs.
    pub fn finalize(&mut self) {
        let trimmed = self.raw_arguments.trim();
        if trimmed.is_empty() {
            self.json_valid = true;
            self.json_error = None;
            self.pretty_arguments = None;
            self.argument_pairs.clear();
            return;
        }
        match serde_json::from_str::<Value>(trimmed) {
            Ok(val) => {
                self.json_valid = true;
                self.json_error = None;
                self.pretty_arguments = serde_json::to_string_pretty(&val).ok();
                self.argument_pairs.clear();
                if let Some(map) = val.as_object() {
                    for (k, v) in map {
                        let display = match v {
                            Value::String(s) => s.clone(),
                            other => other.to_string(),
                        };
                        self.argument_pairs.push((k.clone(), display));
                    }
                }
            }
            Err(err) => {
                self.json_valid = false;
                self.json_error = Some(err.to_string());
                self.pretty_arguments = None;
                self.argument_pairs.clear();
            }
        }
    }
}

/// Citation / grounding source returned by search-enabled models.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LlmCitation {
    pub title: String,
    pub url: Option<String>,
    pub snippet: Option<String>,
}

/// Token-level log probability entry for confidence inspection.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct LlmLogprob {
    pub token: String,
    pub logprob: f64,
    pub prob_pct: f64,
    pub top_alternatives: Vec<(String, f64)>,
}

/// Response-level model metadata extracted from the wire payload.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct LlmResponseMeta {
    pub provider: LlmProvider,
    pub response_id: Option<String>,
    pub model: Option<String>,
    pub finish_reason: Option<String>,
    pub stop_sequence: Option<String>,
    pub service_tier: Option<String>,
    pub system_fingerprint: Option<String>,
    pub safety_summary: Option<String>,
}

/// HTTP response header rate-limit gauge (`x-ratelimit-*`, `anthropic-ratelimit-*`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RateLimitGauge {
    pub kind: RateLimitKind,
    pub header_name: String,
    pub remaining: u64,
    pub limit: Option<u64>,
    pub reset: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RateLimitKind {
    Requests,
    Tokens,
    InputTokens,
    OutputTokens,
}

/// Telemetry extracted from HTTP response headers (rate limits + gateway metadata).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct GatewayTelemetry {
    pub rate_limits: Vec<RateLimitGauge>,
    pub gateway_kv: Vec<(String, String)>,
}

/// Per-block token count distinguishing server-reported exact values from proportional estimates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct TokenCount {
    pub tokens: u64,
    pub exact: bool,
}

/// Normalized token usage breakdown for the Advanced inspector view (no pricing fields).
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct LlmTokenBreakdown {
    pub input_total: Option<u64>,
    pub input_uncached: Option<u64>,
    pub cache_read: Option<u64>,
    pub cache_write: Option<u64>,
    pub cache_hit_rate_pct: Option<f64>,
    pub tool_prompt: Option<u64>,
    pub audio_input: Option<u64>,
    pub output_total: Option<u64>,
    pub audio_output: Option<u64>,
    pub accepted_prediction: Option<u64>,
    pub rejected_prediction: Option<u64>,
    pub total_tokens: Option<u64>,
    pub thinking: Option<TokenCount>,
    pub tool_calls: Vec<TokenCount>,
    pub tool_calls_total: Option<TokenCount>,
    pub answer: Option<TokenCount>,
}

/// Semantic metric kind for the normalized usage ledger table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LedgerMetricKind {
    InputTotal,
    InputUncached,
    CacheRead,
    CacheWrite,
    ToolPrompt,
    AudioInput,
    OutputTotal,
    ThinkingTokens,
    ToolCallsTokens,
    AnswerTokens,
    AudioOutput,
    AcceptedPrediction,
    RejectedPrediction,
}

/// A single row in the normalized usage & provider JSONPath mapping table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsageLedgerRow {
    pub kind: LedgerMetricKind,
    pub value_display: String,
    pub json_path: &'static str,
    pub exact: bool,
}

/// Projected thinking & answer view for a given `parse_think_tags` setting.
#[derive(Debug, Clone)]
pub struct ProjectedLlm<'a> {
    pub thinking: Option<Cow<'a, str>>,
    pub answer: &'a str,
    pub think_from_tag: bool,
    pub breakdown: LlmTokenBreakdown,
}

/// Complete structured analysis of a completed LLM response (SSE/NDJSON or non-streaming JSON).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LlmReport {
    pub text: String,
    pub reasoning: String,
    pub thinking_signature: Option<String>,
    pub redacted_thinking_count: usize,
    pub refusal: String,
    pub tool_calls: Vec<LlmToolCall>,
    pub citations: Vec<LlmCitation>,
    pub logprobs: Vec<LlmLogprob>,
    pub usage: Usage,
    pub meta: LlmResponseMeta,
    pub gateway: GatewayTelemetry,
    pub is_streaming: bool,
    pub event_count: usize,
    pub ttft: Option<Duration>,
    pub first_thinking: Option<Duration>,
    pub first_answer: Option<Duration>,
    pub total_duration: Duration,
}

impl LlmReport {
    /// Builds a finalized [`LlmReport`] from a completed SSE/NDJSON [`LlmStream`].
    pub fn from_stream(
        mut stream: LlmStream,
        headers: &[(String, String)],
        event_count: usize,
        total_duration: Duration,
    ) -> Self {
        for (i, tc) in stream.tool_calls.iter_mut().enumerate() {
            tc.index = i + 1;
            tc.finalize();
        }
        Self {
            text: stream.text,
            reasoning: stream.reasoning,
            thinking_signature: stream.thinking_signature,
            redacted_thinking_count: stream.redacted_thinking_count,
            refusal: stream.refusal,
            tool_calls: stream.tool_calls,
            citations: stream.citations,
            logprobs: stream.logprobs,
            usage: stream.usage,
            meta: stream.meta,
            gateway: extract_gateway_telemetry(headers),
            is_streaming: true,
            event_count,
            ttft: None,
            first_thinking: None,
            first_answer: None,
            total_duration,
        }
    }

    /// Merges live streaming timestamps (TTFT, first thinking, first answer) captured in flight.
    pub fn with_live_timings(
        mut self,
        ttft: Option<Duration>,
        first_thinking: Option<Duration>,
        first_answer: Option<Duration>,
    ) -> Self {
        self.ttft = ttft;
        self.first_thinking = first_thinking;
        self.first_answer = first_answer;
        self
    }

    /// Returns `true` when any recognized LLM content, tool call, refusal, or usage was extracted.
    pub fn has_any_llm_data(&self) -> bool {
        !self.text.is_empty()
            || !self.reasoning.is_empty()
            || self.redacted_thinking_count > 0
            || !self.refusal.is_empty()
            || !self.tool_calls.is_empty()
            || !self.citations.is_empty()
            || !self.usage.is_empty()
            || self.meta.model.is_some()
            || self.meta.finish_reason.is_some()
    }

    /// Elapsed thinking window when both thinking arrival and answer arrival (or completion) are known.
    pub fn thinking_duration(&self) -> Option<Duration> {
        let start = self.first_thinking?;
        let end = self.first_answer.unwrap_or(self.total_duration);
        end.checked_sub(start).filter(|d| !d.is_zero())
    }

    /// Output throughput in tokens/s using normalized output tokens over the generation window.
    pub fn tokens_per_s(&self) -> Option<f64> {
        let tokens = self.usage.normalized_output_total()?;
        let generating = self
            .ttft
            .and_then(|t| self.total_duration.checked_sub(t))
            .filter(|d| !d.is_zero())
            .unwrap_or(self.total_duration);
        let secs = generating.as_secs_f64();
        (secs > 0.0).then_some(tokens as f64 / secs)
    }

    /// Average milliseconds per output token.
    pub fn ms_per_token(&self) -> Option<f64> {
        let tps = self.tokens_per_s()?;
        (tps > 0.0).then_some(1000.0 / tps)
    }

    /// Returns `true` if generation stopped due to token limit truncation.
    pub fn is_truncated_finish(&self) -> bool {
        self.meta.finish_reason.as_deref().is_some_and(|r| {
            matches!(
                r.to_ascii_lowercase().as_str(),
                "length" | "max_tokens" | "incomplete"
            )
        })
    }

    /// Returns `true` if the model refused or was blocked by safety/content filtering.
    pub fn is_filtered_or_refused(&self) -> bool {
        !self.refusal.is_empty()
            || self.meta.finish_reason.as_deref().is_some_and(|r| {
                matches!(
                    r.to_ascii_lowercase().as_str(),
                    "content_filter" | "safety" | "recitation" | "refusal"
                )
            })
    }

    /// Returns `true` when any tool call has invalid/truncated JSON arguments.
    pub fn has_invalid_tool_json(&self) -> bool {
        self.tool_calls.iter().any(|tc| !tc.json_valid)
    }

    /// Returns `true` when the response has an actionable diagnostic warning.
    pub fn has_warning(&self) -> bool {
        self.is_truncated_finish() || self.is_filtered_or_refused() || self.has_invalid_tool_json()
    }

    /// Projects thinking text, clean answer text, and per-block token breakdown for `parse_think_tags`.
    pub fn project(&self, parse_think_tags: bool) -> ProjectedLlm<'_> {
        let (thinking, answer, think_from_tag) = if !self.reasoning.is_empty() {
            (
                Some(Cow::Borrowed(self.reasoning.as_str())),
                self.text.as_str(),
                false,
            )
        } else if parse_think_tags {
            match split_think_tags(&self.text) {
                (Some(think), rest) => (Some(Cow::Borrowed(think)), rest, true),
                (None, rest) => (None, rest, false),
            }
        } else {
            (None, self.text.as_str(), false)
        };

        let breakdown = compute_token_breakdown(
            &self.usage,
            thinking.as_deref(),
            &self.tool_calls,
            answer,
            &self.refusal,
        );

        ProjectedLlm {
            thinking,
            answer,
            think_from_tag,
            breakdown,
        }
    }

    /// Builds a normalized JSON summary for the "Copy usage summary (JSON)" action.
    pub fn summary_json(&self, parse_think_tags: bool) -> String {
        let proj = self.project(parse_think_tags);
        #[derive(Serialize)]
        struct Summary<'a> {
            provider: &'static str,
            model: Option<&'a str>,
            response_id: Option<&'a str>,
            finish_reason: Option<&'a str>,
            duration_ms: u64,
            ttft_ms: Option<u64>,
            first_answer_ms: Option<u64>,
            thinking_ms: Option<u64>,
            tokens_per_s: Option<f64>,
            usage: &'a LlmTokenBreakdown,
        }
        let payload = Summary {
            provider: self.meta.provider.label(),
            model: self.meta.model.as_deref(),
            response_id: self.meta.response_id.as_deref(),
            finish_reason: self.meta.finish_reason.as_deref(),
            duration_ms: self.total_duration.as_millis() as u64,
            ttft_ms: self.ttft.map(|d| d.as_millis() as u64),
            first_answer_ms: self.first_answer.map(|d| d.as_millis() as u64),
            thinking_ms: self.thinking_duration().map(|d| d.as_millis() as u64),
            tokens_per_s: self.tokens_per_s().map(|v| (v * 10.0).round() / 10.0),
            usage: &proj.breakdown,
        };
        serde_json::to_string_pretty(&payload).unwrap_or_default()
    }

    /// Builds the normalized usage & provider JSONPath table rows (zero pricing fields).
    pub fn ledger_rows(&self, b: &LlmTokenBreakdown) -> Vec<UsageLedgerRow> {
        let p = self.meta.provider;
        let mut rows = Vec::new();
        if let Some(n) = b.input_total {
            let path = match p {
                LlmProvider::Anthropic => "$.usage.(input_tokens + cache_read + cache_creation)",
                LlmProvider::OpenAiResponses => "$.usage.input_tokens",
                LlmProvider::Gemini => "$.usageMetadata.promptTokenCount",
                LlmProvider::GeminiInteractions => "$.usage.total_input_tokens",
                LlmProvider::Ollama => "$.prompt_eval_count",
                _ => "$.usage.prompt_tokens",
            };
            rows.push(UsageLedgerRow {
                kind: LedgerMetricKind::InputTotal,
                value_display: format_u64(n),
                json_path: path,
                exact: true,
            });
        }
        if let Some(n) = b.input_uncached {
            let path = match p {
                LlmProvider::Anthropic => "$.usage.input_tokens",
                LlmProvider::OpenAiChat if self.usage.cache_miss_tokens.is_some() => {
                    "$.usage.prompt_cache_miss_tokens"
                }
                LlmProvider::OpenAiResponses => "$.usage.input_tokens",
                LlmProvider::Gemini => "$.usageMetadata.promptTokenCount",
                _ => "$.usage.prompt_tokens",
            };
            rows.push(UsageLedgerRow {
                kind: LedgerMetricKind::InputUncached,
                value_display: format_u64(n),
                json_path: path,
                exact: true,
            });
        }
        if let Some(n) = b.cache_read {
            let path = match p {
                LlmProvider::Anthropic => "$.usage.cache_read_input_tokens",
                LlmProvider::OpenAiResponses => "$.usage.input_tokens_details.cached_tokens",
                LlmProvider::Gemini => "$.usageMetadata.cachedContentTokenCount",
                LlmProvider::OpenAiChat if self.usage.cache_miss_tokens.is_some() => {
                    "$.usage.prompt_cache_hit_tokens"
                }
                _ => "$.usage.prompt_tokens_details.cached_tokens",
            };
            let display = match b.cache_hit_rate_pct {
                Some(pct) => format!("{} ({pct:.1}%)", format_u64(n)),
                None => format_u64(n),
            };
            rows.push(UsageLedgerRow {
                kind: LedgerMetricKind::CacheRead,
                value_display: display,
                json_path: path,
                exact: true,
            });
        }
        if let Some(n) = b.cache_write {
            rows.push(UsageLedgerRow {
                kind: LedgerMetricKind::CacheWrite,
                value_display: format_u64(n),
                json_path: "$.usage.cache_creation_input_tokens",
                exact: true,
            });
        }
        if let Some(n) = b.tool_prompt {
            rows.push(UsageLedgerRow {
                kind: LedgerMetricKind::ToolPrompt,
                value_display: format_u64(n),
                json_path: "$.usageMetadata.toolUsePromptTokenCount",
                exact: true,
            });
        }
        if let Some(n) = b.audio_input {
            let path = match p {
                LlmProvider::OpenAiResponses => "$.usage.input_tokens_details.audio_tokens",
                _ => "$.usage.prompt_tokens_details.audio_tokens",
            };
            rows.push(UsageLedgerRow {
                kind: LedgerMetricKind::AudioInput,
                value_display: format_u64(n),
                json_path: path,
                exact: true,
            });
        }
        if let Some(n) = b.output_total {
            let path = match p {
                LlmProvider::Anthropic | LlmProvider::OpenAiResponses => "$.usage.output_tokens",
                LlmProvider::Gemini => "$.usageMetadata.candidatesTokenCount",
                LlmProvider::GeminiInteractions => "$.usage.total_output_tokens",
                LlmProvider::Ollama => "$.eval_count",
                _ => "$.usage.completion_tokens",
            };
            rows.push(UsageLedgerRow {
                kind: LedgerMetricKind::OutputTotal,
                value_display: format_u64(n),
                json_path: path,
                exact: true,
            });
        }
        if let Some(tc) = b.thinking {
            let path = match p {
                LlmProvider::OpenAiResponses => "$.usage.output_tokens_details.reasoning_tokens",
                LlmProvider::Gemini => "$.usageMetadata.thoughtsTokenCount",
                LlmProvider::GeminiInteractions => "$.usage.total_thought_tokens",
                LlmProvider::Anthropic if tc.exact => {
                    "$.usage.output_tokens_details.thinking_tokens"
                }
                LlmProvider::Anthropic => "$.content[?(@.type=='thinking')]",
                _ => "$.usage.completion_tokens_details.reasoning_tokens",
            };
            rows.push(UsageLedgerRow {
                kind: LedgerMetricKind::ThinkingTokens,
                value_display: format_token_count(tc, b.output_total),
                json_path: path,
                exact: tc.exact,
            });
        }
        if let Some(tc) = b.tool_calls_total {
            let path = match p {
                LlmProvider::Anthropic => "$.content[?(@.type=='tool_use')]",
                LlmProvider::OpenAiResponses => "$.output[?(@.type=='function_call')]",
                LlmProvider::Gemini => "$.candidates[0].content.parts[*].functionCall",
                _ => "$.choices[0].message.tool_calls",
            };
            rows.push(UsageLedgerRow {
                kind: LedgerMetricKind::ToolCallsTokens,
                value_display: format_token_count(tc, b.output_total),
                json_path: path,
                exact: tc.exact,
            });
        }
        if let Some(tc) = b.answer {
            let path = match p {
                LlmProvider::Anthropic => "$.content[?(@.type=='text')]",
                LlmProvider::OpenAiResponses => "$.output[?(@.type=='message')]",
                LlmProvider::Gemini => "$.candidates[0].content.parts[*].text",
                LlmProvider::Ollama => "$.message.content",
                _ => "$.choices[0].message.content",
            };
            rows.push(UsageLedgerRow {
                kind: LedgerMetricKind::AnswerTokens,
                value_display: format_token_count(tc, b.output_total),
                json_path: path,
                exact: tc.exact,
            });
        }
        if let Some(n) = b.audio_output {
            let path = match p {
                LlmProvider::OpenAiResponses => "$.usage.output_tokens_details.audio_tokens",
                _ => "$.usage.completion_tokens_details.audio_tokens",
            };
            rows.push(UsageLedgerRow {
                kind: LedgerMetricKind::AudioOutput,
                value_display: format_u64(n),
                json_path: path,
                exact: true,
            });
        }
        if let Some(n) = b.accepted_prediction {
            rows.push(UsageLedgerRow {
                kind: LedgerMetricKind::AcceptedPrediction,
                value_display: format_u64(n),
                json_path: "$.usage.completion_tokens_details.accepted_prediction_tokens",
                exact: true,
            });
        }
        if let Some(n) = b.rejected_prediction {
            rows.push(UsageLedgerRow {
                kind: LedgerMetricKind::RejectedPrediction,
                value_display: format_u64(n),
                json_path: "$.usage.completion_tokens_details.rejected_prediction_tokens",
                exact: true,
            });
        }
        rows
    }
}

/// Formats an integer with ASCII thousands separators (e.g. `2,840`).
pub fn format_u64(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, ch) in s.bytes().rev().enumerate() {
        if i > 0 && i % 3 == 0 {
            out.push(',');
        }
        out.push(ch as char);
    }
    out.chars().rev().collect()
}

fn format_token_count(tc: TokenCount, total_output: Option<u64>) -> String {
    let prefix = if tc.exact { "" } else { "~" };
    match total_output.filter(|&tot| tot > 0) {
        Some(tot) => {
            let pct = (tc.tokens as f64 * 100.0 / tot as f64).min(100.0);
            format!("{prefix}{} ({pct:.1}%)", format_u64(tc.tokens))
        }
        None => format!("{prefix}{}", format_u64(tc.tokens)),
    }
}

/// Splits a leading `<think>...</think>` block from `text` (case-insensitive tag match).
///
/// Handles both complete `<think>...</think>answer` payloads and in-progress streaming payloads
/// where `<think>...` has not yet closed (returning `(Some(thinking_so_far), "")`).
pub fn split_think_tags(text: &str) -> (Option<&str>, &str) {
    let trimmed = text.trim_start();
    let open = "<think>";
    if trimmed.len() < open.len() || !trimmed[..open.len()].eq_ignore_ascii_case(open) {
        return (None, text);
    }
    let after_open = &trimmed[open.len()..];
    let close = "</think>";
    if let Some(close_pos) = find_ascii_case_insensitive(after_open, close) {
        let think = after_open[..close_pos].trim();
        let rest = after_open[close_pos + close.len()..].trim_start_matches(['\r', '\n']);
        let think_opt = (!think.is_empty()).then_some(think);
        (think_opt, rest)
    } else {
        let think = after_open.trim_start_matches(['\r', '\n']);
        let think_opt = (!think.is_empty()).then_some(think);
        (think_opt, "")
    }
}

fn find_ascii_case_insensitive(haystack: &str, needle: &str) -> Option<usize> {
    let hb = haystack.as_bytes();
    let nb = needle.as_bytes();
    if nb.is_empty() || nb.len() > hb.len() {
        return None;
    }
    hb.windows(nb.len())
        .position(|w| w.eq_ignore_ascii_case(nb))
}

/// Language-aware token weight heuristic used solely when a provider does not split output tokens
/// per content block. ASCII runs count ~1 token per 4 bytes; non-ASCII (CJK, emoji) count ~2 tokens
/// per 3 characters.
pub fn estimate_token_weight(text: &str) -> u64 {
    if text.is_empty() {
        return 0;
    }
    let mut ascii_bytes = 0u64;
    let mut non_ascii_chars = 0u64;
    for ch in text.chars() {
        if ch.is_ascii() {
            ascii_bytes += 1;
        } else {
            non_ascii_chars += 1;
        }
    }
    let est = ascii_bytes.div_ceil(4) + (non_ascii_chars * 2).div_ceil(3);
    est.max(1)
}

fn compute_token_breakdown(
    usage: &Usage,
    thinking_text: Option<&str>,
    tool_calls: &[LlmToolCall],
    answer_text: &str,
    refusal_text: &str,
) -> LlmTokenBreakdown {
    let input_total = usage.normalized_input_total();
    let input_uncached = usage.normalized_uncached_input();
    let output_total = usage.normalized_output_total();
    let total_tokens = usage
        .total_tokens
        .or_else(|| match (input_total, output_total) {
            (Some(i), Some(o)) => Some(i.saturating_add(o)),
            _ => None,
        });

    let mut out = LlmTokenBreakdown {
        input_total,
        input_uncached,
        cache_read: usage.cache_read_tokens,
        cache_write: usage.cache_write_tokens,
        cache_hit_rate_pct: usage.cache_hit_rate_pct(),
        tool_prompt: usage.tool_prompt_tokens,
        audio_input: usage.audio_input_tokens,
        output_total,
        audio_output: usage.audio_output_tokens,
        accepted_prediction: usage.accepted_prediction_tokens,
        rejected_prediction: usage.rejected_prediction_tokens,
        total_tokens,
        thinking: None,
        tool_calls: Vec::new(),
        tool_calls_total: None,
        answer: None,
    };

    let has_thinking = thinking_text.is_some_and(|s| !s.is_empty());
    let has_answer = !answer_text.is_empty() || !refusal_text.is_empty();

    // 1. Exact thinking tokens if reported by the provider.
    let exact_thinking = usage.reasoning_tokens.filter(|&n| n > 0 || has_thinking);
    if let Some(n) = exact_thinking {
        out.thinking = Some(TokenCount {
            tokens: n,
            exact: true,
        });
    }

    // 2. Collect non-exact output slots that need allocation.
    #[derive(Clone, Copy)]
    enum Slot {
        Thinking,
        Tool(usize),
        Answer,
    }
    let mut slots: Vec<(Slot, u64)> = Vec::new();
    if out.thinking.is_none() && has_thinking {
        let w = estimate_token_weight(thinking_text.unwrap_or_default());
        slots.push((Slot::Thinking, w));
    }
    for (idx, tc) in tool_calls.iter().enumerate() {
        let w = estimate_token_weight(&tc.name) + estimate_token_weight(&tc.raw_arguments);
        slots.push((Slot::Tool(idx), w.max(1)));
    }
    if has_answer {
        let w = estimate_token_weight(answer_text) + estimate_token_weight(refusal_text);
        slots.push((Slot::Answer, w.max(1)));
    }

    let mut tool_counts: Vec<Option<TokenCount>> = vec![None; tool_calls.len()];

    if let Some(total_out) = output_total {
        let remaining = total_out.saturating_sub(exact_thinking.unwrap_or(0));
        if slots.len() == 1 {
            let (slot, _) = slots[0];
            // Single remaining block receives the exact remaining server output count.
            let tc = TokenCount {
                tokens: remaining,
                exact: true,
            };
            match slot {
                Slot::Thinking => out.thinking = Some(tc),
                Slot::Tool(i) => tool_counts[i] = Some(tc),
                Slot::Answer => out.answer = Some(tc),
            }
        } else if !slots.is_empty() {
            let distributed = distribute_largest_remainder(remaining, &slots);
            for ((slot, _), count) in slots.iter().zip(distributed) {
                let tc = TokenCount {
                    tokens: count,
                    exact: false,
                };
                match *slot {
                    Slot::Thinking => out.thinking = Some(tc),
                    Slot::Tool(i) => tool_counts[i] = Some(tc),
                    Slot::Answer => out.answer = Some(tc),
                }
            }
        }
    } else {
        // Server omitted `usage`: show pure heuristic estimates for every non-empty block.
        for (slot, w) in slots {
            let tc = TokenCount {
                tokens: w,
                exact: false,
            };
            match slot {
                Slot::Thinking => out.thinking = Some(tc),
                Slot::Tool(i) => tool_counts[i] = Some(tc),
                Slot::Answer => out.answer = Some(tc),
            }
        }
    }

    if !tool_calls.is_empty() {
        let mut sum = 0u64;
        let mut all_exact = true;
        for c in tool_counts {
            let tc = c.unwrap_or(TokenCount {
                tokens: 0,
                exact: false,
            });
            sum = sum.saturating_add(tc.tokens);
            all_exact &= tc.exact;
            out.tool_calls.push(tc);
        }
        out.tool_calls_total = Some(TokenCount {
            tokens: sum,
            exact: all_exact,
        });
    }

    out
}

fn distribute_largest_remainder<T>(total: u64, slots: &[(T, u64)]) -> Vec<u64> {
    let weight_sum: u64 = slots.iter().map(|(_, w)| *w).sum();
    if weight_sum == 0 || total == 0 {
        return vec![0; slots.len()];
    }
    let mut base = Vec::with_capacity(slots.len());
    let mut remainders = Vec::with_capacity(slots.len());
    let mut assigned = 0u64;
    for (idx, (_, w)) in slots.iter().enumerate() {
        let num = (*w as u128) * (total as u128);
        let q = (num / (weight_sum as u128)) as u64;
        let r = (num % (weight_sum as u128)) as u64;
        base.push(q);
        remainders.push((idx, r));
        assigned += q;
    }
    let mut leftover = total.saturating_sub(assigned);
    remainders.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    for (idx, _) in remainders {
        if leftover == 0 {
            break;
        }
        base[idx] += 1;
        leftover -= 1;
    }
    base
}

/// Extracts rate-limit gauges and gateway diagnostics from HTTP response headers.
pub fn extract_gateway_telemetry(headers: &[(String, String)]) -> GatewayTelemetry {
    let mut map: BTreeMap<String, String> = BTreeMap::new();
    for (k, v) in headers {
        map.entry(k.to_ascii_lowercase())
            .or_insert_with(|| v.trim().to_string());
    }

    let parse_u64 = |key: &str| map.get(key).and_then(|v| v.parse::<u64>().ok());
    let mut rate_limits = Vec::new();

    // OpenAI / OpenAI-compatible headers
    if let Some(rem) = parse_u64("x-ratelimit-remaining-requests") {
        rate_limits.push(RateLimitGauge {
            kind: RateLimitKind::Requests,
            header_name: "x-ratelimit-remaining-requests".into(),
            remaining: rem,
            limit: parse_u64("x-ratelimit-limit-requests"),
            reset: map.get("x-ratelimit-reset-requests").cloned(),
        });
    }
    if let Some(rem) = parse_u64("x-ratelimit-remaining-tokens") {
        rate_limits.push(RateLimitGauge {
            kind: RateLimitKind::Tokens,
            header_name: "x-ratelimit-remaining-tokens".into(),
            remaining: rem,
            limit: parse_u64("x-ratelimit-limit-tokens"),
            reset: map.get("x-ratelimit-reset-tokens").cloned(),
        });
    }

    // Anthropic headers
    if let Some(rem) = parse_u64("anthropic-ratelimit-requests-remaining") {
        rate_limits.push(RateLimitGauge {
            kind: RateLimitKind::Requests,
            header_name: "anthropic-ratelimit-requests-remaining".into(),
            remaining: rem,
            limit: parse_u64("anthropic-ratelimit-requests-limit"),
            reset: map.get("anthropic-ratelimit-requests-reset").cloned(),
        });
    }
    if let Some(rem) = parse_u64("anthropic-ratelimit-input-tokens-remaining") {
        rate_limits.push(RateLimitGauge {
            kind: RateLimitKind::InputTokens,
            header_name: "anthropic-ratelimit-input-tokens-remaining".into(),
            remaining: rem,
            limit: parse_u64("anthropic-ratelimit-input-tokens-limit"),
            reset: map.get("anthropic-ratelimit-input-tokens-reset").cloned(),
        });
    }
    if let Some(rem) = parse_u64("anthropic-ratelimit-output-tokens-remaining") {
        rate_limits.push(RateLimitGauge {
            kind: RateLimitKind::OutputTokens,
            header_name: "anthropic-ratelimit-output-tokens-remaining".into(),
            remaining: rem,
            limit: parse_u64("anthropic-ratelimit-output-tokens-limit"),
            reset: map.get("anthropic-ratelimit-output-tokens-reset").cloned(),
        });
    }
    if let Some(rem) = parse_u64("anthropic-ratelimit-tokens-remaining") {
        rate_limits.push(RateLimitGauge {
            kind: RateLimitKind::Tokens,
            header_name: "anthropic-ratelimit-tokens-remaining".into(),
            remaining: rem,
            limit: parse_u64("anthropic-ratelimit-tokens-limit"),
            reset: map.get("anthropic-ratelimit-tokens-reset").cloned(),
        });
    }

    let mut gateway_kv = Vec::new();
    for key in [
        "x-request-id",
        "request-id",
        "x-ds-request-id",
        "x-ds-trace-id",
        "openai-processing-ms",
        "x-envoy-upstream-service-time",
        "openai-organization",
        "anthropic-version",
        "cf-ray",
        "retry-after",
    ] {
        if let Some(val) = map.get(key)
            && !val.is_empty()
        {
            gateway_kv.push((key.to_string(), val.clone()));
        }
    }

    GatewayTelemetry {
        rate_limits,
        gateway_kv,
    }
}

/// Strictly inspects a non-streaming `application/json` response body and returns an [`LlmReport`]
/// only when the payload unambiguously matches a supported LLM provider schema.
pub fn inspect_json_response(
    bytes: &[u8],
    headers: &[(String, String)],
    total_duration: Duration,
) -> Option<LlmReport> {
    let trimmed = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
    let root: Value = serde_json::from_slice(trimmed).ok()?;
    let provider = detect_json_llm_provider(&root)?;

    let mut report = LlmReport {
        meta: LlmResponseMeta {
            provider,
            ..Default::default()
        },
        gateway: extract_gateway_telemetry(headers),
        is_streaming: false,
        total_duration,
        ..Default::default()
    };

    if let Some(arr) = root.as_array() {
        for item in arr {
            if item.is_object() {
                apply_json_value(item, &mut report);
            }
        }
    } else {
        apply_json_value(&root, &mut report);
    }

    for (i, tc) in report.tool_calls.iter_mut().enumerate() {
        tc.index = i + 1;
        tc.finalize();
    }

    report.has_any_llm_data().then_some(report)
}

/// High-precision provider schema detection for non-streaming JSON so ordinary REST JSON payloads
/// are never misclassified as LLM responses.
fn detect_json_llm_provider(root: &Value) -> Option<LlmProvider> {
    if let Some(arr) = root.as_array() {
        // Gemini `streamGenerateContent` without `?alt=sse` returns a JSON array of candidate chunks.
        let first = arr.first()?;
        if first.get("candidates").and_then(Value::as_array).is_some()
            && first["candidates"][0]["content"]["parts"].is_array()
        {
            return Some(LlmProvider::Gemini);
        }
        return None;
    }
    let obj = root.as_object()?;

    // 1. OpenAI Chat Completions & compatible providers (DeepSeek, Qwen, OpenRouter, vLLM)
    if obj.get("object").and_then(Value::as_str) == Some("chat.completion") {
        return Some(LlmProvider::OpenAiChat);
    }
    if let Some(choices) = obj.get("choices").and_then(Value::as_array)
        && let Some(msg) = choices
            .first()
            .and_then(|c| c.get("message"))
            .and_then(Value::as_object)
        && (msg.get("role").and_then(Value::as_str) == Some("assistant")
            || msg.contains_key("tool_calls")
            || msg.contains_key("reasoning_content"))
        && (obj.contains_key("model") || obj.contains_key("usage"))
    {
        return Some(LlmProvider::OpenAiChat);
    }

    // 2. OpenAI Responses API
    if obj.get("object").and_then(Value::as_str) == Some("response")
        && (obj.contains_key("output") || obj.contains_key("usage"))
    {
        return Some(LlmProvider::OpenAiResponses);
    }

    // 3. Anthropic Messages API
    if obj.get("type").and_then(Value::as_str) == Some("message")
        && obj.get("role").and_then(Value::as_str) == Some("assistant")
        && obj.get("content").and_then(Value::as_array).is_some()
    {
        return Some(LlmProvider::Anthropic);
    }

    // 4. Google Gemini `generateContent`
    if let Some(cands) = obj.get("candidates").and_then(Value::as_array)
        && cands
            .first()
            .and_then(|c| c.get("content"))
            .and_then(|c| c.get("parts"))
            .and_then(Value::as_array)
            .is_some()
    {
        return Some(LlmProvider::Gemini);
    }
    if obj
        .get("usageMetadata")
        .and_then(|u| u.get("promptTokenCount"))
        .and_then(Value::as_u64)
        .is_some()
    {
        return Some(LlmProvider::Gemini);
    }

    // 5. Google Gemini Interactions API
    if obj.get("object").and_then(Value::as_str) == Some("interaction")
        || (obj
            .get("steps")
            .and_then(Value::as_array)
            .is_some_and(|steps| {
                steps.iter().any(|s| {
                    matches!(
                        s.get("type").and_then(Value::as_str),
                        Some("model_output" | "thought")
                    )
                })
            })
            && (obj.contains_key("usage") || obj.contains_key("model")))
    {
        return Some(LlmProvider::GeminiInteractions);
    }

    // 6. Ollama `/api/chat` and `/api/generate`
    if obj.get("model").and_then(Value::as_str).is_some()
        && obj.get("done").and_then(Value::as_bool).is_some()
        && (obj
            .get("message")
            .and_then(|m| m.get("role"))
            .and_then(Value::as_str)
            == Some("assistant")
            || obj.get("response").and_then(Value::as_str).is_some())
    {
        return Some(LlmProvider::Ollama);
    }

    None
}

fn apply_json_value(v: &Value, report: &mut LlmReport) {
    // Common top-level metadata
    if let Some(id) = v.get("id").and_then(Value::as_str) {
        report.meta.response_id = Some(id.to_string());
    }
    if let Some(model) = v
        .get("model")
        .and_then(Value::as_str)
        .or_else(|| v.get("modelVersion").and_then(Value::as_str))
    {
        report.meta.model = Some(model.to_string());
    }
    if let Some(tier) = v
        .get("service_tier")
        .or_else(|| v.get("usage").and_then(|u| u.get("service_tier")))
        .and_then(Value::as_str)
    {
        report.meta.service_tier = Some(tier.to_string());
    }
    if let Some(fp) = v.get("system_fingerprint").and_then(Value::as_str) {
        report.meta.system_fingerprint = Some(fp.to_string());
    }
    if let Some(stop_seq) = v.get("stop_sequence").and_then(Value::as_str) {
        report.meta.stop_sequence = Some(stop_seq.to_string());
    }
    if let Some(reason) = v
        .get("stop_reason")
        .and_then(Value::as_str)
        .or_else(|| v.get("done_reason").and_then(Value::as_str))
        .or_else(|| v.get("status").and_then(Value::as_str))
    {
        report.meta.finish_reason = Some(reason.to_string());
    }

    // OpenAI Chat Completions
    if let Some(choice) = v
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|a| a.first())
    {
        if let Some(r) = choice.get("finish_reason").and_then(Value::as_str) {
            report.meta.finish_reason = Some(r.to_string());
        }
        if let Some(msg) = choice.get("message").and_then(Value::as_object) {
            if let Some(s) = msg.get("content").and_then(Value::as_str) {
                report.text.push_str(s);
            }
            if let Some(r) = msg
                .get("reasoning_content")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    msg.get("reasoning")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                })
            {
                report.reasoning.push_str(r);
            }
            if let Some(refusal) = msg.get("refusal").and_then(Value::as_str) {
                report.refusal.push_str(refusal);
            }
            if let Some(calls) = msg.get("tool_calls").and_then(Value::as_array) {
                for call in calls {
                    let call_id = call
                        .get("id")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    let kind_str = call
                        .get("type")
                        .and_then(Value::as_str)
                        .unwrap_or("function");
                    let (name, raw_args) = if let Some(f) = call.get("function") {
                        (
                            f.get("name")
                                .and_then(Value::as_str)
                                .unwrap_or_default()
                                .to_string(),
                            json_field_to_raw(f.get("arguments")),
                        )
                    } else if let Some(c) = call.get("custom") {
                        (
                            c.get("name")
                                .and_then(Value::as_str)
                                .unwrap_or_default()
                                .to_string(),
                            json_field_to_raw(c.get("input")),
                        )
                    } else {
                        (String::new(), String::new())
                    };
                    report.tool_calls.push(LlmToolCall {
                        index: 0,
                        stream_index: None,
                        call_id,
                        kind: if kind_str == "custom" {
                            ToolCallKind::Custom
                        } else {
                            ToolCallKind::Function
                        },
                        name,
                        raw_arguments: raw_args,
                        pretty_arguments: None,
                        argument_pairs: Vec::new(),
                        json_valid: true,
                        json_error: None,
                        server_result: None,
                    });
                }
            }
            if let Some(anns) = msg.get("annotations").and_then(Value::as_array) {
                extract_openai_annotations(anns, &mut report.citations);
            }
        }
        if let Some(lp) = choice
            .get("logprobs")
            .and_then(|l| l.get("content"))
            .and_then(Value::as_array)
        {
            extract_openai_logprobs(lp, &mut report.logprobs);
        }
    }

    // Anthropic Messages `content[]`
    if let Some(blocks) = v.get("content").and_then(Value::as_array) {
        for block in blocks {
            match block.get("type").and_then(Value::as_str) {
                Some("text") => {
                    if let Some(t) = block.get("text").and_then(Value::as_str) {
                        report.text.push_str(t);
                    }
                    if let Some(cites) = block.get("citations").and_then(Value::as_array) {
                        extract_anthropic_citations(cites, &mut report.citations);
                    }
                }
                Some("thinking") => {
                    if let Some(t) = block.get("thinking").and_then(Value::as_str) {
                        report.reasoning.push_str(t);
                    }
                    if let Some(sig) = block.get("signature").and_then(Value::as_str)
                        && !sig.is_empty()
                    {
                        report.thinking_signature = Some(sig.to_string());
                    }
                }
                Some("redacted_thinking") => {
                    report.redacted_thinking_count += 1;
                }
                Some(kind @ ("tool_use" | "server_tool_use" | "mcp_tool_use")) => {
                    let call_id = block
                        .get("id")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    let name = block
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    let raw_arguments = json_field_to_raw(block.get("input"));
                    report.tool_calls.push(LlmToolCall {
                        index: 0,
                        stream_index: None,
                        call_id,
                        kind: if kind == "tool_use" {
                            ToolCallKind::Function
                        } else {
                            ToolCallKind::ServerTool {
                                category: kind.to_string(),
                            }
                        },
                        name,
                        raw_arguments,
                        pretty_arguments: None,
                        argument_pairs: Vec::new(),
                        json_valid: true,
                        json_error: None,
                        server_result: None,
                    });
                }
                Some(res_kind) if res_kind.ends_with("_tool_result") => {
                    if let Some(tool_id) = block.get("tool_use_id").and_then(Value::as_str)
                        && let Some(tc) =
                            report.tool_calls.iter_mut().find(|c| c.call_id == tool_id)
                    {
                        tc.server_result = Some(summarize_json_value(block.get("content")));
                    }
                }
                _ => {}
            }
        }
    }

    // OpenAI Responses `output[]`
    if let Some(items) = v.get("output").and_then(Value::as_array) {
        for item in items {
            let item_type = item.get("type").and_then(Value::as_str).unwrap_or_default();
            match item_type {
                "message" => {
                    for block in item
                        .get("content")
                        .and_then(Value::as_array)
                        .into_iter()
                        .flatten()
                    {
                        match block.get("type").and_then(Value::as_str) {
                            Some("output_text") => {
                                if let Some(t) = block.get("text").and_then(Value::as_str) {
                                    report.text.push_str(t);
                                }
                                if let Some(anns) =
                                    block.get("annotations").and_then(Value::as_array)
                                {
                                    extract_openai_annotations(anns, &mut report.citations);
                                }
                                if let Some(lp) = block.get("logprobs").and_then(Value::as_array) {
                                    extract_openai_logprobs(lp, &mut report.logprobs);
                                }
                            }
                            Some("refusal") => {
                                if let Some(r) = block.get("refusal").and_then(Value::as_str) {
                                    report.refusal.push_str(r);
                                }
                            }
                            Some("reasoning_text") => {
                                if let Some(t) = block.get("text").and_then(Value::as_str) {
                                    report.reasoning.push_str(t);
                                }
                            }
                            _ => {}
                        }
                    }
                }
                "reasoning" => {
                    for block in item
                        .get("summary")
                        .and_then(Value::as_array)
                        .into_iter()
                        .flatten()
                    {
                        if block.get("type").and_then(Value::as_str) == Some("summary_text")
                            && let Some(t) = block.get("text").and_then(Value::as_str)
                        {
                            report.reasoning.push_str(t);
                        }
                    }
                    for block in item
                        .get("content")
                        .and_then(Value::as_array)
                        .into_iter()
                        .flatten()
                    {
                        if block.get("type").and_then(Value::as_str) == Some("reasoning_text")
                            && let Some(t) = block.get("text").and_then(Value::as_str)
                        {
                            report.reasoning.push_str(t);
                        }
                    }
                }
                "function_call" | "custom_tool_call" => {
                    let call_id = item
                        .get("call_id")
                        .or_else(|| item.get("id"))
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    let name = item
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    let raw_arguments =
                        json_field_to_raw(item.get("arguments").or_else(|| item.get("input")));
                    report.tool_calls.push(LlmToolCall {
                        index: 0,
                        stream_index: None,
                        call_id,
                        kind: if item_type == "custom_tool_call" {
                            ToolCallKind::Custom
                        } else {
                            ToolCallKind::Function
                        },
                        name,
                        raw_arguments,
                        pretty_arguments: None,
                        argument_pairs: Vec::new(),
                        json_valid: true,
                        json_error: None,
                        server_result: None,
                    });
                }
                "web_search_call"
                | "file_search_call"
                | "code_interpreter_call"
                | "mcp_call"
                | "image_generation_call" => {
                    let call_id = item
                        .get("id")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    let name = item
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or(item_type.strip_suffix("_call").unwrap_or(item_type))
                        .to_string();
                    let raw_arguments = json_field_to_raw(
                        item.get("action")
                            .or_else(|| item.get("arguments"))
                            .or_else(|| item.get("code"))
                            .or_else(|| item.get("queries")),
                    );
                    let server_result = item
                        .get("status")
                        .and_then(Value::as_str)
                        .map(|st| format!("status: {st}"));
                    report.tool_calls.push(LlmToolCall {
                        index: 0,
                        stream_index: None,
                        call_id,
                        kind: ToolCallKind::ServerTool {
                            category: item_type.to_string(),
                        },
                        name,
                        raw_arguments,
                        pretty_arguments: None,
                        argument_pairs: Vec::new(),
                        json_valid: true,
                        json_error: None,
                        server_result,
                    });
                }
                _ => {}
            }
        }
    }

    // Google Gemini `candidates[0]`
    if let Some(cand) = v
        .get("candidates")
        .and_then(Value::as_array)
        .and_then(|a| a.first())
    {
        if let Some(r) = cand.get("finishReason").and_then(Value::as_str) {
            report.meta.finish_reason = Some(r.to_string());
        }
        for part in cand["content"]["parts"].as_array().into_iter().flatten() {
            if let Some(t) = part.get("text").and_then(Value::as_str) {
                if part.get("thought").and_then(Value::as_bool) == Some(true) {
                    report.reasoning.push_str(t);
                } else {
                    report.text.push_str(t);
                }
            }
            if let Some(sig) = part.get("thoughtSignature").and_then(Value::as_str)
                && !sig.is_empty()
            {
                report.thinking_signature = Some(sig.to_string());
            }
            if let Some(fc) = part.get("functionCall").and_then(Value::as_object) {
                let name = fc
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                let call_id = fc
                    .get("id")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                let raw_arguments = json_field_to_raw(fc.get("args"));
                report.tool_calls.push(LlmToolCall {
                    index: 0,
                    stream_index: None,
                    call_id,
                    kind: ToolCallKind::Function,
                    name,
                    raw_arguments,
                    pretty_arguments: None,
                    argument_pairs: Vec::new(),
                    json_valid: true,
                    json_error: None,
                    server_result: None,
                });
            }
            if let Some(code) = part.get("executableCode").and_then(Value::as_object) {
                let lang = code
                    .get("language")
                    .and_then(Value::as_str)
                    .unwrap_or("code");
                report.tool_calls.push(LlmToolCall {
                    index: 0,
                    stream_index: None,
                    call_id: String::new(),
                    kind: ToolCallKind::ServerTool {
                        category: "code_execution".into(),
                    },
                    name: format!("executable_code ({lang})"),
                    raw_arguments: code
                        .get("code")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                    pretty_arguments: None,
                    argument_pairs: Vec::new(),
                    json_valid: true,
                    json_error: None,
                    server_result: None,
                });
            }
            if let Some(res) = part.get("codeExecutionResult").and_then(Value::as_object)
                && let Some(last) = report.tool_calls.last_mut()
            {
                let outcome = res
                    .get("outcome")
                    .and_then(Value::as_str)
                    .unwrap_or("OUTCOME_OK");
                let output = res.get("output").and_then(Value::as_str).unwrap_or("");
                last.server_result = Some(if output.is_empty() {
                    outcome.to_string()
                } else {
                    format!("{outcome}: {output}")
                });
            }
        }
        if let Some(gm) = cand.get("groundingMetadata") {
            extract_gemini_grounding(gm, &mut report.citations);
        }
        if let Some(ratings) = cand.get("safetyRatings").and_then(Value::as_array) {
            let blocked: Vec<String> = ratings
                .iter()
                .filter(|r| r.get("blocked").and_then(Value::as_bool) == Some(true))
                .filter_map(|r| r.get("category").and_then(Value::as_str).map(String::from))
                .collect();
            if !blocked.is_empty() {
                report.meta.safety_summary = Some(format!("blocked: {}", blocked.join(", ")));
            }
        }
    }

    // Gemini Interactions `steps[]`
    for step in v
        .get("steps")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        match step.get("type").and_then(Value::as_str) {
            Some("model_output") => {
                for block in step
                    .get("content")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                {
                    if block.get("type").and_then(Value::as_str) == Some("text")
                        && let Some(t) = block.get("text").and_then(Value::as_str)
                    {
                        report.text.push_str(t);
                    }
                }
            }
            Some("thought") => {
                for block in step
                    .get("summary")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                {
                    if block.get("type").and_then(Value::as_str) == Some("text")
                        && let Some(t) = block.get("text").and_then(Value::as_str)
                    {
                        report.reasoning.push_str(t);
                    }
                }
            }
            _ => {}
        }
    }

    // Ollama `/api/chat` and `/api/generate`
    if let Some(msg) = v.get("message").and_then(Value::as_object) {
        if let Some(s) = msg.get("content").and_then(Value::as_str) {
            report.text.push_str(s);
        }
        if let Some(r) = msg.get("thinking").and_then(Value::as_str) {
            report.reasoning.push_str(r);
        }
        if let Some(calls) = msg.get("tool_calls").and_then(Value::as_array) {
            for call in calls {
                if let Some(f) = call.get("function") {
                    report.tool_calls.push(LlmToolCall {
                        index: 0,
                        stream_index: None,
                        call_id: String::new(),
                        kind: ToolCallKind::Function,
                        name: f
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string(),
                        raw_arguments: json_field_to_raw(f.get("arguments")),
                        pretty_arguments: None,
                        argument_pairs: Vec::new(),
                        json_valid: true,
                        json_error: None,
                        server_result: None,
                    });
                }
            }
        }
    }
    if let Some(s) = v.get("response").and_then(Value::as_str) {
        report.text.push_str(s);
    }
    if let Some(r) = v.get("thinking").and_then(Value::as_str) {
        report.reasoning.push_str(r);
    }

    // Usage across all providers
    apply_json_usage(v, &mut report.usage);
}

/// Applies normalized usage fields from a parsed JSON value (used for both non-streaming JSON and
/// streaming events carrying detailed usage blocks).
pub(crate) fn apply_json_usage(v: &Value, usage: &mut Usage) {
    if let Some(u) = v.get("usage").and_then(Value::as_object) {
        apply_usage_object(u, usage);
    }
    if let Some(meta) = v.get("usageMetadata").and_then(Value::as_object) {
        if let Some(n) = meta.get("promptTokenCount").and_then(Value::as_u64) {
            usage.input_tokens = Some(n);
        }
        if let Some(n) = meta.get("candidatesTokenCount").and_then(Value::as_u64) {
            usage.output_tokens = Some(n);
        }
        if let Some(n) = meta.get("thoughtsTokenCount").and_then(Value::as_u64) {
            usage.reasoning_tokens = Some(n);
        }
        if let Some(n) = meta.get("totalTokenCount").and_then(Value::as_u64) {
            usage.total_tokens = Some(n);
        }
        if let Some(n) = meta.get("cachedContentTokenCount").and_then(Value::as_u64) {
            usage.cache_read_tokens = Some(n);
        }
        if let Some(n) = meta.get("toolUsePromptTokenCount").and_then(Value::as_u64) {
            usage.tool_prompt_tokens = Some(n);
        }
    }
    if let Some(n) = v.get("prompt_eval_count").and_then(Value::as_u64) {
        usage.input_tokens = Some(n);
    }
    if let Some(n) = v.get("eval_count").and_then(Value::as_u64) {
        usage.output_tokens = Some(n);
    }
}

pub(crate) fn apply_usage_object(u: &serde_json::Map<String, Value>, usage: &mut Usage) {
    let has_prompt_tokens = u.get("prompt_tokens").and_then(Value::as_u64).is_some();
    if let Some(n) = u
        .get("prompt_tokens")
        .or_else(|| u.get("input_tokens"))
        .or_else(|| u.get("total_input_tokens"))
        .and_then(Value::as_u64)
    {
        usage.input_tokens = Some(n);
    }
    if let Some(n) = u
        .get("completion_tokens")
        .or_else(|| u.get("output_tokens"))
        .or_else(|| u.get("total_output_tokens"))
        .and_then(Value::as_u64)
    {
        usage.output_tokens = Some(n);
    }
    if let Some(n) = u.get("total_tokens").and_then(Value::as_u64) {
        usage.total_tokens = Some(n);
    }
    if let Some(n) = u
        .get("reasoning_tokens")
        .or_else(|| u.get("total_thought_tokens"))
        .and_then(Value::as_u64)
    {
        usage.reasoning_tokens = Some(n);
    }
    if let Some(n) = u.get("cache_read_input_tokens").and_then(Value::as_u64) {
        usage.cache_read_tokens = Some(n);
        if !has_prompt_tokens {
            usage.input_excludes_cache = true;
        }
    }
    if let Some(n) = u.get("cache_creation_input_tokens").and_then(Value::as_u64) {
        usage.cache_write_tokens = Some(n);
        if !has_prompt_tokens {
            usage.input_excludes_cache = true;
        }
    }
    if let Some(n) = u.get("prompt_cache_hit_tokens").and_then(Value::as_u64) {
        usage.cache_read_tokens = Some(n);
    }
    if let Some(n) = u.get("prompt_cache_miss_tokens").and_then(Value::as_u64) {
        usage.cache_miss_tokens = Some(n);
    }
    if let Some(details) = u
        .get("prompt_tokens_details")
        .or_else(|| u.get("input_tokens_details"))
        .and_then(Value::as_object)
    {
        if let Some(n) = details.get("cached_tokens").and_then(Value::as_u64) {
            usage.cache_read_tokens = Some(n);
        }
        if let Some(n) = details.get("audio_tokens").and_then(Value::as_u64) {
            usage.audio_input_tokens = Some(n);
        }
    }
    if let Some(details) = u
        .get("completion_tokens_details")
        .or_else(|| u.get("output_tokens_details"))
        .and_then(Value::as_object)
    {
        if let Some(n) = details
            .get("reasoning_tokens")
            .or_else(|| details.get("thinking_tokens"))
            .and_then(Value::as_u64)
        {
            usage.reasoning_tokens = Some(n);
        }
        if let Some(n) = details.get("audio_tokens").and_then(Value::as_u64) {
            usage.audio_output_tokens = Some(n);
        }
        if let Some(n) = details
            .get("accepted_prediction_tokens")
            .and_then(Value::as_u64)
        {
            usage.accepted_prediction_tokens = Some(n);
        }
        if let Some(n) = details
            .get("rejected_prediction_tokens")
            .and_then(Value::as_u64)
        {
            usage.rejected_prediction_tokens = Some(n);
        }
    }
}

pub(crate) fn json_field_to_raw(val: Option<&Value>) -> String {
    match val {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(other) => serde_json::to_string(other).unwrap_or_default(),
    }
}

pub(crate) fn summarize_json_value(val: Option<&Value>) -> String {
    match val {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.chars().take(240).collect(),
        Some(Value::Array(arr)) => format!("{} item(s)", arr.len()),
        Some(other) => other.to_string().chars().take(240).collect(),
    }
}

pub(crate) fn extract_openai_annotations(anns: &[Value], out: &mut Vec<LlmCitation>) {
    for ann in anns {
        let cite_obj = ann.get("url_citation").unwrap_or(ann);
        let url = cite_obj
            .get("url")
            .and_then(Value::as_str)
            .map(String::from);
        let title = cite_obj
            .get("title")
            .and_then(Value::as_str)
            .or_else(|| cite_obj.get("filename").and_then(Value::as_str))
            .map(String::from)
            .or_else(|| url.clone());
        if let Some(title) = title
            && !out.iter().any(|c| c.url == url && c.title == title)
        {
            out.push(LlmCitation {
                title,
                url,
                snippet: None,
            });
        }
    }
}

pub(crate) fn extract_anthropic_citations(cites: &[Value], out: &mut Vec<LlmCitation>) {
    for cite in cites {
        let url = cite.get("url").and_then(Value::as_str).map(String::from);
        let title = cite
            .get("title")
            .or_else(|| cite.get("document_title"))
            .and_then(Value::as_str)
            .map(String::from)
            .or_else(|| url.clone());
        let snippet = cite
            .get("cited_text")
            .and_then(Value::as_str)
            .map(|s| s.chars().take(200).collect());
        if let Some(title) = title
            && !out.iter().any(|c| c.url == url && c.title == title)
        {
            out.push(LlmCitation {
                title,
                url,
                snippet,
            });
        }
    }
}

pub(crate) fn extract_gemini_grounding(gm: &Value, out: &mut Vec<LlmCitation>) {
    for chunk in gm
        .get("groundingChunks")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        if let Some(web) = chunk.get("web").and_then(Value::as_object) {
            let url = web.get("uri").and_then(Value::as_str).map(String::from);
            let title = web
                .get("title")
                .and_then(Value::as_str)
                .map(String::from)
                .or_else(|| url.clone());
            if let Some(title) = title
                && !out.iter().any(|c| c.url == url && c.title == title)
            {
                out.push(LlmCitation {
                    title,
                    url,
                    snippet: None,
                });
            }
        }
    }
}

pub(crate) fn extract_openai_logprobs(items: &[Value], out: &mut Vec<LlmLogprob>) {
    for item in items {
        if out.len() >= MAX_LOGPROB_TOKENS {
            break;
        }
        let Some(token) = item.get("token").and_then(Value::as_str) else {
            continue;
        };
        let Some(logprob) = item.get("logprob").and_then(Value::as_f64) else {
            continue;
        };
        let prob_pct = (logprob.exp() * 100.0).clamp(0.0, 100.0);
        let top_alternatives = item
            .get("top_logprobs")
            .and_then(Value::as_array)
            .map(|alts| {
                alts.iter()
                    .filter_map(|a| {
                        let t = a.get("token").and_then(Value::as_str)?;
                        let lp = a.get("logprob").and_then(Value::as_f64)?;
                        Some((t.to_string(), (lp.exp() * 100.0).clamp(0.0, 100.0)))
                    })
                    .take(4)
                    .collect()
            })
            .unwrap_or_default();
        out.push(LlmLogprob {
            token: token.to_string(),
            logprob,
            prob_pct,
            top_alternatives,
        });
    }
}
