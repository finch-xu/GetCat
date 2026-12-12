//! SSE（text/event-stream）增量解析与大模型流的 delta 拼装。
//!
//! 解析器面向"逐 chunk 到达"的输入：chunk 的切口可能落在行中间甚至
//! 多字节字符中间，所以内部按字节缓冲，凑齐整行才解码。拼装器识别
//! 三种主流大模型流格式（OpenAI Chat Completions / OpenAI Responses /
//! Anthropic Messages），从事件里抽出增量文本与 token 用量。

use std::borrow::Cow;
use std::fmt;

use serde::Deserialize;
use serde::de::{Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};

/// Content-Type 是否为 SSE。参数是完整的头值（可带 `; charset=utf-8` 参数）。
pub fn is_sse(content_type: Option<&str>) -> bool {
    content_type
        .and_then(|ct| ct.split(';').next())
        .map(str::trim)
        .is_some_and(|mime| mime.eq_ignore_ascii_case("text/event-stream"))
}

/// 一个已派发的 SSE 事件。`id` / `retry` 字段对展示无用，解析时忽略。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SseEvent {
    /// `event:` 字段；未指定时为 None（规范默认 "message"，展示层自行决定怎么标）。
    pub event: Option<String>,
    /// `data:` 各行以 `\n` 连接后的结果。
    pub data: String,
}

/// 增量 SSE 解析器：`push` 喂入任意切分的字节，返回本次凑齐的完整事件。
///
/// 行界按 `\n` 切（`\r\n` 会剥掉尾部 `\r`）；纯 `\r` 行尾在真实服务里
/// 几乎不存在，不支持。非 UTF-8 字节按 lossy 处理，不会让整个流失败。
#[derive(Debug, Default)]
pub struct SseParser {
    /// 尚未凑齐一行的字节余量。
    buf: Vec<u8>,
    event: Option<String>,
    data: String,
    has_data: bool,
}

impl SseParser {
    pub fn new() -> SseParser {
        SseParser::default()
    }

    pub fn push(&mut self, bytes: &[u8]) -> Vec<SseEvent> {
        self.buf.extend_from_slice(bytes);
        let mut out = Vec::new();
        let mut start = 0;
        while let Some(pos) = memchr::memchr(b'\n', &self.buf[start..]) {
            let mut line_end = start + pos;
            if line_end > start && self.buf[line_end - 1] == b'\r' {
                line_end -= 1;
            }
            let line = String::from_utf8_lossy(&self.buf[start..line_end]);
            let ev = take_line(&mut self.event, &mut self.data, &mut self.has_data, &line);
            start += pos + 1;
            if let Some(ev) = ev {
                out.push(ev);
            }
        }
        if start == self.buf.len() {
            self.buf.clear();
        } else if start > 0 {
            self.buf.drain(..start);
        }
        out
    }

