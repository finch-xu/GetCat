//! Incremental SSE (`text/event-stream`) and NDJSON (`application/x-ndjson`) parsing plus
//! delta assembly for LLM streams.
//!
//! The parser operates on arbitrarily split byte chunks (splits may fall mid-line or mid-UTF-8
//! sequence), buffering bytes until a complete line arrives. The assembler extracts text deltas,
//! reasoning/thinking deltas, and token usage across OpenAI Chat Completions, OpenAI Responses,
//! Anthropic Messages, Google Gemini (`generateContent` & `Interactions`), DeepSeek/Qwen
//! reasoning, and Ollama NDJSON formats.

use std::borrow::Cow;
use std::fmt;

use serde::Deserialize;
use serde::de::{Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};

/// Returns whether the Content-Type header denotes a newline-delimited JSON stream
/// (e.g. Ollama's `application/x-ndjson`, `application/ndjson`, or `application/jsonl`).
pub fn is_ndjson(content_type: Option<&str>) -> bool {
    content_type
        .and_then(|ct| ct.split(';').next())
        .map(str::trim)
        .is_some_and(|mime| {
            mime.eq_ignore_ascii_case("application/x-ndjson")
                || mime.eq_ignore_ascii_case("application/ndjson")
                || mime.eq_ignore_ascii_case("application/jsonl")
        })
}

/// Returns whether the Content-Type header denotes an incremental event or NDJSON stream
/// (`text/event-stream` or NDJSON formats such as Ollama's `application/x-ndjson`).
/// Accepts a full header value (including `; charset=utf-8` parameters).
pub fn is_sse(content_type: Option<&str>) -> bool {
    content_type
        .and_then(|ct| ct.split(';').next())
        .map(str::trim)
        .is_some_and(|mime| mime.eq_ignore_ascii_case("text/event-stream"))
        || is_ndjson(content_type)
}

/// A dispatched stream event. SSE `id` / `retry` fields are ignored because they are not needed
/// for display or LLM delta assembly.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SseEvent {
    /// SSE `event:` field; `None` when omitted (default `"message"` per SSE spec) or for NDJSON.
    pub event: Option<String>,
    /// Joined `data:` lines (separated by `\n`) or a raw JSON object line from an NDJSON stream.
    pub data: String,
}

/// Maximum buffered bytes for a single unterminated SSE/NDJSON line before discarding until `\n`.
pub const MAX_SSE_LINE_BYTES: usize = 16 * 1024 * 1024;
/// Maximum accumulated `data:` bytes buffered for a single SSE event before capping further appends.
pub const MAX_SSE_EVENT_BYTES: usize = 16 * 1024 * 1024;
/// Chunk size used by [`parse_all_cancellable`] between cancellation checkpoints.
const PARSE_ALL_CHUNK_BYTES: usize = 256 * 1024;

/// Incremental SSE / NDJSON parser: feed arbitrarily split byte chunks to `push` and receive
/// every completed event.
///
/// Lines are delimited by `\n` (with optional preceding `\r` stripped). Invalid UTF-8 bytes are
/// decoded lossily so malformed chunks never fail the stream. Each input byte is scanned at most
/// once for newlines so fragmented long lines remain strictly O(n).
#[derive(Debug, Default)]
pub struct SseParser {
    /// Trailing bytes that have not yet reached a newline (already verified newline-free).
    buf: Vec<u8>,
    /// True while skipping the remainder of a single line that exceeded [`MAX_SSE_LINE_BYTES`].
    discarding_line: bool,
    event: Option<String>,
    data: String,
    has_data: bool,
    #[cfg(test)]
    bytes_scanned: usize,
}

impl SseParser {
    pub fn new() -> SseParser {
        SseParser::default()
    }

    pub fn push(&mut self, bytes: &[u8]) -> Vec<SseEvent> {
        let mut out = Vec::new();
        let mut cursor = 0;
        while cursor < bytes.len() {
            let slice = &bytes[cursor..];
            match memchr::memchr(b'\n', slice) {
                Some(nl_rel) => {
                    #[cfg(test)]
                    {
                        self.bytes_scanned += nl_rel + 1;
                    }
                    let segment = &slice[..nl_rel];
                    cursor += nl_rel + 1;
                    if self.discarding_line {
                        self.discarding_line = false;
                        self.buf.clear();
                        continue;
                    }
                    if self.buf.is_empty() {
                        if segment.len() > MAX_SSE_LINE_BYTES {
                            continue;
                        }
                        let line_bytes = segment.strip_suffix(b"\r").unwrap_or(segment);
                        let line = String::from_utf8_lossy(line_bytes);
                        if let Some(ev) =
                            take_line(&mut self.event, &mut self.data, &mut self.has_data, &line)
                        {
                            out.push(ev);
                        }
                    } else if self.buf.len().saturating_add(segment.len()) > MAX_SSE_LINE_BYTES {
                        self.buf.clear();
                    } else {
                        self.buf.extend_from_slice(segment);
                        let line_bytes = self.buf.strip_suffix(b"\r").unwrap_or(&self.buf);
                        let line = String::from_utf8_lossy(line_bytes);
                        let ev =
                            take_line(&mut self.event, &mut self.data, &mut self.has_data, &line);
                        self.buf.clear();
                        if let Some(ev) = ev {
                            out.push(ev);
                        }
                    }
                }
                None => {
                    #[cfg(test)]
                    {
                        self.bytes_scanned += slice.len();
                    }
                    if !self.discarding_line {
                        if self.buf.len().saturating_add(slice.len()) > MAX_SSE_LINE_BYTES {
                            self.buf.clear();
                            self.discarding_line = true;
                        } else {
                            self.buf.extend_from_slice(slice);
                        }
                    }
                    break;
                }
            }
        }
        out
    }

    /// Flushes any unterminated trailing event when the stream ends. Per the SSE spec an event
    /// without a trailing blank line would be dropped, but real servers occasionally omit the
    /// final blank line or newline (and NDJSON streams may omit the trailing newline).
    pub fn finish(&mut self) -> Option<SseEvent> {
        if self.discarding_line {
            self.discarding_line = false;
            self.buf.clear();
        } else if !self.buf.is_empty() {
            let slice = self.buf.strip_suffix(b"\r").unwrap_or(&self.buf);
            let line = String::from_utf8_lossy(slice);
            let ev = take_line(&mut self.event, &mut self.data, &mut self.has_data, &line);
            self.buf.clear();
            if let Some(ev) = ev {
                return Some(ev);
            }
        }
        dispatch(&mut self.event, &mut self.data, &mut self.has_data)
    }
}

fn take_line(
    event: &mut Option<String>,
    data: &mut String,
    has_data: &mut bool,
    line: &str,
) -> Option<SseEvent> {
    if line.is_empty() {
        return dispatch(event, data, has_data);
    }
    // Support NDJSON streams (such as Ollama `application/x-ndjson`) where each line is a
    // standalone JSON object without a `data:` prefix or blank-line separator. Valid SSE field
    // names never start with `{`, so checking when no SSE event is in progress is unambiguous.
    if !*has_data && event.is_none() {
        let trimmed = line.trim();
        if trimmed.starts_with('{') && trimmed.ends_with('}') {
            return Some(SseEvent {
                event: None,
                data: trimmed.to_string(),
            });
        }
    }
    // Lines beginning with `:` are SSE comments (commonly used as keep-alives).
    let (field, value) = match line.split_once(':') {
        Some((f, v)) => (f, v.strip_prefix(' ').unwrap_or(v)),
        None => (line, ""),
    };
    match field {
        "data" => {
            if *has_data {
                if data.len() < MAX_SSE_EVENT_BYTES {
                    data.push('\n');
                }
            } else {
                *has_data = true;
            }
            let remaining = MAX_SSE_EVENT_BYTES.saturating_sub(data.len());
            if remaining > 0 {
                if value.len() <= remaining {
                    data.push_str(value);
                } else {
                    let cut = value.floor_char_boundary(remaining);
                    data.push_str(&value[..cut]);
                }
            }
        }
        "event" => *event = Some(value.to_string()),
        // id / retry / comments (empty field) / unknown fields: ignored.
        _ => {}
    }
    None
}

fn dispatch(
    event: &mut Option<String>,
    data: &mut String,
    has_data: &mut bool,
) -> Option<SseEvent> {
    let event = event.take();
    if !*has_data {
        return None;
    }
    *has_data = false;
    Some(SseEvent {
        event,
        data: std::mem::take(data),
    })
}

/// Parses an entire SSE or NDJSON body in one pass (used when replaying a completed response).
pub fn parse_all(body: &[u8]) -> Vec<SseEvent> {
    let mut parser = SseParser::new();
    let mut events = parser.push(body);
    events.extend(parser.finish());
    events
}

/// Chunked cancellable variant of [`parse_all`] that checks `should_cancel` between chunks so
/// replaying large completed SSE bodies can abort promptly when a tab closes or refreshes.
pub fn parse_all_cancellable(
    body: &[u8],
    mut should_cancel: impl FnMut() -> bool,
) -> Option<Vec<SseEvent>> {
    if should_cancel() {
        return None;
    }
    let mut parser = SseParser::new();
    let mut events = Vec::new();
    for chunk in body.chunks(PARSE_ALL_CHUNK_BYTES) {
        if should_cancel() {
            return None;
        }
        events.extend(parser.push(chunk));
    }
    if should_cancel() {
        return None;
    }
    events.extend(parser.finish());
    Some(events)
}

