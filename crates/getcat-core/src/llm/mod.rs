//! LLM response metrics: assembled answer and reasoning text, TTFT, first-answer latency,
//! duration, token usage, output throughput, and cost estimation.
//!
//! Streaming responses (SSE or NDJSON) are fed chunk-by-chunk with arrival timestamps;
//! non-streaming responses are parsed on completion from JSON (OpenAI Chat Completions &
//! Responses, Anthropic Messages, Google Gemini `generateContent` & `Interactions`, and
//! Ollama `/api/chat` & `/api/generate`).

use serde_json::Value;

pub mod inspector;
pub use inspector::*;

use crate::sse::{LlmStream, SseParser, format_display_markdown};

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Metrics {
    pub text: String,
    pub reasoning: String,
    /// Elapsed ms from send to the first non-empty delta (reasoning or answer text);
    /// `None` for non-streaming responses.
    pub ttft_ms: Option<u64>,
    /// Elapsed ms from send to the first non-empty answer text delta;
    /// `None` for non-streaming or reasoning-only streams.
    pub first_answer_ms: Option<u64>,
    pub duration_ms: u64,
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub reasoning_tokens: Option<u64>,
}

impl Metrics {
    /// Output throughput (tokens/s): output tokens divided by the generation window after the
    /// first token arrives. Falls back to `reasoning_tokens` for thinking-only streams without
    /// answer output tokens, and to total duration when non-streaming or when the generation
    /// window is 0 ms.
    pub fn tokens_per_s(&self) -> Option<f64> {
        let tokens = self.output_tokens.or(self.reasoning_tokens)?;
        let generating = self
            .ttft_ms
            .map(|t| self.duration_ms.saturating_sub(t))
            .filter(|ms| *ms > 0)
            .unwrap_or(self.duration_ms);
        if generating > 0 {
            Some(tokens as f64 * 1000.0 / generating as f64)
        } else {
            None
        }
    }

    /// Renders reasoning (when present) followed by answer text as Markdown.
    pub fn display_markdown(&self) -> String {
        format_display_markdown(&self.reasoning, &self.text)
    }
}

/// Estimates call cost given per-million-token input and output prices.
/// Returns `None` when both input and output token counts are absent; a missing single side
/// defaults to 0.
pub fn cost(m: &Metrics, price_in_per_m: f64, price_out_per_m: f64) -> Option<f64> {
    if m.input_tokens.is_none() && m.output_tokens.is_none() {
        return None;
    }
    let input = m.input_tokens.unwrap_or(0) as f64;
    let output = m.output_tokens.unwrap_or(0) as f64;
    Some((input * price_in_per_m + output * price_out_per_m) / 1_000_000.0)
}

/// Variable name injected for model comparison prompts (`{{prompt}}` inside request bodies).
pub const PROMPT_VAR: &str = "prompt";

/// Builds the prompt overlay variable. For JSON and GraphQL bodies where `{{prompt}}` lives
/// inside a JSON string literal, escapes the prompt (without outer quotes) so quotes and
/// newlines never break the request payload.
pub fn prompt_overlay(body: &crate::model::BodyKind, prompt: &str) -> crate::model::Variable {
    use crate::model::{BodyKind, RawFormat};
    let escape = matches!(
        body,
        BodyKind::Raw {
            format: RawFormat::Json,
            ..
        } | BodyKind::GraphQl { .. }
    );
    let value = if escape {
        let quoted = serde_json::to_string(prompt).unwrap_or_default();
        quoted
            .strip_prefix('"')
            .and_then(|q| q.strip_suffix('"'))
            .unwrap_or(&quoted)
            .to_string()
    } else {
        prompt.to_string()
    };
    crate::model::Variable::new(PROMPT_VAR, value)
}

/// Incremental metrics collector: feed streaming chunks via `push_chunk` and finalize with
/// `finish` (or pass the complete body directly to `finish` for non-streaming responses).
#[derive(Debug, Default)]
pub struct MetricsBuilder {
    parser: SseParser,
    stream: LlmStream,
    ttft_ms: Option<u64>,
    first_answer_ms: Option<u64>,
}

impl MetricsBuilder {
    pub fn new() -> Self {
        Self::default()
    }