    /// 流结束：按规范未以空行收尾的事件应当丢弃，但真实服务偶尔漏掉最后
    /// 一个空行，宽容地把残留 data 也派发出来。
    pub fn finish(&mut self) -> Option<SseEvent> {
        if !self.buf.is_empty() {
            let line = String::from_utf8_lossy(&self.buf);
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
    // `:` 开头是注释（常被用作 keep-alive）
    let (field, value) = match line.split_once(':') {
        Some((f, v)) => (f, v.strip_prefix(' ').unwrap_or(v)),
        None => (line, ""),
    };
    match field {
        "data" => {
            if *has_data {
                data.push('\n');
            } else {
                *has_data = true;
            }
            data.push_str(value);
        }
        "event" => *event = Some(value.to_string()),
        // id / retry / 注释（field 为空）/ 未知字段：忽略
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

/// 一次性解析整份响应体（Done 视图的重放路径）。
pub fn parse_all(body: &[u8]) -> Vec<SseEvent> {
    let mut parser = SseParser::new();
    let mut events = parser.push(body);
    events.extend(parser.finish());
    events
}

/// 大模型流的 token 用量。两个字段独立可缺：Anthropic 的 input 在
/// message_start、output 在 message_delta，OpenAI 全在末块。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Usage {
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
}

impl Usage {
    pub fn is_empty(&self) -> bool {
        self.input_tokens.is_none() && self.output_tokens.is_none()
    }
}

/// delta 拼装器：把大模型流的增量文本事件拼成完整回复，顺带收集 usage。
///
/// 识别不了的事件（非 JSON、别家格式）静默跳过——拼不出文本时
/// `text` 为空，展示层退回事件视图。
#[derive(Debug, Default)]
pub struct LlmStream {
    pub text: String,
    pub usage: Usage,
}

impl LlmStream {
    pub fn new() -> LlmStream {
        LlmStream::default()
    }

    /// 喂入一个事件；返回它是否携带了非空的增量文本（TTFT 以此为准）。
    pub fn push(&mut self, event: &SseEvent) -> bool {
        if event.data == "[DONE]" {
            return false;
        }
        let Ok(payload) = serde_json::from_str::<SsePayload<'_>>(&event.data) else {
            return false;
        };
        for u in [payload.usage, payload.response, payload.message]
            .into_iter()
            .flatten()
        {
            if let Some(n) = u.prompt_tokens.or(u.input_tokens) {
                self.usage.input_tokens = Some(n);
            }
            if let Some(n) = u.completion_tokens.or(u.output_tokens) {
                self.usage.output_tokens = Some(n);
            }
        }
        let delta = payload.choices.or(match payload.kind.as_deref() {
            Some("response.output_text.delta") => match payload.delta {
                TopDelta::Text(s) => Some(s),
                _ => None,
            },
            Some("content_block_delta") => match payload.delta {
                TopDelta::ObjText(s) => Some(s),
                _ => None,
            },
            _ => None,
        });
        match delta {
            Some(d) if !d.is_empty() => {
                self.text.push_str(&d);
                true
            }
            _ => false,
        }
    }

    pub fn has_text(&self) -> bool {
        !self.text.is_empty()
    }
}

/// Minimal zero-DOM representation of supported LLM SSE event payloads.
/// Unknown keys are skipped via `serde`, and mismatched field types are tolerated silently so
/// non-LLM JSON events never fail parsing of valid sibling fields.
#[derive(Default, Deserialize)]
#[serde(default)]
struct SsePayload<'a> {
    #[serde(borrow, deserialize_with = "de_first_choice_content")]
    choices: Option<Cow<'a, str>>,
    #[serde(rename = "type", borrow, deserialize_with = "de_opt_str")]
    kind: Option<Cow<'a, str>>,
    #[serde(borrow, deserialize_with = "de_top_delta")]
    delta: TopDelta<'a>,
    #[serde(deserialize_with = "de_opt_usage")]
    usage: Option<UsageFields>,
    #[serde(deserialize_with = "de_opt_usage_holder")]
    response: Option<UsageFields>,
    #[serde(deserialize_with = "de_opt_usage_holder")]
    message: Option<UsageFields>,
}

#[derive(Default, Clone, Copy)]
struct UsageFields {
    prompt_tokens: Option<u64>,
    input_tokens: Option<u64>,
    completion_tokens: Option<u64>,
    output_tokens: Option<u64>,
}

#[derive(Default)]
enum TopDelta<'a> {
    #[default]
    None,
    /// OpenAI Responses: `"delta": "text"`
    Text(Cow<'a, str>),
    /// Anthropic Messages: `"delta": { "text": "..." }`
    ObjText(Cow<'a, str>),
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

struct TolerantU64(Option<u64>);

impl<'de> Deserialize<'de> for TolerantU64 {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        de_opt_u64(deserializer).map(TolerantU64)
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
                    "completion_tokens" => {
                        usage.completion_tokens = map.next_value::<TolerantU64>()?.0;
                    }
                    "output_tokens" => usage.output_tokens = map.next_value::<TolerantU64>()?.0,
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

struct TolerantUsage(Option<UsageFields>);

impl<'de> Deserialize<'de> for TolerantUsage {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        de_opt_usage(deserializer).map(TolerantUsage)
    }
}

fn de_opt_usage_holder<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<UsageFields>, D::Error> {
    struct HolderVisitor;
    impl<'de> Visitor<'de> for HolderVisitor {
        type Value = Option<UsageFields>;
        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("optional object containing usage")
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
    deserializer.deserialize_any(HolderVisitor)
}

struct ChoiceDeltaContent<'a>(Option<Cow<'a, str>>);

impl<'de> Deserialize<'de> for ChoiceDeltaContent<'de> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct DeltaVisitor;
        impl<'de> Visitor<'de> for DeltaVisitor {
            type Value = ChoiceDeltaContent<'de>;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("choice delta object")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut content = None;
                while let Some(key) = map.next_key::<BorrowedKey<'de>>()? {
                    if key.0.as_ref() == "content" {
                        content = map.next_value::<TolerantStr<'de>>()?.0;
                    } else {
                        let _ = map.next_value::<IgnoredAny>()?;
                    }
                }
                Ok(ChoiceDeltaContent(content))
            }
            fn visit_unit<E>(self) -> Result<Self::Value, E> {
                Ok(ChoiceDeltaContent(None))
            }
            fn visit_bool<E>(self, _: bool) -> Result<Self::Value, E> {
                Ok(ChoiceDeltaContent(None))
            }
            fn visit_i64<E>(self, _: i64) -> Result<Self::Value, E> {
                Ok(ChoiceDeltaContent(None))
            }
            fn visit_u64<E>(self, _: u64) -> Result<Self::Value, E> {
                Ok(ChoiceDeltaContent(None))
            }
            fn visit_f64<E>(self, _: f64) -> Result<Self::Value, E> {
                Ok(ChoiceDeltaContent(None))
            }
            fn visit_str<E>(self, _: &str) -> Result<Self::Value, E> {
                Ok(ChoiceDeltaContent(None))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                drain_seq(seq)?;
                Ok(ChoiceDeltaContent(None))
            }
        }
        deserializer.deserialize_any(DeltaVisitor)
    }
}