/// Token usage reported by an LLM stream. Fields are independent because providers split them
/// across events (e.g. Anthropic sends input in `message_start` and output in `message_delta`;
/// Gemini reports `thoughtsTokenCount` alongside prompt and candidate counts).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Usage {
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub reasoning_tokens: Option<u64>,
}

impl Usage {
    pub fn is_empty(&self) -> bool {
        self.input_tokens.is_none()
            && self.output_tokens.is_none()
            && self.reasoning_tokens.is_none()
    }
}

/// Outcome of feeding a single event into [`LlmStream::push_delta`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DeltaKind {
    pub has_text: bool,
    pub has_reasoning: bool,
}

impl DeltaKind {
    /// Returns `true` when either answer text or reasoning arrived in this event.
    pub fn any(self) -> bool {
        self.has_text || self.has_reasoning
    }
}

/// Formats optional reasoning/thinking and answer text into Markdown suitable for display.
/// Returns `text` unchanged when `reasoning` is empty so non-reasoning output is untouched.
pub(crate) fn format_display_markdown(reasoning: &str, text: &str) -> String {
    if reasoning.is_empty() {
        return text.to_string();
    }
    let mut out = String::with_capacity(reasoning.len() + text.len() + 32);
    out.push_str("> **Thinking**\n>\n");
    for (i, line) in reasoning.lines().enumerate() {
        if i > 0 {
            out.push('\n');
        }
        if line.is_empty() {
            out.push('>');
        } else {
            out.push_str("> ");
            out.push_str(line);
        }
    }
    if !text.is_empty() {
        out.push_str("\n\n");
        out.push_str(text);
    }
    out
}

/// Delta assembler for LLM streams: concatenates incremental answer text and reasoning blocks
/// while collecting token usage.
///
/// Unrecognized events (non-JSON or unrelated schemas) are skipped silently so callers can fall
/// back to the raw event view when no content was extracted.
#[derive(Debug, Default)]
pub struct LlmStream {
    pub text: String,
    pub reasoning: String,
    pub usage: Usage,
}

impl LlmStream {
    pub fn new() -> LlmStream {
        LlmStream::default()
    }

    /// Feeds one event and reports separately whether non-empty answer text and/or reasoning
    /// arrived. Used by [`crate::llm::MetricsBuilder`] to track both TTFT and first-answer time.
    pub fn push_delta(&mut self, event: &SseEvent) -> DeltaKind {
        if event.data == "[DONE]" {
            return DeltaKind::default();
        }
        let Ok(payload) = serde_json::from_str::<SsePayload<'_>>(&event.data) else {
            return DeltaKind::default();
        };

        let response_usage = match &payload.response {
            TopResponse::Usage(u) => Some(*u),
            _ => None,
        };
        let message_usage = payload.message.as_ref().and_then(|m| m.usage);
        for u in [
            payload.usage,
            payload.usage_metadata,
            response_usage,
            message_usage,
            payload.interaction,
            payload.metadata,
        ]
        .into_iter()
        .flatten()
        {
            if let Some(n) = u.prompt_tokens.or(u.input_tokens) {
                self.usage.input_tokens = Some(n);
            }
            if let Some(n) = u.completion_tokens.or(u.output_tokens) {
                self.usage.output_tokens = Some(n);
            }
            if let Some(n) = u.reasoning_tokens {
                self.usage.reasoning_tokens = Some(n);
            }
        }
        if let Some(n) = payload.prompt_eval_count {
            self.usage.input_tokens = Some(n);
        }
        if let Some(n) = payload.eval_count {
            self.usage.output_tokens = Some(n);
        }

        let mut out = DeltaKind::default();
        let is_step_delta = payload.event_type.as_deref() == Some("step.delta")
            || event.event.as_deref() == Some("step.delta");

        let text_delta: Option<&str> = payload
            .choices
            .content
            .as_deref()
            .filter(|s| !s.is_empty())
            .or_else(|| {
                (!payload.candidates.text.is_empty()).then_some(payload.candidates.text.as_str())
            })
            .or_else(|| match payload.kind.as_deref() {
                Some("response.output_text.delta") => match &payload.delta {
                    TopDelta::Text(s) if !s.is_empty() => Some(s.as_ref()),
                    _ => None,
                },
                Some("content_block_delta") => match &payload.delta {
                    TopDelta::Obj {
                        kind,
                        text: Some(s),
                        ..
                    } if !s.is_empty() && matches!(kind.as_deref(), None | Some("text_delta")) => {
                        Some(s.as_ref())
                    }
                    _ => None,
                },
                _ => None,
            })
            .or_else(|| {
                if !is_step_delta {
                    return None;
                }
                match &payload.delta {
                    TopDelta::Obj {
                        kind: Some(k),
                        text: Some(s),
                        ..
                    } if k.as_ref() == "text" && !s.is_empty() => Some(s.as_ref()),
                    _ => None,
                }
            })
            .or_else(|| {
                payload
                    .message
                    .as_ref()
                    .and_then(|m| m.content.as_deref())
                    .filter(|s| !s.is_empty())
            })
            .or_else(|| match &payload.response {
                TopResponse::Text(s) if !s.is_empty() => Some(s.as_ref()),
                _ => None,
            });

        if let Some(t) = text_delta {
            self.text.push_str(t);
            out.has_text = true;
        }

        let reasoning_delta: Option<&str> = payload
            .choices
            .reasoning_text()
            .or_else(|| {
                (!payload.candidates.reasoning.is_empty())
                    .then_some(payload.candidates.reasoning.as_str())
            })
            .or_else(|| match payload.kind.as_deref() {
                Some("response.reasoning_summary_text.delta" | "response.reasoning_text.delta") => {
                    match &payload.delta {
                        TopDelta::Text(s) if !s.is_empty() => Some(s.as_ref()),
                        _ => None,
                    }
                }
                Some("content_block_delta") => match &payload.delta {
                    TopDelta::Obj {
                        kind,
                        thinking: Some(s),
                        ..
                    } if !s.is_empty() && kind.as_deref() == Some("thinking_delta") => {
                        Some(s.as_ref())
                    }
                    _ => None,
                },
                _ => None,
            })
            .or_else(|| {
                if !is_step_delta {
                    return None;
                }
                match &payload.delta {
                    TopDelta::Obj {
                        kind: Some(k),
                        content_text: Some(s),
                        ..
                    } if k.as_ref() == "thought_summary" && !s.is_empty() => Some(s.as_ref()),
                    _ => None,
                }
            })
            .or_else(|| {
                payload
                    .message
                    .as_ref()
                    .and_then(|m| m.thinking.as_deref())
                    .filter(|s| !s.is_empty())
            })
            .or_else(|| payload.thinking.as_deref().filter(|s| !s.is_empty()));

        if let Some(r) = reasoning_delta {
            self.reasoning.push_str(r);
            out.has_reasoning = true;
        }

        out
    }

    /// Feeds one event; returns `true` when non-empty answer text or reasoning arrived
    /// (TTFT is anchored to the first returning `true`).
    pub fn push(&mut self, event: &SseEvent) -> bool {
        self.push_delta(event).any()
    }

    pub fn has_text(&self) -> bool {
        !self.text.is_empty()
    }

    pub fn has_reasoning(&self) -> bool {
        !self.reasoning.is_empty()
    }

    pub fn has_content(&self) -> bool {
        !self.text.is_empty() || !self.reasoning.is_empty()
    }

    /// Renders accumulated reasoning (if any) followed by answer text as Markdown.
    /// Returns `self.text` unchanged when no reasoning was received.
    pub fn display_markdown(&self) -> String {
        format_display_markdown(&self.reasoning, &self.text)
    }
}

/// Minimal zero-DOM representation of supported LLM stream event payloads.
/// Unknown keys are skipped via `serde`, and mismatched field types are tolerated silently so
/// non-LLM JSON events never fail parsing of valid sibling fields.
#[derive(Default, Deserialize)]
#[serde(default)]
struct SsePayload<'a> {
    #[serde(borrow, deserialize_with = "de_first_choice")]
    choices: ChoiceDelta<'a>,
    #[serde(deserialize_with = "de_first_candidate")]
    candidates: CandidateParts,
    #[serde(rename = "type", borrow, deserialize_with = "de_opt_str")]
    kind: Option<Cow<'a, str>>,
    #[serde(borrow, deserialize_with = "de_opt_str")]
    event_type: Option<Cow<'a, str>>,
    #[serde(borrow, deserialize_with = "de_top_delta")]
    delta: TopDelta<'a>,
    #[serde(deserialize_with = "de_opt_usage")]
    usage: Option<UsageFields>,
    #[serde(rename = "usageMetadata", deserialize_with = "de_opt_gemini_usage")]
    usage_metadata: Option<UsageFields>,
    #[serde(deserialize_with = "de_opt_interaction_usage")]
    interaction: Option<UsageFields>,
    #[serde(deserialize_with = "de_opt_metadata_usage")]
    metadata: Option<UsageFields>,
    #[serde(borrow, deserialize_with = "de_top_response")]
    response: TopResponse<'a>,
    #[serde(borrow, deserialize_with = "de_opt_message")]
    message: Option<MessageFields<'a>>,
    #[serde(borrow, deserialize_with = "de_opt_str")]
    thinking: Option<Cow<'a, str>>,
    #[serde(deserialize_with = "de_opt_u64")]
    prompt_eval_count: Option<u64>,
    #[serde(deserialize_with = "de_opt_u64")]
    eval_count: Option<u64>,
}