    /// Feeds a chunk of a streaming response (SSE or NDJSON); `at_ms` is the elapsed time in
    /// milliseconds since the request was sent.
    pub fn push_chunk(&mut self, bytes: &[u8], at_ms: u64) {
        for event in self.parser.push(bytes) {
            let delta = self.stream.push_delta(&event);
            if delta.any() && self.ttft_ms.is_none() {
                self.ttft_ms = Some(at_ms);
            }
            if delta.has_text && self.first_answer_ms.is_none() {
                self.first_answer_ms = Some(at_ms);
            }
        }
    }

    /// Answer text assembled so far (for live streaming display).
    pub fn text(&self) -> &str {
        &self.stream.text
    }

    /// Reasoning/thinking text assembled so far (for live streaming display).
    pub fn reasoning(&self) -> &str {
        &self.stream.reasoning
    }

    /// Elapsed ms to the first non-empty token (reasoning or answer text).
    pub fn ttft_ms(&self) -> Option<u64> {
        self.ttft_ms
    }

    /// Elapsed ms to the first non-empty answer text token.
    pub fn first_answer_ms(&self) -> Option<u64> {
        self.first_answer_ms
    }

    /// Finalizes metrics. Pass `body = Some(bytes)` for non-streaming responses (or `None` when
    /// chunks were streamed via `push_chunk`).
    pub fn finish(mut self, duration_ms: u64, body: Option<&[u8]>) -> Metrics {
        if let Some(event) = self.parser.finish() {
            let delta = self.stream.push_delta(&event);
            if delta.any() && self.ttft_ms.is_none() {
                self.ttft_ms = Some(duration_ms);
            }
            if delta.has_text && self.first_answer_ms.is_none() {
                self.first_answer_ms = Some(duration_ms);
            }
        }
        let mut metrics = Metrics {
            text: std::mem::take(&mut self.stream.text),
            reasoning: std::mem::take(&mut self.stream.reasoning),
            ttft_ms: self.ttft_ms,
            first_answer_ms: self.first_answer_ms,
            duration_ms,
            input_tokens: self.stream.usage.input_tokens,
            output_tokens: self.stream.usage.output_tokens,
            reasoning_tokens: self.stream.usage.reasoning_tokens,
        };
        if let Some(raw) = body {
            if let Ok(v) = serde_json::from_slice::<Value>(raw) {
                apply_json_response(&v, &mut metrics);
            } else {
                // Multi-line NDJSON (or raw SSE) bodies fail single-document JSON parsing;
                // replay them through the incremental parser so non-chunked callers still
                // get assembled text, reasoning, and token counts.
                let mut stream = LlmStream::new();
                for event in crate::sse::parse_all(raw) {
                    stream.push(&event);
                }
                metrics.text.push_str(&stream.text);
                metrics.reasoning.push_str(&stream.reasoning);
                metrics.input_tokens = stream.usage.input_tokens.or(metrics.input_tokens);
                metrics.output_tokens = stream.usage.output_tokens.or(metrics.output_tokens);
                metrics.reasoning_tokens =
                    stream.usage.reasoning_tokens.or(metrics.reasoning_tokens);
            }
        }
        metrics
    }
}

/// Extracts text, reasoning, and token usage from a non-streaming JSON response (or a Gemini
/// JSON-array streaming response).
fn apply_json_response(v: &Value, metrics: &mut Metrics) {
    if let Some(items) = v.as_array() {
        for item in items {
            if item.is_object() {
                apply_json_object(item, metrics);
            }
        }
        return;
    }
    apply_json_object(v, metrics);
}