struct FirstChoice<'a>(Option<Cow<'a, str>>);

impl<'de> Deserialize<'de> for FirstChoice<'de> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct ChoiceVisitor;
        impl<'de> Visitor<'de> for ChoiceVisitor {
            type Value = FirstChoice<'de>;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("choice object")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut content = None;
                while let Some(key) = map.next_key::<BorrowedKey<'de>>()? {
                    if key.0.as_ref() == "delta" {
                        content = map.next_value::<ChoiceDeltaContent<'de>>()?.0;
                    } else {
                        let _ = map.next_value::<IgnoredAny>()?;
                    }
                }
                Ok(FirstChoice(content))
            }
            fn visit_unit<E>(self) -> Result<Self::Value, E> {
                Ok(FirstChoice(None))
            }
            fn visit_bool<E>(self, _: bool) -> Result<Self::Value, E> {
                Ok(FirstChoice(None))
            }
            fn visit_i64<E>(self, _: i64) -> Result<Self::Value, E> {
                Ok(FirstChoice(None))
            }
            fn visit_u64<E>(self, _: u64) -> Result<Self::Value, E> {
                Ok(FirstChoice(None))
            }
            fn visit_f64<E>(self, _: f64) -> Result<Self::Value, E> {
                Ok(FirstChoice(None))
            }
            fn visit_str<E>(self, _: &str) -> Result<Self::Value, E> {
                Ok(FirstChoice(None))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                drain_seq(seq)?;
                Ok(FirstChoice(None))
            }
        }
        deserializer.deserialize_any(ChoiceVisitor)
    }
}