#[derive(Default, Clone, Copy)]
struct UsageFields {
    prompt_tokens: Option<u64>,
    input_tokens: Option<u64>,
    completion_tokens: Option<u64>,
    output_tokens: Option<u64>,
    reasoning_tokens: Option<u64>,
}

#[derive(Default)]
struct ChoiceDelta<'a> {
    content: Option<Cow<'a, str>>,
    reasoning_content: Option<Cow<'a, str>>,
    reasoning: Option<Cow<'a, str>>,
}

impl ChoiceDelta<'_> {
    /// Prefers `reasoning_content` over `reasoning` so proxies that mirror both keys with
    /// identical text do not duplicate the reasoning delta.
    fn reasoning_text(&self) -> Option<&str> {
        self.reasoning_content
            .as_deref()
            .filter(|s| !s.is_empty())
            .or_else(|| self.reasoning.as_deref().filter(|s| !s.is_empty()))
    }
}

#[derive(Default)]
struct CandidateParts {
    text: String,
    reasoning: String,
}

#[derive(Default)]
enum TopDelta<'a> {
    #[default]
    None,
    /// OpenAI Responses: `"delta": "text"`
    Text(Cow<'a, str>),
    /// Anthropic Messages (`text_delta` / `thinking_delta`) and Gemini Interactions
    /// (`text` / `thought_summary`).
    Obj {
        kind: Option<Cow<'a, str>>,
        text: Option<Cow<'a, str>>,
        thinking: Option<Cow<'a, str>>,
        content_text: Option<Cow<'a, str>>,
    },
}

#[derive(Default)]
enum TopResponse<'a> {
    #[default]
    None,
    /// Ollama `/api/generate`: `"response": "chunk"`
    Text(Cow<'a, str>),
    /// OpenAI Responses: `"response": { "usage": { ... } }`
    Usage(UsageFields),
}

#[derive(Default)]
struct MessageFields<'a> {
    /// Anthropic `message_start`: `"message": { "usage": { ... } }`
    usage: Option<UsageFields>,
    /// Ollama `/api/chat`: `"message": { "content": "..." }`
    content: Option<Cow<'a, str>>,
    /// Ollama `/api/chat` thinking models: `"message": { "thinking": "..." }`
    thinking: Option<Cow<'a, str>>,
}

fn drain_seq<'de, A: SeqAccess<'de>>(mut seq: A) -> Result<(), A::Error> {
    while seq.next_element::<IgnoredAny>()?.is_some() {}
    Ok(())
}

fn drain_map<'de, A: MapAccess<'de>>(mut map: A) -> Result<(), A::Error> {
    while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
    Ok(())
}

fn de_opt_str<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Cow<'de, str>>, D::Error> {
    struct OptStrVisitor;
    impl<'de> Visitor<'de> for OptStrVisitor {
        type Value = Option<Cow<'de, str>>;
        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("optional string")
        }
        fn visit_borrowed_str<E>(self, v: &'de str) -> Result<Self::Value, E> {
            Ok(Some(Cow::Borrowed(v)))
        }
        fn visit_str<E>(self, v: &str) -> Result<Self::Value, E> {
            Ok(Some(Cow::Owned(v.to_owned())))
        }
        fn visit_string<E>(self, v: String) -> Result<Self::Value, E> {
            Ok(Some(Cow::Owned(v)))
        }
        fn visit_unit<E>(self) -> Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_bool<E>(self, _: bool) -> Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_i64<E>(self, _: i64) -> Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_u64<E>(self, _: u64) -> Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_f64<E>(self, _: f64) -> Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
            drain_seq(seq)?;
            Ok(None)
        }
        fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
            drain_map(map)?;
            Ok(None)
        }
    }
    deserializer.deserialize_any(OptStrVisitor)
}

fn de_opt_u64<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<u64>, D::Error> {
    struct OptU64Visitor;
    impl<'de> Visitor<'de> for OptU64Visitor {
        type Value = Option<u64>;
        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("optional u64")
        }
        fn visit_u64<E>(self, v: u64) -> Result<Self::Value, E> {
            Ok(Some(v))
        }
        fn visit_i64<E>(self, v: i64) -> Result<Self::Value, E> {
            Ok(u64::try_from(v).ok())
        }
        fn visit_unit<E>(self) -> Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_bool<E>(self, _: bool) -> Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_f64<E>(self, _: f64) -> Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_str<E>(self, _: &str) -> Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
            drain_seq(seq)?;
            Ok(None)
        }
        fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
            drain_map(map)?;
            Ok(None)
        }
    }
    deserializer.deserialize_any(OptU64Visitor)
}

fn de_tolerant_bool<'de, D: Deserializer<'de>>(deserializer: D) -> Result<bool, D::Error> {
    struct BoolVisitor;
    impl<'de> Visitor<'de> for BoolVisitor {
        type Value = bool;
        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("optional bool")
        }
        fn visit_bool<E>(self, v: bool) -> Result<Self::Value, E> {
            Ok(v)
        }
        fn visit_unit<E>(self) -> Result<Self::Value, E> {
            Ok(false)
        }
        fn visit_i64<E>(self, _: i64) -> Result<Self::Value, E> {
            Ok(false)
        }
        fn visit_u64<E>(self, _: u64) -> Result<Self::Value, E> {
            Ok(false)
        }
        fn visit_f64<E>(self, _: f64) -> Result<Self::Value, E> {
            Ok(false)
        }
        fn visit_str<E>(self, _: &str) -> Result<Self::Value, E> {
            Ok(false)
        }
        fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
            drain_seq(seq)?;
            Ok(false)
        }
        fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
            drain_map(map)?;
            Ok(false)
        }
    }
    deserializer.deserialize_any(BoolVisitor)
}

struct TolerantU64(Option<u64>);

impl<'de> Deserialize<'de> for TolerantU64 {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        de_opt_u64(deserializer).map(TolerantU64)
    }
}

struct TolerantBool(bool);

impl<'de> Deserialize<'de> for TolerantBool {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        de_tolerant_bool(deserializer).map(TolerantBool)
    }
}

struct TolerantStr<'a>(Option<Cow<'a, str>>);

impl<'de> Deserialize<'de> for TolerantStr<'de> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        de_opt_str(deserializer).map(TolerantStr)
    }
}

struct BorrowedKey<'a>(Cow<'a, str>);

impl<'de> Deserialize<'de> for BorrowedKey<'de> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct KeyVisitor;
        impl<'de> Visitor<'de> for KeyVisitor {
            type Value = BorrowedKey<'de>;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("object key")
            }
            fn visit_borrowed_str<E>(self, v: &'de str) -> Result<Self::Value, E> {
                Ok(BorrowedKey(Cow::Borrowed(v)))
            }
            fn visit_str<E>(self, v: &str) -> Result<Self::Value, E> {
                Ok(BorrowedKey(Cow::Owned(v.to_owned())))
            }
            fn visit_string<E>(self, v: String) -> Result<Self::Value, E> {
                Ok(BorrowedKey(Cow::Owned(v)))
            }
        }
        deserializer.deserialize_str(KeyVisitor)
    }
}

/// Reads `reasoning_tokens` from OpenAI `completion_tokens_details` / `output_tokens_details`.
struct TolerantReasoningDetails(Option<u64>);

impl<'de> Deserialize<'de> for TolerantReasoningDetails {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct DetailsVisitor;
        impl<'de> Visitor<'de> for DetailsVisitor {
            type Value = TolerantReasoningDetails;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("optional token details object")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut reasoning = None;
                while let Some(key) = map.next_key::<BorrowedKey<'de>>()? {
                    if key.0.as_ref() == "reasoning_tokens" {
                        reasoning = map.next_value::<TolerantU64>()?.0;
                    } else {
                        let _ = map.next_value::<IgnoredAny>()?;
                    }
                }
                Ok(TolerantReasoningDetails(reasoning))
            }
            fn visit_unit<E>(self) -> Result<Self::Value, E> {
                Ok(TolerantReasoningDetails(None))
            }
            fn visit_bool<E>(self, _: bool) -> Result<Self::Value, E> {
                Ok(TolerantReasoningDetails(None))
            }
            fn visit_i64<E>(self, _: i64) -> Result<Self::Value, E> {
                Ok(TolerantReasoningDetails(None))
            }
            fn visit_u64<E>(self, _: u64) -> Result<Self::Value, E> {
                Ok(TolerantReasoningDetails(None))
            }
            fn visit_f64<E>(self, _: f64) -> Result<Self::Value, E> {
                Ok(TolerantReasoningDetails(None))
            }
            fn visit_str<E>(self, _: &str) -> Result<Self::Value, E> {
                Ok(TolerantReasoningDetails(None))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                drain_seq(seq)?;
                Ok(TolerantReasoningDetails(None))
            }
        }
        deserializer.deserialize_any(DetailsVisitor)
    }
}