fn apply_json_object(v: &Value, metrics: &mut Metrics) {
    // OpenAI Chat Completions / DeepSeek / Qwen
    if let Some(msg) = v["choices"][0]["message"].as_object() {
        if let Some(s) = msg.get("content").and_then(Value::as_str) {
            metrics.text.push_str(s);
        }
        let reasoning = msg
            .get("reasoning_content")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                msg.get("reasoning")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
            });
        if let Some(r) = reasoning {
            metrics.reasoning.push_str(r);
        }
    }

    // Anthropic Messages: `content[]` blocks of type `text` or `thinking`
    for block in v["content"].as_array().into_iter().flatten() {
        match block["type"].as_str() {
            Some("text") => {
                if let Some(t) = block["text"].as_str() {
                    metrics.text.push_str(t);
                }
            }
            Some("thinking") => {
                if let Some(t) = block["thinking"].as_str() {
                    metrics.reasoning.push_str(t);
                }
            }
            _ => {}
        }
    }

    // OpenAI Responses: `output[].content[]` (`output_text` / `reasoning_text`) and
    // `output[]` reasoning summaries (`summary_text`).
    for item in v["output"].as_array().into_iter().flatten() {
        for block in item["content"].as_array().into_iter().flatten() {
            match block["type"].as_str() {
                Some("output_text") => {
                    if let Some(t) = block["text"].as_str() {
                        metrics.text.push_str(t);
                    }
                }
                Some("reasoning_text") => {
                    if let Some(t) = block["text"].as_str() {
                        metrics.reasoning.push_str(t);
                    }
                }
                _ => {}
            }
        }
        if item["type"] == "reasoning" {
            for block in item["summary"].as_array().into_iter().flatten() {
                if block["type"] == "summary_text"
                    && let Some(t) = block["text"].as_str()
                {
                    metrics.reasoning.push_str(t);
                }
            }
        }
    }

    // Google Gemini: `candidates[0].content.parts[]` with optional `thought: true` flag.
    for part in v["candidates"][0]["content"]["parts"]
        .as_array()
        .into_iter()
        .flatten()
    {
        if let Some(t) = part["text"].as_str() {
            if part["thought"].as_bool() == Some(true) {
                metrics.reasoning.push_str(t);
            } else {
                metrics.text.push_str(t);
            }
        }
    }

    // Google Gemini Interactions: `steps[]` of type `model_output` (`content[].text`)
    // and `thought` (`summary[].text`).
    for step in v["steps"].as_array().into_iter().flatten() {
        match step["type"].as_str() {
            Some("model_output") => {
                for block in step["content"].as_array().into_iter().flatten() {
                    if block["type"].as_str() == Some("text")
                        && let Some(t) = block["text"].as_str()
                    {
                        metrics.text.push_str(t);
                    }
                }
            }
            Some("thought") => {
                for block in step["summary"].as_array().into_iter().flatten() {
                    if block["type"].as_str() == Some("text")
                        && let Some(t) = block["text"].as_str()
                    {
                        metrics.reasoning.push_str(t);
                    }
                }
            }
            _ => {}
        }
    }

    // Ollama `/api/chat`: top-level `message.{content, thinking}`
    if let Some(msg) = v["message"].as_object() {
        if let Some(s) = msg.get("content").and_then(Value::as_str) {
            metrics.text.push_str(s);
        }
        if let Some(r) = msg.get("thinking").and_then(Value::as_str) {
            metrics.reasoning.push_str(r);
        }
    }

    // Ollama `/api/generate`: top-level `response` and optional `thinking`
    if let Some(s) = v["response"].as_str() {
        metrics.text.push_str(s);
    }
    if let Some(r) = v["thinking"].as_str() {
        metrics.reasoning.push_str(r);
    }

    // Usage across OpenAI / Anthropic / Gemini (`usageMetadata` & Interactions `usage`) / Ollama
    let usage = &v["usage"];
    let meta = &v["usageMetadata"];
    metrics.input_tokens = usage["prompt_tokens"]
        .as_u64()
        .or(usage["input_tokens"].as_u64())
        .or(usage["total_input_tokens"].as_u64())
        .or(meta["promptTokenCount"].as_u64())
        .or(v["prompt_eval_count"].as_u64())
        .or(metrics.input_tokens);
    metrics.output_tokens = usage["completion_tokens"]
        .as_u64()
        .or(usage["output_tokens"].as_u64())
        .or(usage["total_output_tokens"].as_u64())
        .or(meta["candidatesTokenCount"].as_u64())
        .or(v["eval_count"].as_u64())
        .or(metrics.output_tokens);
    metrics.reasoning_tokens = usage["completion_tokens_details"]["reasoning_tokens"]
        .as_u64()
        .or(usage["output_tokens_details"]["reasoning_tokens"].as_u64())
        .or(usage["output_tokens_details"]["thinking_tokens"].as_u64())
        .or(usage["reasoning_tokens"].as_u64())
        .or(usage["total_thought_tokens"].as_u64())
        .or(meta["thoughtsTokenCount"].as_u64())
        .or(metrics.reasoning_tokens);
}

#[cfg(test)]
mod tests;