fn de_first_choice_content<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Cow<'de, str>>, D::Error> {
    struct ChoicesVisitor;
    impl<'de> Visitor<'de> for ChoicesVisitor {
        type Value = Option<Cow<'de, str>>;
        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("choices array")
        }
        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
            let first = seq
                .next_element::<FirstChoice<'de>>()?
                .and_then(|choice| choice.0);
            drain_seq(seq)?;
            Ok(first)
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
        fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
            drain_map(map)?;
            Ok(None)
        }
    }
    deserializer.deserialize_any(ChoicesVisitor)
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
            let mut text = None;
            while let Some(key) = map.next_key::<BorrowedKey<'de>>()? {
                if key.0.as_ref() == "text" {
                    text = map.next_value::<TolerantStr<'de>>()?.0;
                } else {
                    let _ = map.next_value::<IgnoredAny>()?;
                }
            }
            Ok(match text {
                Some(t) => TopDelta::ObjText(t),
                None => TopDelta::None,
            })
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
    fn detects_sse_content_type() {
        assert!(is_sse(Some("text/event-stream")));
        assert!(is_sse(Some("text/event-stream; charset=utf-8")));
        assert!(is_sse(Some("Text/Event-Stream")));
        assert!(!is_sse(Some("application/json")));
        assert!(!is_sse(None));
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
        // event 字段不跨事件残留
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
        // 同一份流按每 3 字节一切喂入，结果必须与整体喂入一致；
        // 切口会落在字段名、UTF-8 多字节字符与空行中间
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
        // 冒号后无空格；"data" 独行等价于空 data 行
        let events = p.push(b"data:tight\ndata\n\n");
        assert_eq!(events, vec![ev(None, "tight\n")]);
    }

    #[test]
    fn finish_flushes_unterminated_event() {
        let mut p = SseParser::new();
        assert!(p.push(b"data: tail").is_empty());
        assert_eq!(p.finish(), Some(ev(None, "tail")));
        // 再次 finish 不重复派发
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
    fn assembles_openai_chat_deltas() {
        let mut s = LlmStream::new();
        assert!(s.push(&ev(None, r#"{"choices":[{"delta":{"content":"Hel"}}]}"#)));
        assert!(s.push(&ev(None, r#"{"choices":[{"delta":{"content":"lo"}}]}"#)));
        // 末块：delta 为空对象、usage 到达
        assert!(!s.push(&ev(
            None,
            r#"{"choices":[],"usage":{"prompt_tokens":12,"completion_tokens":34}}"#
        )));
        assert!(!s.push(&ev(None, "[DONE]")));
        assert_eq!(s.text, "Hello");
        assert_eq!(s.usage.input_tokens, Some(12));
        assert_eq!(s.usage.output_tokens, Some(34));
    }

    #[test]
    fn assembles_openai_responses_deltas() {
        let mut s = LlmStream::new();
        assert!(s.push(&ev(
            Some("response.output_text.delta"),
            r#"{"type":"response.output_text.delta","delta":"Hi"}"#
        )));
        assert!(!s.push(&ev(
            Some("response.completed"),
            r#"{"type":"response.completed","response":{"usage":{"input_tokens":5,"output_tokens":7}}}"#
        )));
        assert_eq!(s.text, "Hi");
        assert_eq!(
            s.usage,
            Usage {
                input_tokens: Some(5),
                output_tokens: Some(7)
            }
        );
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
    fn unknown_payloads_are_skipped() {
        let mut s = LlmStream::new();
        assert!(!s.push(&ev(None, "not json")));
        assert!(!s.push(&ev(None, r#"{"jsonrpc":"2.0","result":{}}"#)));
        assert!(!s.push(&ev(None, r#"{"choices":[{"delta":{"content":""}}]}"#)));
        assert!(!s.has_text());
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
        // Anthropic thinking delta must be ignored.
        assert!(!s.push(&ev(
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
            r#"{"choices":"unexpected","delta":123,"type":456,"usage":{"prompt_tokens":10,"completion_tokens":20,"extra":{"nested":[1,2]}}}"#
        )));
        // Non-object JSON values are safely ignored.
        assert!(!s.push(&ev(None, "[1,2,3]")));
        assert!(!s.push(&ev(None, "null")));
        assert_eq!(s.text, "line1\n\"quoted\"! -> \tOK");
        assert_eq!(s.usage.input_tokens, Some(10));
        assert_eq!(s.usage.output_tokens, Some(20));
    }
}