fn de_opt_usage<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<UsageFields>, D::Error> {
    struct OptUsageVisitor;
    impl<'de> Visitor<'de> for OptUsageVisitor {
        type Value = Option<UsageFields>;
        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("optional usage object")
        }
        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
            let mut usage = UsageFields::default();
            while let Some(key) = map.next_key::<BorrowedKey<'de>>()? {
                match key.0.as_ref() {
                    "prompt_tokens" => usage.prompt_tokens = map.next_value::<TolerantU64>()?.0,
                    "input_tokens" => usage.input_tokens = map.next_value::<TolerantU64>()?.0,
                    "total_input_tokens" => {
                        if let Some(n) = map.next_value::<TolerantU64>()?.0 {
                            usage.input_tokens = Some(n);
                        }
                    }
                    "completion_tokens" => {
                        usage.completion_tokens = map.next_value::<TolerantU64>()?.0;
                    }
                    "output_tokens" => usage.output_tokens = map.next_value::<TolerantU64>()?.0,
                    "total_output_tokens" => {
                        if let Some(n) = map.next_value::<TolerantU64>()?.0 {
                            usage.output_tokens = Some(n);
                        }
                    }
                    "reasoning_tokens" | "total_thought_tokens" => {
                        if let Some(n) = map.next_value::<TolerantU64>()?.0 {
                            usage.reasoning_tokens = Some(n);
                        }
                    }
                    "completion_tokens_details" | "output_tokens_details" => {
                        if let Some(n) = map.next_value::<TolerantReasoningDetails>()?.0 {
                            usage.reasoning_tokens = Some(n);
                        }
                    }
                    _ => {
                        let _ = map.next_value::<IgnoredAny>()?;
                    }
                }
            }
            Ok(Some(usage))
        }
        fn visit_unit<E>(self) -> Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_bool<E>(self, _: bool) -> Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_i64<E>(self, _: i64) -> Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_u64<E>(self, _: u64) -> Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_f64<E>(self, _: f64) -> Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_str<E>(self, _: &str) -> Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
            drain_seq(seq)?;
            Ok(None)
        }
    }
    deserializer.deserialize_any(OptUsageVisitor)
}

fn de_opt_gemini_usage<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<UsageFields>, D::Error> {
    struct GeminiUsageVisitor;
    impl<'de> Visitor<'de> for GeminiUsageVisitor {
        type Value = Option<UsageFields>;
        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("optional Gemini usageMetadata object")
        }
        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
            let mut usage = UsageFields::default();
            while let Some(key) = map.next_key::<BorrowedKey<'de>>()? {
                match key.0.as_ref() {
                    "promptTokenCount" => usage.input_tokens = map.next_value::<TolerantU64>()?.0,
                    "candidatesTokenCount" => {
                        usage.output_tokens = map.next_value::<TolerantU64>()?.0;
                    }
                    "thoughtsTokenCount" => {
                        usage.reasoning_tokens = map.next_value::<TolerantU64>()?.0;
                    }
                    _ => {
                        let _ = map.next_value::<IgnoredAny>()?;
                    }
                }
            }
            Ok(Some(usage))
        }
        fn visit_unit<E>(self) -> Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_bool<E>(self, _: bool) -> Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_i64<E>(self, _: i64) -> Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_u64<E>(self, _: u64) -> Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_f64<E>(self, _: f64) -> Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_str<E>(self, _: &str) -> Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
            drain_seq(seq)?;
            Ok(None)
        }
    }
    deserializer.deserialize_any(GeminiUsageVisitor)
}

struct TolerantUsage(Option<UsageFields>);

impl<'de> Deserialize<'de> for TolerantUsage {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        de_opt_usage(deserializer).map(TolerantUsage)
    }
}

/// Extracts a single named usage sub-object (e.g. `interaction.usage` or `metadata.total_usage`)
/// while ignoring all sibling keys and non-object JSON values.
fn de_nested_usage<'de, D: Deserializer<'de>>(
    deserializer: D,
    usage_key: &'static str,
) -> Result<Option<UsageFields>, D::Error> {
    struct NestedUsageVisitor(&'static str);
    impl<'de> Visitor<'de> for NestedUsageVisitor {
        type Value = Option<UsageFields>;
        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("optional object containing nested usage")
        }
        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
            let mut usage = None;
            while let Some(key) = map.next_key::<BorrowedKey<'de>>()? {
                if key.0.as_ref() == self.0 {
                    usage = map.next_value::<TolerantUsage>()?.0;
                } else {
                    let _ = map.next_value::<IgnoredAny>()?;
                }
            }
            Ok(usage)
        }
        fn visit_unit<E>(self) -> Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_bool<E>(self, _: bool) -> Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_i64<E>(self, _: i64) -> Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_u64<E>(self, _: u64) -> Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_f64<E>(self, _: f64) -> Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_str<E>(self, _: &str) -> Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
            drain_seq(seq)?;
            Ok(None)
        }
    }
    deserializer.deserialize_any(NestedUsageVisitor(usage_key))
}

fn de_opt_interaction_usage<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<UsageFields>, D::Error> {
    de_nested_usage(deserializer, "usage")
}

fn de_opt_metadata_usage<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<UsageFields>, D::Error> {
    de_nested_usage(deserializer, "total_usage")
}

fn de_top_response<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<TopResponse<'de>, D::Error> {
    struct TopResponseVisitor;
    impl<'de> Visitor<'de> for TopResponseVisitor {
        type Value = TopResponse<'de>;
        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("Ollama response string or OpenAI Responses object")
        }
        fn visit_borrowed_str<E>(self, v: &'de str) -> Result<Self::Value, E> {
            Ok(TopResponse::Text(Cow::Borrowed(v)))
        }
        fn visit_str<E>(self, v: &str) -> Result<Self::Value, E> {
            Ok(TopResponse::Text(Cow::Owned(v.to_owned())))
        }
        fn visit_string<E>(self, v: String) -> Result<Self::Value, E> {
            Ok(TopResponse::Text(Cow::Owned(v)))
        }
        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
            let mut usage = None;
            while let Some(key) = map.next_key::<BorrowedKey<'de>>()? {
                if key.0.as_ref() == "usage" {
                    usage = map.next_value::<TolerantUsage>()?.0;
                } else {
                    let _ = map.next_value::<IgnoredAny>()?;
                }
            }
            Ok(match usage {
                Some(u) => TopResponse::Usage(u),
                None => TopResponse::None,
            })
        }
        fn visit_unit<E>(self) -> Result<Self::Value, E> {
            Ok(TopResponse::None)
        }
        fn visit_bool<E>(self, _: bool) -> Result<Self::Value, E> {
            Ok(TopResponse::None)
        }
        fn visit_i64<E>(self, _: i64) -> Result<Self::Value, E> {
            Ok(TopResponse::None)
        }
        fn visit_u64<E>(self, _: u64) -> Result<Self::Value, E> {
            Ok(TopResponse::None)
        }
        fn visit_f64<E>(self, _: f64) -> Result<Self::Value, E> {
            Ok(TopResponse::None)
        }
        fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
            drain_seq(seq)?;
            Ok(TopResponse::None)
        }
    }
    deserializer.deserialize_any(TopResponseVisitor)
}

fn de_opt_message<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<MessageFields<'de>>, D::Error> {
    struct MessageVisitor;
    impl<'de> Visitor<'de> for MessageVisitor {
        type Value = Option<MessageFields<'de>>;
        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("optional message object")
        }
        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
            let mut msg = MessageFields::default();
            while let Some(key) = map.next_key::<BorrowedKey<'de>>()? {
                match key.0.as_ref() {
                    "usage" => msg.usage = map.next_value::<TolerantUsage>()?.0,
                    "content" => msg.content = map.next_value::<TolerantStr<'de>>()?.0,
                    "thinking" => msg.thinking = map.next_value::<TolerantStr<'de>>()?.0,
                    _ => {
                        let _ = map.next_value::<IgnoredAny>()?;
                    }
                }
            }
            Ok(Some(msg))
        }
        fn visit_unit<E>(self) -> Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_bool<E>(self, _: bool) -> Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_i64<E>(self, _: i64) -> Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_u64<E>(self, _: u64) -> Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_f64<E>(self, _: f64) -> Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_str<E>(self, _: &str) -> Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
            drain_seq(seq)?;
            Ok(None)
        }
    }
    deserializer.deserialize_any(MessageVisitor)
}

impl<'de> Deserialize<'de> for ChoiceDelta<'de> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct DeltaVisitor;
        impl<'de> Visitor<'de> for DeltaVisitor {
            type Value = ChoiceDelta<'de>;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("choice delta object")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut delta = ChoiceDelta::default();
                while let Some(key) = map.next_key::<BorrowedKey<'de>>()? {
                    match key.0.as_ref() {
                        "content" => delta.content = map.next_value::<TolerantStr<'de>>()?.0,
                        "reasoning_content" => {
                            delta.reasoning_content = map.next_value::<TolerantStr<'de>>()?.0;
                        }
                        "reasoning" => delta.reasoning = map.next_value::<TolerantStr<'de>>()?.0,
                        _ => {
                            let _ = map.next_value::<IgnoredAny>()?;
                        }
                    }
                }
                Ok(delta)
            }
            fn visit_unit<E>(self) -> Result<Self::Value, E> {
                Ok(ChoiceDelta::default())
            }
            fn visit_bool<E>(self, _: bool) -> Result<Self::Value, E> {
                Ok(ChoiceDelta::default())
            }
            fn visit_i64<E>(self, _: i64) -> Result<Self::Value, E> {
                Ok(ChoiceDelta::default())
            }
            fn visit_u64<E>(self, _: u64) -> Result<Self::Value, E> {
                Ok(ChoiceDelta::default())
            }
            fn visit_f64<E>(self, _: f64) -> Result<Self::Value, E> {
                Ok(ChoiceDelta::default())
            }
            fn visit_str<E>(self, _: &str) -> Result<Self::Value, E> {
                Ok(ChoiceDelta::default())
            }
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                drain_seq(seq)?;
                Ok(ChoiceDelta::default())
            }
        }
        deserializer.deserialize_any(DeltaVisitor)
    }
}

struct FirstChoice<'a>(ChoiceDelta<'a>);

