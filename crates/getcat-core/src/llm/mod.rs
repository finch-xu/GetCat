//! 大模型响应的指标：输出文本、首 token 时间（TTFT）、耗时、token 用量、吞吐与成本估算。
//!
//! 流式（SSE）按块喂入并记录到达时间；非流式在结束时解析整份 JSON
//! （OpenAI Chat Completions / Responses、Anthropic Messages）。

use serde_json::Value;

use crate::sse::{LlmStream, SseParser};

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Metrics {
    pub text: String,
    /// 第一个非空增量文本到达的时间（距发送）；非流式为 None
    pub ttft_ms: Option<u64>,
    pub duration_ms: u64,
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
}

impl Metrics {
    /// 输出吞吐（token/s）：输出 token ÷ 生成阶段时长（首 token 之后）；
    /// 非流式或生成阶段为 0 时按总耗时算
    pub fn tokens_per_s(&self) -> Option<f64> {
        let tokens = self.output_tokens?;
        let generating = self
            .ttft_ms
            .map(|t| self.duration_ms.saturating_sub(t))
            .filter(|ms| *ms > 0)
            .unwrap_or(self.duration_ms);
        (generating > 0).then(|| tokens as f64 * 1000.0 / generating as f64)
    }
}

/// 按百万 token 单价估算一次调用的费用；两项用量都缺时无法估算，缺一项按 0 算
pub fn cost(m: &Metrics, price_in_per_m: f64, price_out_per_m: f64) -> Option<f64> {
    if m.input_tokens.is_none() && m.output_tokens.is_none() {
        return None;
    }
    let input = m.input_tokens.unwrap_or(0) as f64;
    let output = m.output_tokens.unwrap_or(0) as f64;
    Some((input * price_in_per_m + output * price_out_per_m) / 1_000_000.0)
}

/// 模型对比里注入提示用的变量名（请求正文里写 `{{prompt}}`）
pub const PROMPT_VAR: &str = "prompt";

/// 提示的覆盖层变量。JSON / GraphQL 正文里 `{{prompt}}` 处在字符串字面量中，
/// 值按 JSON 字符串转义（不含两侧引号），带引号、换行的提示也不会把请求体弄坏。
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

/// 增量收集：流式响应逐块 `push_chunk`，结束时 `finish`（非流式把整份正文交给 `finish`）
#[derive(Debug, Default)]
pub struct MetricsBuilder {
    parser: SseParser,
    stream: LlmStream,
    ttft_ms: Option<u64>,
}

impl MetricsBuilder {
    pub fn new() -> Self {
        Self::default()
    }

    /// 喂入 SSE 正文的一块；`at_ms` 是这块到达时距发送的毫秒数
    pub fn push_chunk(&mut self, bytes: &[u8], at_ms: u64) {
        for event in self.parser.push(bytes) {
            if self.stream.push(&event) && self.ttft_ms.is_none() {
                self.ttft_ms = Some(at_ms);
            }
        }
    }

    /// 当前已拼出的文本（流式时实时展示）
    pub fn text(&self) -> &str {
        &self.stream.text
    }

    pub fn ttft_ms(&self) -> Option<u64> {
        self.ttft_ms
    }

    /// 结束：`body` 为非流式响应的完整正文（流式传 None）
    pub fn finish(mut self, duration_ms: u64, body: Option<&[u8]>) -> Metrics {
        if let Some(event) = self.parser.finish()
            && self.stream.push(&event)
            && self.ttft_ms.is_none()
        {
            self.ttft_ms = Some(duration_ms);
        }
        let mut metrics = Metrics {
            text: std::mem::take(&mut self.stream.text),
            ttft_ms: self.ttft_ms,
            duration_ms,
            input_tokens: self.stream.usage.input_tokens,
            output_tokens: self.stream.usage.output_tokens,
        };
        if let Some(v) = body.and_then(|b| serde_json::from_slice::<Value>(b).ok()) {
            metrics.text.push_str(&json_text(&v));
            let usage = &v["usage"];
            metrics.input_tokens = usage["prompt_tokens"]
                .as_u64()
                .or(usage["input_tokens"].as_u64())
                .or(metrics.input_tokens);
            metrics.output_tokens = usage["completion_tokens"]
                .as_u64()
                .or(usage["output_tokens"].as_u64())
                .or(metrics.output_tokens);
        }
        metrics
    }
}

/// 非流式响应的回复文本：OpenAI Chat、Anthropic Messages、OpenAI Responses
fn json_text(v: &Value) -> String {
    if let Some(s) = v["choices"][0]["message"]["content"].as_str() {
        return s.to_string();
    }
    let mut out = String::new();
    // Anthropic：content[] 里 type = text 的块（thinking / tool_use 不拼）
    for block in v["content"].as_array().into_iter().flatten() {
        if block["type"] == "text"
            && let Some(t) = block["text"].as_str()
        {
            out.push_str(t);
        }
    }
    // Responses：output[].content[] 里 type = output_text 的块
    for item in v["output"].as_array().into_iter().flatten() {
        for block in item["content"].as_array().into_iter().flatten() {
            if block["type"] == "output_text"
                && let Some(t) = block["text"].as_str()
            {
                out.push_str(t);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests;