impl<'de> Deserialize<'de> for FirstChoice<'de> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct ChoiceVisitor;
        impl<'de> Visitor<'de> for ChoiceVisitor {
            type Value = FirstChoice<'de>;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("choice object")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut delta = ChoiceDelta::default();
                while let Some(key) = map.next_key::<BorrowedKey<'de>>()? {
                    if key.0.as_ref() == "delta" {
                        delta = map.next_value::<ChoiceDelta<'de>>()?;
                    } else {
                        let _ = map.next_value::<IgnoredAny>()?;
                    }
                }
                Ok(FirstChoice(delta))
            }
            fn visit_unit<E>(self) -> Result<Self::Value, E> {
                Ok(FirstChoice(ChoiceDelta::default()))
            }
            fn visit_bool<E>(self, _: bool) -> Result<Self::Value, E> {
                Ok(FirstChoice(ChoiceDelta::default()))
            }
            fn visit_i64<E>(self, _: i64) -> Result<Self::Value, E> {
                Ok(FirstChoice(ChoiceDelta::default()))
            }
            fn visit_u64<E>(self, _: u64) -> Result<Self::Value, E> {
                Ok(FirstChoice(ChoiceDelta::default()))
            }
            fn visit_f64<E>(self, _: f64) -> Result<Self::Value, E> {
                Ok(FirstChoice(ChoiceDelta::default()))
            }
            fn visit_str<E>(self, _: &str) -> Result<Self::Value, E> {
                Ok(FirstChoice(ChoiceDelta::default()))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                drain_seq(seq)?;
                Ok(FirstChoice(ChoiceDelta::default()))
            }
        }
        deserializer.deserialize_any(ChoiceVisitor)
    }
}

fn de_first_choice<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<ChoiceDelta<'de>, D::Error> {
    struct ChoicesVisitor;
    impl<'de> Visitor<'de> for ChoicesVisitor {
        type Value = ChoiceDelta<'de>;
        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("choices array")
        }
        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
            let first = seq
                .next_element::<FirstChoice<'de>>()?
                .map(|choice| choice.0)
                .unwrap_or_default();
            drain_seq(seq)?;
            Ok(first)
        }
        fn visit_unit<E>(self) -> Result<Self::Value, E> {
            Ok(ChoiceDelta::default())
        }
        fn visit_bool<E>(self, _: bool) -> Result<Self::Value, E> {
            Ok(ChoiceDelta::default())
        }
        fn visit_i64<E>(self, _: i64) -> Result<Self::Value, E> {
            Ok(ChoiceDelta::default())
        }
        fn visit_u64<E>(self, _: u64) -> Result<Self::Value, E> {
            Ok(ChoiceDelta::default())
        }
        fn visit_f64<E>(self, _: f64) -> Result<Self::Value, E> {
            Ok(ChoiceDelta::default())
        }
        fn visit_str<E>(self, _: &str) -> Result<Self::Value, E> {
            Ok(ChoiceDelta::default())
        }
        fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
            drain_map(map)?;
            Ok(ChoiceDelta::default())
        }
    }
    deserializer.deserialize_any(ChoicesVisitor)
}

#[derive(Default)]
struct GeminiPart<'a> {
    text: Option<Cow<'a, str>>,
    thought: bool,
}

impl<'de> Deserialize<'de> for GeminiPart<'de> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct PartVisitor;
        impl<'de> Visitor<'de> for PartVisitor {
            type Value = GeminiPart<'de>;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("Gemini part object")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut part = GeminiPart::default();
                while let Some(key) = map.next_key::<BorrowedKey<'de>>()? {
                    match key.0.as_ref() {
                        "text" => part.text = map.next_value::<TolerantStr<'de>>()?.0,
                        "thought" => part.thought = map.next_value::<TolerantBool>()?.0,
                        _ => {
                            let _ = map.next_value::<IgnoredAny>()?;
                        }
                    }
                }
                Ok(part)
            }
            fn visit_unit<E>(self) -> Result<Self::Value, E> {
                Ok(GeminiPart::default())
            }
            fn visit_bool<E>(self, _: bool) -> Result<Self::Value, E> {
                Ok(GeminiPart::default())
            }
            fn visit_i64<E>(self, _: i64) -> Result<Self::Value, E> {
                Ok(GeminiPart::default())
            }
            fn visit_u64<E>(self, _: u64) -> Result<Self::Value, E> {
                Ok(GeminiPart::default())
            }
            fn visit_f64<E>(self, _: f64) -> Result<Self::Value, E> {
                Ok(GeminiPart::default())
            }
            fn visit_str<E>(self, _: &str) -> Result<Self::Value, E> {
                Ok(GeminiPart::default())
            }
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                drain_seq(seq)?;
                Ok(GeminiPart::default())
            }
        }
        deserializer.deserialize_any(PartVisitor)
    }
}

impl<'de> Deserialize<'de> for CandidateParts {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct PartsVisitor;
        impl<'de> Visitor<'de> for PartsVisitor {
            type Value = CandidateParts;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("Gemini parts array")
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut out = CandidateParts::default();
                while let Some(part) = seq.next_element::<GeminiPart<'de>>()? {
                    if let Some(t) = part.text
                        && !t.is_empty()
                    {
                        if part.thought {
                            out.reasoning.push_str(&t);
                        } else {
                            out.text.push_str(&t);
                        }
                    }
                }
                Ok(out)
            }
            fn visit_unit<E>(self) -> Result<Self::Value, E> {
                Ok(CandidateParts::default())
            }
            fn visit_bool<E>(self, _: bool) -> Result<Self::Value, E> {
                Ok(CandidateParts::default())
            }
            fn visit_i64<E>(self, _: i64) -> Result<Self::Value, E> {
                Ok(CandidateParts::default())
            }
            fn visit_u64<E>(self, _: u64) -> Result<Self::Value, E> {
                Ok(CandidateParts::default())
            }
            fn visit_f64<E>(self, _: f64) -> Result<Self::Value, E> {
                Ok(CandidateParts::default())
            }
            fn visit_str<E>(self, _: &str) -> Result<Self::Value, E> {
                Ok(CandidateParts::default())
            }
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
                drain_map(map)?;
                Ok(CandidateParts::default())
            }
        }
        deserializer.deserialize_any(PartsVisitor)
    }
}

struct CandidateContent(CandidateParts);

impl<'de> Deserialize<'de> for CandidateContent {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct ContentVisitor;
        impl<'de> Visitor<'de> for ContentVisitor {
            type Value = CandidateContent;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("Gemini content object")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut parts = CandidateParts::default();
                while let Some(key) = map.next_key::<BorrowedKey<'de>>()? {
                    if key.0.as_ref() == "parts" {
                        parts = map.next_value::<CandidateParts>()?;
                    } else {
                        let _ = map.next_value::<IgnoredAny>()?;
                    }
                }
                Ok(CandidateContent(parts))
            }
            fn visit_unit<E>(self) -> Result<Self::Value, E> {
                Ok(CandidateContent(CandidateParts::default()))
            }
            fn visit_bool<E>(self, _: bool) -> Result<Self::Value, E> {
                Ok(CandidateContent(CandidateParts::default()))
            }
            fn visit_i64<E>(self, _: i64) -> Result<Self::Value, E> {
                Ok(CandidateContent(CandidateParts::default()))
            }
            fn visit_u64<E>(self, _: u64) -> Result<Self::Value, E> {
                Ok(CandidateContent(CandidateParts::default()))
            }
            fn visit_f64<E>(self, _: f64) -> Result<Self::Value, E> {
                Ok(CandidateContent(CandidateParts::default()))
            }
            fn visit_str<E>(self, _: &str) -> Result<Self::Value, E> {
                Ok(CandidateContent(CandidateParts::default()))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                drain_seq(seq)?;
                Ok(CandidateContent(CandidateParts::default()))
            }
        }
        deserializer.deserialize_any(ContentVisitor)
    }
}

struct FirstCandidate(CandidateParts);

impl<'de> Deserialize<'de> for FirstCandidate {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct CandidateVisitor;
        impl<'de> Visitor<'de> for CandidateVisitor {
            type Value = FirstCandidate;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("Gemini candidate object")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut parts = CandidateParts::default();
                while let Some(key) = map.next_key::<BorrowedKey<'de>>()? {
                    if key.0.as_ref() == "content" {
                        parts = map.next_value::<CandidateContent>()?.0;
                    } else {
                        let _ = map.next_value::<IgnoredAny>()?;
                    }
                }
                Ok(FirstCandidate(parts))
            }
            fn visit_unit<E>(self) -> Result<Self::Value, E> {
                Ok(FirstCandidate(CandidateParts::default()))
            }
            fn visit_bool<E>(self, _: bool) -> Result<Self::Value, E> {
                Ok(FirstCandidate(CandidateParts::default()))
            }
            fn visit_i64<E>(self, _: i64) -> Result<Self::Value, E> {
                Ok(FirstCandidate(CandidateParts::default()))
            }
            fn visit_u64<E>(self, _: u64) -> Result<Self::Value, E> {
                Ok(FirstCandidate(CandidateParts::default()))
            }
            fn visit_f64<E>(self, _: f64) -> Result<Self::Value, E> {
                Ok(FirstCandidate(CandidateParts::default()))
            }
            fn visit_str<E>(self, _: &str) -> Result<Self::Value, E> {
                Ok(FirstCandidate(CandidateParts::default()))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                drain_seq(seq)?;
                Ok(FirstCandidate(CandidateParts::default()))
            }
        }
        deserializer.deserialize_any(CandidateVisitor)
    }
}

fn de_first_candidate<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<CandidateParts, D::Error> {
    struct CandidatesVisitor;
    impl<'de> Visitor<'de> for CandidatesVisitor {
        type Value = CandidateParts;
        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("Gemini candidates array")
        }
        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
            let first = seq
                .next_element::<FirstCandidate>()?
                .map(|c| c.0)
                .unwrap_or_default();
            drain_seq(seq)?;
            Ok(first)
        }
        fn visit_unit<E>(self) -> Result<Self::Value, E> {
            Ok(CandidateParts::default())
        }
        fn visit_bool<E>(self, _: bool) -> Result<Self::Value, E> {
            Ok(CandidateParts::default())
        }
        fn visit_i64<E>(self, _: i64) -> Result<Self::Value, E> {
            Ok(CandidateParts::default())
        }
        fn visit_u64<E>(self, _: u64) -> Result<Self::Value, E> {
            Ok(CandidateParts::default())
        }
        fn visit_f64<E>(self, _: f64) -> Result<Self::Value, E> {
            Ok(CandidateParts::default())
        }
        fn visit_str<E>(self, _: &str) -> Result<Self::Value, E> {
            Ok(CandidateParts::default())
        }
        fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
            drain_map(map)?;
            Ok(CandidateParts::default())
        }
    }
    deserializer.deserialize_any(CandidatesVisitor)
}

/// Extracts `text` from a Gemini Interactions `ThoughtSummaryDelta.content` block when its
/// `type` is `"text"` (or omitted), tolerating non-text blocks and non-object JSON values.
struct TolerantContentText<'a>(Option<Cow<'a, str>>);

impl<'de> Deserialize<'de> for TolerantContentText<'de> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct ContentTextVisitor;
        impl<'de> Visitor<'de> for ContentTextVisitor {
            type Value = TolerantContentText<'de>;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("optional text content block")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut kind = None;
                let mut text = None;
                while let Some(key) = map.next_key::<BorrowedKey<'de>>()? {
                    match key.0.as_ref() {
                        "type" => kind = map.next_value::<TolerantStr<'de>>()?.0,
                        "text" => text = map.next_value::<TolerantStr<'de>>()?.0,
                        _ => {
                            let _ = map.next_value::<IgnoredAny>()?;
                        }
                    }
                }
                let text = if kind.as_deref().is_none_or(|k| k == "text") {
                    text
                } else {
                    None
                };
                Ok(TolerantContentText(text))
            }
            fn visit_unit<E>(self) -> Result<Self::Value, E> {
                Ok(TolerantContentText(None))
            }
            fn visit_bool<E>(self, _: bool) -> Result<Self::Value, E> {
                Ok(TolerantContentText(None))
            }
            fn visit_i64<E>(self, _: i64) -> Result<Self::Value, E> {
                Ok(TolerantContentText(None))
            }
            fn visit_u64<E>(self, _: u64) -> Result<Self::Value, E> {
                Ok(TolerantContentText(None))
            }
            fn visit_f64<E>(self, _: f64) -> Result<Self::Value, E> {
                Ok(TolerantContentText(None))
            }
            fn visit_str<E>(self, _: &str) -> Result<Self::Value, E> {
                Ok(TolerantContentText(None))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                drain_seq(seq)?;
                Ok(TolerantContentText(None))
            }
        }
        deserializer.deserialize_any(ContentTextVisitor)
    }
}

fn de_top_delta<'de, D: Deserializer<'de>>(deserializer: D) -> Result<TopDelta<'de>, D::Error> {
    struct TopDeltaVisitor;
    impl<'de> Visitor<'de> for TopDeltaVisitor {
        type Value = TopDelta<'de>;
        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("delta string or object")
        }
        fn visit_borrowed_str<E>(self, v: &'de str) -> Result<Self::Value, E> {
            Ok(TopDelta::Text(Cow::Borrowed(v)))
        }
        fn visit_str<E>(self, v: &str) -> Result<Self::Value, E> {
            Ok(TopDelta::Text(Cow::Owned(v.to_owned())))
        }
        fn visit_string<E>(self, v: String) -> Result<Self::Value, E> {
            Ok(TopDelta::Text(Cow::Owned(v)))
        }
        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
            let mut kind = None;
            let mut text = None;
            let mut thinking = None;
            let mut content_text = None;
            while let Some(key) = map.next_key::<BorrowedKey<'de>>()? {
                match key.0.as_ref() {
                    "type" => kind = map.next_value::<TolerantStr<'de>>()?.0,
                    "text" => text = map.next_value::<TolerantStr<'de>>()?.0,
                    "thinking" => thinking = map.next_value::<TolerantStr<'de>>()?.0,
                    "content" => content_text = map.next_value::<TolerantContentText<'de>>()?.0,
                    _ => {
                        let _ = map.next_value::<IgnoredAny>()?;
                    }
                }
            }
            if kind.is_none() && text.is_none() && thinking.is_none() && content_text.is_none() {
                Ok(TopDelta::None)
            } else {
                Ok(TopDelta::Obj {
                    kind,
                    text,
                    thinking,
                    content_text,
                })
            }
        }
        fn visit_unit<E>(self) -> Result<Self::Value, E> {
            Ok(TopDelta::None)
        }
        fn visit_bool<E>(self, _: bool) -> Result<Self::Value, E> {
            Ok(TopDelta::None)
        }
        fn visit_i64<E>(self, _: i64) -> Result<Self::Value, E> {
            Ok(TopDelta::None)
        }
        fn visit_u64<E>(self, _: u64) -> Result<Self::Value, E> {
            Ok(TopDelta::None)
        }
        fn visit_f64<E>(self, _: f64) -> Result<Self::Value, E> {
            Ok(TopDelta::None)
        }
        fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
            drain_seq(seq)?;
            Ok(TopDelta::None)
        }
    }
    deserializer.deserialize_any(TopDeltaVisitor)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ev(event: Option<&str>, data: &str) -> SseEvent {
        SseEvent {
            event: event.map(str::to_string),
            data: data.to_string(),
        }
    }

    #[test]
    fn detects_sse_and_ndjson_content_types() {
        assert!(is_sse(Some("text/event-stream")));
        assert!(is_sse(Some("text/event-stream; charset=utf-8")));
        assert!(is_sse(Some("Text/Event-Stream")));
        assert!(is_sse(Some("application/x-ndjson")));
        assert!(is_sse(Some("application/x-ndjson; charset=utf-8")));
        assert!(is_sse(Some("application/ndjson")));
        assert!(is_sse(Some("application/jsonl")));
        assert!(!is_sse(Some("application/json")));
        assert!(!is_sse(None));

        assert!(is_ndjson(Some("application/x-ndjson")));
        assert!(is_ndjson(Some("Application/X-NDJSON; charset=utf-8")));
        assert!(is_ndjson(Some("application/ndjson")));
        assert!(is_ndjson(Some("application/jsonl")));
        assert!(!is_ndjson(Some("text/event-stream")));
        assert!(!is_ndjson(Some("application/json")));
        assert!(!is_ndjson(None));
    }

    #[test]
    fn parses_basic_events() {
        let mut p = SseParser::new();
        let events = p.push(b"data: hello\n\ndata: world\n\n");
        assert_eq!(events, vec![ev(None, "hello"), ev(None, "world")]);
    }

    #[test]
    fn joins_multi_line_data_and_reads_event_field() {
        let mut p = SseParser::new();
        let events = p.push(b"event: message_start\ndata: {\"a\":\ndata: 1}\n\n");
        assert_eq!(events, vec![ev(Some("message_start"), "{\"a\":\n1}")]);
        // `event` field must not leak into the following event.
        assert_eq!(p.push(b"data: x\n\n"), vec![ev(None, "x")]);
    }

    #[test]
    fn handles_crlf_comments_and_unknown_fields() {
        let mut p = SseParser::new();
        let events = p.push(b": keep-alive\r\nid: 7\r\nretry: 100\r\ndata: hi\r\n\r\n");
        assert_eq!(events, vec![ev(None, "hi")]);
    }

    #[test]
    fn survives_arbitrary_chunk_boundaries() {
        // Feeding 3 bytes at a time splits field names, multi-byte UTF-8 chars, and blank lines.
        let stream = "event: delta\ndata: 你好\n\ndata: 世界\ndata: !\n\n".as_bytes();
        let whole = parse_all(stream);
        let mut p = SseParser::new();
        let mut chunked = Vec::new();
        for c in stream.chunks(3) {
            chunked.extend(p.push(c));
        }
        chunked.extend(p.finish());
        assert_eq!(whole, chunked);
        assert_eq!(whole[0], ev(Some("delta"), "你好"));
        assert_eq!(whole[1], ev(None, "世界\n!"));
    }

    #[test]
    fn data_without_space_and_bare_field_names() {
        let mut p = SseParser::new();
        // No space after colon; bare `data` line acts as an empty data line.
        let events = p.push(b"data:tight\ndata\n\n");
        assert_eq!(events, vec![ev(None, "tight\n")]);
    }

    #[test]
    fn finish_flushes_unterminated_event() {
        let mut p = SseParser::new();
        assert!(p.push(b"data: tail").is_empty());
        assert_eq!(p.finish(), Some(ev(None, "tail")));
        // Calling `finish` a second time must not re-emit the event.
        assert_eq!(p.finish(), None);
    }

    #[test]
    fn empty_event_dispatches_nothing() {
        let mut p = SseParser::new();
        assert!(p.push(b"event: ping\n\n: comment\n\n").is_empty());
    }

    #[test]
    fn empty_data_lines_still_dispatch_and_join_newlines() {
        let mut p = SseParser::new();
        let events = p.push(b"data:\n\ndata:\ndata:\n\n");
        assert_eq!(events, vec![ev(None, ""), ev(None, "\n")]);
    }

    #[test]
    fn parses_ndjson_lines_across_chunk_boundaries_and_finish() {
        let ndjson = concat!(
            r#"{"model":"llama3","message":{"role":"assistant","content":"你好"},"done":false}"#,
            "\n",
            r#"{"model":"llama3","message":{"role":"assistant","content":"!"},"done":true}"#,
        );
        let whole = parse_all(ndjson.as_bytes());
        assert_eq!(whole.len(), 2);

        let mut p = SseParser::new();
        let mut chunked = Vec::new();
        for c in ndjson.as_bytes().chunks(5) {
            chunked.extend(p.push(c));
        }
        chunked.extend(p.finish());
        assert_eq!(whole, chunked);
        assert_eq!(
            whole[0],
            ev(
                None,
                r#"{"model":"llama3","message":{"role":"assistant","content":"你好"},"done":false}"#
            )
        );
        assert_eq!(
            whole[1],
            ev(
                None,
                r#"{"model":"llama3","message":{"role":"assistant","content":"!"},"done":true}"#
            )
        );
    }

    #[test]
    fn assembles_openai_chat_deltas() {
        let mut s = LlmStream::new();
        assert!(s.push(&ev(None, r#"{"choices":[{"delta":{"content":"Hel"}}]}"#)));
        assert!(s.push(&ev(None, r#"{"choices":[{"delta":{"content":"lo"}}]}"#)));
        // Final chunk: empty choices with usage totals.
        assert!(!s.push(&ev(
            None,
            r#"{"choices":[],"usage":{"prompt_tokens":12,"completion_tokens":34}}"#
        )));
        assert!(!s.push(&ev(None, "[DONE]")));
        assert_eq!(s.text, "Hello");
        assert!(s.reasoning.is_empty());
        assert_eq!(s.display_markdown(), "Hello");
        assert_eq!(s.usage.input_tokens, Some(12));
        assert_eq!(s.usage.output_tokens, Some(34));
        assert_eq!(s.usage.reasoning_tokens, None);
    }

    #[test]
    fn assembles_openai_responses_deltas() {
        let mut s = LlmStream::new();
        assert!(s.push(&ev(
            Some("response.reasoning_summary_text.delta"),
            r#"{"type":"response.reasoning_summary_text.delta","delta":"Plan\n\nExecute"}"#
        )));
        assert!(s.push(&ev(
            Some("response.output_text.delta"),
            r#"{"type":"response.output_text.delta","delta":"Hi"}"#
        )));
        assert!(!s.push(&ev(
            Some("response.completed"),
            r#"{"type":"response.completed","response":{"usage":{"input_tokens":5,"output_tokens":7,"output_tokens_details":{"reasoning_tokens":3}}}}"#
        )));
        assert_eq!(s.reasoning, "Plan\n\nExecute");
        assert_eq!(s.text, "Hi");
        assert_eq!(
            s.display_markdown(),
            "> **Thinking**\n>\n> Plan\n>\n> Execute\n\nHi"
        );
        assert_eq!(
            s.usage,
            Usage {
                input_tokens: Some(5),
                output_tokens: Some(7),
                reasoning_tokens: Some(3),
            }
        );
    }

    #[test]
    fn display_markdown_handles_reasoning_only_stream() {
        let mut s = LlmStream::new();
        assert!(s.push(&ev(
            None,
            r#"{"choices":[{"delta":{"reasoning_content":"Just thinking"}}]}"#
        )));
        assert!(!s.has_text());
        assert!(s.has_reasoning());
        assert!(s.has_content());
        assert_eq!(s.display_markdown(), "> **Thinking**\n>\n> Just thinking");
    }

    #[test]
    fn assembles_anthropic_deltas_and_split_usage() {
        let mut s = LlmStream::new();
        assert!(!s.push(&ev(
            Some("message_start"),
            r#"{"type":"message_start","message":{"usage":{"input_tokens":9,"output_tokens":1}}}"#
        )));
        assert!(s.push(&ev(
            Some("content_block_delta"),
            r#"{"type":"content_block_delta","delta":{"type":"text_delta","text":"喵"}}"#
        )));
        assert!(!s.push(&ev(
            Some("message_delta"),
            r#"{"type":"message_delta","usage":{"output_tokens":42}}"#
        )));
        assert_eq!(s.text, "喵");
        assert_eq!(s.usage.input_tokens, Some(9));
        assert_eq!(s.usage.output_tokens, Some(42));
    }

    #[test]
    fn assembles_anthropic_thinking_and_text_deltas() {
        let mut s = LlmStream::new();
        assert!(s.push(&ev(
            Some("content_block_delta"),
            r#"{"type":"content_block_delta","delta":{"type":"thinking_delta","thinking":"Step 1\n"}}"#
        )));
        assert!(s.push(&ev(
            Some("content_block_delta"),
            r#"{"type":"content_block_delta","delta":{"type":"thinking_delta","thinking":"Step 2"}}"#
        )));
        // Signature and tool-input deltas must be ignored.
        assert!(!s.push(&ev(
            Some("content_block_delta"),
            r#"{"type":"content_block_delta","delta":{"type":"signature_delta","signature":"abc"}}"#
        )));
        assert!(!s.push(&ev(
            Some("content_block_delta"),
            r#"{"type":"content_block_delta","delta":{"type":"input_json_delta","partial_json":"{}"}}"#
        )));
        assert!(s.push(&ev(
            Some("content_block_delta"),
            r#"{"type":"content_block_delta","delta":{"type":"text_delta","text":"Final answer"}}"#
        )));
        assert_eq!(s.reasoning, "Step 1\nStep 2");
        assert_eq!(s.text, "Final answer");
        assert!(s.has_reasoning());
        assert!(s.has_text());
        assert!(s.has_content());
        assert_eq!(
            s.display_markdown(),
            "> **Thinking**\n>\n> Step 1\n> Step 2\n\nFinal answer"
        );
    }

    #[test]
    fn assembles_deepseek_and_openai_reasoning_deltas() {
        let mut s = LlmStream::new();
        assert!(s.push(&ev(
            None,
            r#"{"choices":[{"delta":{"role":"assistant","reasoning_content":"Let me "}}]}"#
        )));
        // OpenRouter-style `reasoning` field.
        assert!(s.push(&ev(
            None,
            r#"{"choices":[{"delta":{"reasoning":"check."}}]}"#
        )));
        // When both keys are mirrored in the same chunk, prefer `reasoning_content` without duplicating.
        assert!(s.push(&ev(
            None,
            r#"{"choices":[{"delta":{"reasoning_content":" Done.","reasoning":" Done."}}]}"#
        )));
        assert!(s.push(&ev(None, r#"{"choices":[{"delta":{"content":"42"}}]}"#)));
        assert!(!s.push(&ev(
            None,
            r#"{"choices":[],"usage":{"prompt_tokens":10,"completion_tokens":30,"completion_tokens_details":{"reasoning_tokens":20}}}"#
        )));
        assert_eq!(s.reasoning, "Let me check. Done.");
        assert_eq!(s.text, "42");
        assert_eq!(
            s.usage,
            Usage {
                input_tokens: Some(10),
                output_tokens: Some(30),
                reasoning_tokens: Some(20),
            }
        );
    }

    #[test]
    fn assembles_gemini_sse_with_thoughts_and_usage_metadata() {
        let mut s = LlmStream::new();
        // Chunk with a thought part followed by a normal part; second candidate must be ignored.
        assert!(s.push(&ev(
            None,
            r#"{"candidates":[{"content":{"role":"model","parts":[{"text":"Thinking...","thought":true}]},"index":0},{"content":{"parts":[{"text":"ignored"}]},"index":1}],"usageMetadata":{"promptTokenCount":15,"thoughtsTokenCount":40}}"#
        )));
        // Mixed chunk containing both thought and answer parts.
        let mixed = s.push_delta(&ev(
            None,
            r#"{"candidates":[{"content":{"role":"model","parts":[{"text":" done.","thought":true},{"text":"Hello "},{"text":"Gemini!","thought":false}]}}],"usageMetadata":{"promptTokenCount":15,"candidatesTokenCount":25,"thoughtsTokenCount":120,"totalTokenCount":160}}"#,
        ));
        assert!(mixed.has_reasoning);
        assert!(mixed.has_text);
        assert_eq!(s.reasoning, "Thinking... done.");
        assert_eq!(s.text, "Hello Gemini!");
        assert_eq!(
            s.usage,
            Usage {
                input_tokens: Some(15),
                output_tokens: Some(25),
                reasoning_tokens: Some(120),
            }
        );
    }

    #[test]
    fn assembles_gemini_interactions_sse_with_thoughts_and_usage() {
        let mut s = LlmStream::new();
        assert!(!s.push(&ev(
            Some("interaction.created"),
            r#"{"interaction":{"id":"v1_abc","status":"in_progress","object":"interaction","model":"gemini-4-hydrogen"},"event_type":"interaction.created"}"#
        )));
        assert!(!s.push(&ev(
            Some("step.start"),
            r#"{"index":0,"step":{"type":"thought"},"event_type":"step.start"}"#
        )));
        let thought = s.push_delta(&ev(
            Some("step.delta"),
            r#"{"index":0,"delta":{"type":"thought_summary","content":{"type":"text","text":"Plan step 1. "}},"event_type":"step.delta"}"#,
        ));
        assert!(thought.has_reasoning);
        assert!(!thought.has_text);
        // Image thought summaries, encrypted thought signatures, and tool argument deltas must be ignored.
        assert!(!s.push(&ev(
            Some("step.delta"),
            r#"{"index":0,"delta":{"type":"thought_summary","content":{"type":"image","data":"AAAA"}},"event_type":"step.delta"}"#
        )));
        assert!(!s.push(&ev(
            Some("step.delta"),
            r#"{"index":0,"delta":{"type":"thought_signature","signature":"EvEF..."},"event_type":"step.delta"}"#
        )));
        assert!(!s.push(&ev(
            Some("step.delta"),
            r#"{"index":0,"delta":{"type":"arguments_delta","arguments":"{\"q\":\"429\"}"},"event_type":"step.delta"}"#
        )));
        assert!(!s.push(&ev(
            Some("step.stop"),
            r#"{"index":0,"event_type":"step.stop","usage":{"total_input_tokens":10,"total_output_tokens":0,"total_thought_tokens":20}}"#
        )));
        assert!(!s.push(&ev(
            Some("step.start"),
            r#"{"index":1,"step":{"type":"model_output"},"event_type":"step.start"}"#
        )));
        let text1 = s.push_delta(&ev(
            Some("step.delta"),
            r#"{"index":1,"delta":{"type":"text","text":"HTTP 429 "},"metadata":{"total_usage":{"total_input_tokens":11,"total_output_tokens":5,"total_thought_tokens":49}},"event_type":"step.delta"}"#,
        ));
        assert!(text1.has_text);
        assert!(!text1.has_reasoning);
        assert_eq!(s.usage.output_tokens, Some(5));
        assert!(s.push(&ev(
            Some("step.delta"),
            r#"{"index":1,"delta":{"type":"text","text":"Too Many Requests."},"event_type":"step.delta"}"#
        )));
        assert!(!s.push(&ev(
            Some("interaction.completed"),
            r#"{"interaction":{"id":"v1_abc","status":"completed","usage":{"total_input_tokens":11,"total_output_tokens":23,"total_thought_tokens":49,"total_tokens":83}},"event_type":"interaction.completed"}"#
        )));
        assert!(!s.push(&ev(Some("done"), "[DONE]")));

        assert_eq!(s.reasoning, "Plan step 1. ");
        assert_eq!(s.text, "HTTP 429 Too Many Requests.");
        assert_eq!(
            s.usage,
            Usage {
                input_tokens: Some(11),
                output_tokens: Some(23),
                reasoning_tokens: Some(49),
            }
        );
    }

    #[test]
    fn assembles_ollama_chat_and_generate_ndjson() {
        let chat_ndjson = concat!(
            r#"{"model":"deepseek-r1","message":{"role":"assistant","content":"","thinking":"Plan: "},"done":false}"#,
            "\n",
            r#"{"model":"deepseek-r1","message":{"role":"assistant","content":"Hi ","thinking":"ok"},"done":false}"#,
            "\n",
            r#"{"model":"deepseek-r1","message":{"role":"assistant","content":"there"},"done":true,"prompt_eval_count":14,"eval_count":9}"#,
            "\n",
        );
        let mut chat = LlmStream::new();
        for event in parse_all(chat_ndjson.as_bytes()) {
            chat.push(&event);
        }
        assert_eq!(chat.reasoning, "Plan: ok");
        assert_eq!(chat.text, "Hi there");
        assert_eq!(chat.usage.input_tokens, Some(14));
        assert_eq!(chat.usage.output_tokens, Some(9));

        let gen_ndjson = concat!(
            r#"{"model":"qwen3","response":"","thinking":"hmm","done":false}"#,
            "\n",
            r#"{"model":"qwen3","response":"Hello ","done":false}"#,
            "\n",
            r#"{"model":"qwen3","response":"world","done":true,"prompt_eval_count":8,"eval_count":4}"#,
        );
        let mut generate = LlmStream::new();
        for event in parse_all(gen_ndjson.as_bytes()) {
            generate.push(&event);
        }
        assert_eq!(generate.reasoning, "hmm");
        assert_eq!(generate.text, "Hello world");
        assert_eq!(generate.usage.input_tokens, Some(8));
        assert_eq!(generate.usage.output_tokens, Some(4));
    }

    #[test]
    fn unknown_payloads_are_skipped() {
        let mut s = LlmStream::new();
        assert!(!s.push(&ev(None, "not json")));
        assert!(!s.push(&ev(None, r#"{"jsonrpc":"2.0","result":{}}"#)));
        assert!(!s.push(&ev(None, r#"{"choices":[{"delta":{"content":""}}]}"#)));
        assert!(!s.has_text());
        assert!(!s.has_reasoning());
        assert!(!s.has_content());
        assert!(s.usage.is_empty());
    }

    #[test]
    fn zero_dom_parser_handles_escapes_extra_choices_thinking_and_mismatched_types() {
        let mut s = LlmStream::new();
        // Escaped quotes, newlines, and unicode escapes in OpenAI delta + ignored second choice.
        assert!(s.push(&ev(
            None,
            r#"{"id":"cmpl-1","choices":[{"index":0,"delta":{"role":"assistant","content":"line1\n\"quoted\"\u0021"}},{"index":1,"delta":{"content":"ignored"}}]}"#
        )));
        // Anthropic thinking delta is captured in `reasoning` without altering `text`.
        assert!(s.push(&ev(
            Some("content_block_delta"),
            r#"{"type":"content_block_delta","delta":{"type":"thinking_delta","thinking":"secret"}}"#
        )));
        // OpenAI Responses delta with escape sequence.
        assert!(s.push(&ev(
            Some("response.output_text.delta"),
            r#"{"type":"response.output_text.delta","delta":" -> \tOK"}"#
        )));
        // Mismatched field types on unrelated keys must not break usage extraction.
        assert!(!s.push(&ev(
            None,
            r#"{"choices":"unexpected","candidates":123,"delta":{"content":123},"type":456,"event_type":789,"interaction":"bad","metadata":[1,2],"message":"not-obj","usageMetadata":"bad","usage":{"prompt_tokens":10,"completion_tokens":20,"extra":{"nested":[1,2]}}}"#
        )));
        // Non-object JSON values are safely ignored.
        assert!(!s.push(&ev(None, "[1,2,3]")));
        assert!(!s.push(&ev(None, "null")));
        assert_eq!(s.text, "line1\n\"quoted\"! -> \tOK");
        assert_eq!(s.reasoning, "secret");
        assert_eq!(s.usage.input_tokens, Some(10));
        assert_eq!(s.usage.output_tokens, Some(20));
    }

    #[test]
    fn fragmented_long_line_scans_linearly_and_preserves_utf8_crlf_and_eof() {
        let build_payload = |repeat: usize| {
            let mut body = Vec::new();
            body.extend_from_slice(b"data: ");
            for _ in 0..repeat {
                body.extend_from_slice("你好🚀".as_bytes());
            }
            body.extend_from_slice(b"\r\n\r\ndata: tail-no-newline");
            body
        };

        let small = build_payload(200);
        let double = build_payload(400);

        let parse_chunked = |input: &[u8]| {
            let mut p = SseParser::new();
            let mut events = Vec::new();
            // Chunk size 5 intentionally splits multi-byte UTF-8 sequences and CRLF pairs.
            for chunk in input.chunks(5) {
                events.extend(p.push(chunk));
            }
            events.extend(p.finish());
            (events, p.bytes_scanned)
        };

        let (small_events, small_scanned) = parse_chunked(&small);
        let (double_events, double_scanned) = parse_chunked(&double);

        // Exact O(n): every input byte is scanned once regardless of chunk fragmentation.
        assert_eq!(small_scanned, small.len());
        assert_eq!(double_scanned, double.len());
        assert_eq!(small_events, parse_all(&small));
        assert_eq!(double_events, parse_all(&double));
        assert_eq!(small_events.len(), 2);
        assert_eq!(small_events[1].data, "tail-no-newline");
        assert!(small_events[0].data.starts_with("你好🚀"));
    }

    #[test]
    fn parse_all_cancellable_matches_parse_all_and_respects_cancel() {
        let mut body = Vec::new();
        for i in 0..20_000 {
            body.extend_from_slice(format!("data: {{\"n\":{i}}}\n\n").as_bytes());
        }
        assert!(body.len() > PARSE_ALL_CHUNK_BYTES);

        let full = parse_all_cancellable(&body, || false).expect("not cancelled");
        assert_eq!(full, parse_all(&body));

        let mut checks = 0usize;
        let cancelled = parse_all_cancellable(&body, || {
            checks += 1;
            checks >= 2
        });
        assert!(cancelled.is_none());
    }

    #[test]
    fn oversized_unterminated_line_is_bounded_and_stream_recovers() {
        let mut p = SseParser::new();
        let chunk = vec![b'a'; 1024 * 1024];
        for _ in 0..17 {
            assert!(p.push(&chunk).is_empty());
        }
        assert!(p.discarding_line);
        assert!(p.buf.is_empty());
        // Once a newline arrives, the oversized line is dropped and the next event parses cleanly.
        let events = p.push(b"\ndata: recovered\n\n");
        assert!(!p.discarding_line);
        assert_eq!(events, vec![ev(None, "recovered")]);
    }
}
