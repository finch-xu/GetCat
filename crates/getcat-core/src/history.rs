//! 历史记录的搜索语法：侧栏搜索框里的一行文字 → 过滤条件。
//!
//! 空格分隔、条件之间是「且」；同类的方法 / 状态之间是「或」：
//! - 普通词：URL（含查询参数）里包含它，不区分大小写；`url:xxx` 强制按普通词处理
//! - 方法名：`get`、`POST` …
//! - 状态：`200`、`4xx`、`status:5xx`；`failed` 表示网络错误（没有状态码）
//! - 时间窗：`30m`、`1h`、`24h`、`7d`（最近这么久以内）
//! - 协议：`type:http|sse|graphql|ws|mcp|diag|grpc|socketio|mqtt`（`sse` / `gql` / `ws` / `mcp` / `diag` / `grpc` / `sio` / `mqtt` 可省略前缀）
//! - 环境：`env:prod`、`env:none`（没用环境）
//! - 来源：`saved`（来自已保存请求）、`temp`（临时 Tab）、`scheduled`（定时任务）

use std::borrow::Borrow;
use std::sync::Arc;

use crate::model::{BodyKind, HistoryEntry, Method, RequestKind};

/// Protocol family of a history entry, derived from the stored draft.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HistoryProtocol {
    Http,
    Sse,
    GraphQl,
    WebSocket,
    Mcp,
    Diagnostics,
    Grpc,
    SocketIo,
    Mqtt,
    StunTurn,
    WebRtc,
    S3,
    WebDav,
}

impl HistoryProtocol {
    pub const ALL: [HistoryProtocol; 13] = [
        HistoryProtocol::Http,
        HistoryProtocol::Sse,
        HistoryProtocol::GraphQl,
        HistoryProtocol::WebSocket,
        HistoryProtocol::Mcp,
        HistoryProtocol::Diagnostics,
        HistoryProtocol::Grpc,
        HistoryProtocol::SocketIo,
        HistoryProtocol::Mqtt,
        HistoryProtocol::StunTurn,
        HistoryProtocol::WebRtc,
        HistoryProtocol::S3,
        HistoryProtocol::WebDav,
    ];

    pub fn classify(entry: &HistoryEntry) -> HistoryProtocol {
        match entry.draft.kind {
            RequestKind::WebSocket => HistoryProtocol::WebSocket,
            RequestKind::Mcp => HistoryProtocol::Mcp,
            RequestKind::Diagnostics => HistoryProtocol::Diagnostics,
            RequestKind::Grpc => HistoryProtocol::Grpc,
            RequestKind::SocketIo => HistoryProtocol::SocketIo,
            RequestKind::Mqtt => HistoryProtocol::Mqtt,
            RequestKind::StunTurn => HistoryProtocol::StunTurn,
            RequestKind::WebRtc => HistoryProtocol::WebRtc,
            RequestKind::S3 => HistoryProtocol::S3,
            RequestKind::WebDav => HistoryProtocol::WebDav,
            RequestKind::Http => {
                if entry.is_sse {
                    HistoryProtocol::Sse
                } else if matches!(entry.draft.body, BodyKind::GraphQl { .. }) {
                    HistoryProtocol::GraphQl
                } else {
                    HistoryProtocol::Http
                }
            }
        }
    }

    pub fn parse(token: &str) -> Option<HistoryProtocol> {
        match token {
            "http" => Some(HistoryProtocol::Http),
            "sse" => Some(HistoryProtocol::Sse),
            "graphql" | "gql" => Some(HistoryProtocol::GraphQl),
            "ws" | "websocket" => Some(HistoryProtocol::WebSocket),
            "mcp" => Some(HistoryProtocol::Mcp),
            "diag" | "diagnostics" => Some(HistoryProtocol::Diagnostics),
            "grpc" => Some(HistoryProtocol::Grpc),
            "socketio" | "sio" | "socket.io" => Some(HistoryProtocol::SocketIo),
            "mqtt" => Some(HistoryProtocol::Mqtt),
            "stun" | "turn" | "stun-turn" | "stun_turn" => Some(HistoryProtocol::StunTurn),
            "webrtc" | "rtc" => Some(HistoryProtocol::WebRtc),
            "s3" => Some(HistoryProtocol::S3),
            "webdav" | "dav" => Some(HistoryProtocol::WebDav),
            _ => None,
        }
    }

    pub fn matches(self, entry: &HistoryEntry) -> bool {
        Self::classify(entry) == self
    }
}

/// Whether the request came from a saved request, a temporary tab, or a scheduled task.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HistorySource {
    Saved,
    Temporary,
    Scheduled,
}

impl HistorySource {
    pub fn matches(self, entry: &HistoryEntry) -> bool {
        match self {
            HistorySource::Saved => entry.saved_id.is_some(),
            HistorySource::Temporary => entry.saved_id.is_none() && entry.schedule_id.is_none(),
            HistorySource::Scheduled => entry.schedule_id.is_some(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HistoryStatusGroup {
    /// 2xx.
    Success,
    /// 4xx / 5xx or no response at all.
    Error,
}

impl HistoryStatusGroup {
    pub fn matches(self, entry: &HistoryEntry) -> bool {
        match self {
            HistoryStatusGroup::Success => entry.is_success(),
            HistoryStatusGroup::Error => entry.is_error(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum HistoryEnvFilter {
    #[default]
    Any,
    /// Sent without an environment.
    None,
    Named(String),
}

impl HistoryEnvFilter {
    pub fn matches(&self, entry: &HistoryEntry) -> bool {
        match self {
            HistoryEnvFilter::Any => true,
            HistoryEnvFilter::None => entry.env_id.is_none() && entry.env_name.is_none(),
            HistoryEnvFilter::Named(name) => entry
                .env_name
                .as_deref()
                .is_some_and(|e| e.eq_ignore_ascii_case(name)),
        }
    }
}

/// The structured filters picked in the sidebar's filter bar (combined with the text query).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HistoryFilter {
    pub protocol: Option<HistoryProtocol>,
    pub env: HistoryEnvFilter,
    pub source: Option<HistorySource>,
    pub status: Option<HistoryStatusGroup>,
}

impl HistoryFilter {
    pub fn is_empty(&self) -> bool {
        *self == HistoryFilter::default()
    }

    /// How many dimensions are narrowed (badge on the filter button).
    pub fn active_count(&self) -> usize {
        usize::from(self.protocol.is_some())
            + usize::from(self.env != HistoryEnvFilter::Any)
            + usize::from(self.source.is_some())
            + usize::from(self.status.is_some())
    }

    pub fn matches(&self, entry: &HistoryEntry) -> bool {
        self.protocol.is_none_or(|p| p.matches(entry))
            && self.env.matches(entry)
            && self.source.is_none_or(|s| s.matches(entry))
            && self.status.is_none_or(|s| s.matches(entry))
    }
}

const DAY_MS: i64 = 86_400_000;

/// What the "clear history" dialog can remove.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HistoryRetention {
    OlderThan7Days,
    OlderThan30Days,
    OlderThan90Days,
    All,
}

impl HistoryRetention {
    pub const ALL: [HistoryRetention; 4] = [
        HistoryRetention::OlderThan7Days,
        HistoryRetention::OlderThan30Days,
        HistoryRetention::OlderThan90Days,
        HistoryRetention::All,
    ];

    /// Entries older than this timestamp are removed; `None` = everything.
    pub fn cutoff_ms(self, now_ms: i64) -> Option<i64> {
        let days = match self {
            HistoryRetention::OlderThan7Days => 7,
            HistoryRetention::OlderThan30Days => 30,
            HistoryRetention::OlderThan90Days => 90,
            HistoryRetention::All => return None,
        };
        Some(now_ms.saturating_sub(days * DAY_MS))
    }

    pub fn removes(self, entry: &HistoryEntry, now_ms: i64) -> bool {
        self.cutoff_ms(now_ms)
            .is_none_or(|cutoff| entry.timestamp < cutoff)
    }

    pub fn removal_count<T: Borrow<HistoryEntry>>(self, entries: &[T], now_ms: i64) -> usize {
        entries
            .iter()
            .filter(|e| self.removes((*e).borrow(), now_ms))
            .count()
    }

    /// The entries that survive the clean-up, order preserved.
    pub fn retain(self, entries: &[HistoryEntry], now_ms: i64) -> Vec<HistoryEntry> {
        entries
            .iter()
            .filter(|e| !self.removes(e, now_ms))
            .cloned()
            .collect()
    }

    /// Shared-entry variant of [`Self::retain`] that only clones `Arc` handles, avoiding deep
    /// copies of historical `RequestDraft` payloads.
    pub fn retain_shared(
        self,
        entries: &[Arc<HistoryEntry>],
        now_ms: i64,
    ) -> Vec<Arc<HistoryEntry>> {
        entries
            .iter()
            .filter(|e| !self.removes(e, now_ms))
            .cloned()
            .collect()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HistoryQuery {
    words: Vec<String>,
    methods: Vec<Method>,
    statuses: Vec<StatusFilter>,
    protocols: Vec<HistoryProtocol>,
    envs: Vec<HistoryEnvFilter>,
    sources: Vec<HistorySource>,
    /// 只要最近这么多毫秒以内的。
    within_ms: Option<i64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StatusFilter {
    Exact(u16),
    /// 百位数：4 表示 4xx。
    Class(u16),
    Failed,
}

impl HistoryQuery {
    pub fn parse(input: &str) -> HistoryQuery {
        let mut q = HistoryQuery::default();
        for token in input.split_whitespace() {
            let lower = token.to_lowercase();
            if let Some(word) = lower.strip_prefix("url:") {
                if !word.is_empty() {
                    q.words.push(word.to_string());
                }
                continue;
            }
            if let Some(value) = lower
                .strip_prefix("type:")
                .or_else(|| lower.strip_prefix("proto:"))
            {
                if let Some(p) = HistoryProtocol::parse(value) {
                    q.protocols.push(p);
                } else if !value.is_empty() {
                    q.words.push(lower.clone());
                }
                continue;
            }
            if let Some(value) = lower.strip_prefix("env:") {
                match value {
                    "" => {}
                    "none" => q.envs.push(HistoryEnvFilter::None),
                    name => q.envs.push(HistoryEnvFilter::Named(name.to_string())),
                }
                continue;
            }
            if let Some(value) = lower.strip_prefix("source:") {
                match value {
                    "saved" => q.sources.push(HistorySource::Saved),
                    "temp" | "temporary" => q.sources.push(HistorySource::Temporary),
                    "schedule" | "scheduled" => q.sources.push(HistorySource::Scheduled),
                    "" => {}
                    _ => q.words.push(lower.clone()),
                }
                continue;
            }
            let status_token = lower.strip_prefix("status:").unwrap_or(&lower);
            if let Some(status) = parse_status(status_token) {
                q.statuses.push(status);
                continue;
            }
            if let Some(method) = Method::parse(&lower) {
                q.methods.push(method);
                continue;
            }
            if let Some(ms) = parse_window(&lower) {
                q.within_ms = Some(q.within_ms.map_or(ms, |cur| cur.min(ms)));
                continue;
            }
            // Bare `http` stays a plain word (it is part of every URL); use `type:http`.
            if lower != "http"
                && let Some(p) = HistoryProtocol::parse(&lower)
            {
                q.protocols.push(p);
                continue;
            }
            match lower.as_str() {
                "saved" => {
                    q.sources.push(HistorySource::Saved);
                    continue;
                }
                "temp" | "temporary" => {
                    q.sources.push(HistorySource::Temporary);
                    continue;
                }
                "schedule" | "scheduled" => {
                    q.sources.push(HistorySource::Scheduled);
                    continue;
                }
                _ => {}
            }
            q.words.push(lower);
        }
        q
    }

    pub fn is_empty(&self) -> bool {
        *self == HistoryQuery::default()
    }

    pub fn matches(&self, entry: &HistoryEntry, now_ms: i64) -> bool {
        if !self.methods.is_empty() && !self.methods.contains(&entry.draft.method) {
            return false;
        }
        if !self.statuses.is_empty() && !self.statuses.iter().any(|s| s.matches(entry)) {
            return false;
        }
        if let Some(window) = self.within_ms
            && now_ms.saturating_sub(entry.timestamp) > window
        {
            return false;
        }
        if !self.protocols.is_empty() && !self.protocols.iter().any(|p| p.matches(entry)) {
            return false;
        }
        if !self.envs.is_empty() && !self.envs.iter().any(|e| e.matches(entry)) {
            return false;
        }
        if !self.sources.is_empty() && !self.sources.iter().any(|s| s.matches(entry)) {
            return false;
        }
        if self.words.is_empty() {
            return true;
        }
        if self
            .words
            .iter()
            .all(|w| w.is_ascii() && !w.as_bytes().contains(&b'='))
        {
            return self
                .words
                .iter()
                .all(|w| entry_contains_plain_ascii_word(entry, w));
        }
        let haystack = haystack(entry);
        self.words.iter().all(|w| haystack.contains(w.as_str()))
    }
}

impl StatusFilter {
    fn matches(self, entry: &HistoryEntry) -> bool {
        match self {
            StatusFilter::Failed => entry.is_failed(),
            StatusFilter::Exact(want) => entry.status == Some(want),
            StatusFilter::Class(class) => entry.status.is_some_and(|code| code / 100 == class),
        }
    }
}

fn parse_status(token: &str) -> Option<StatusFilter> {
    if token == "failed" {
        return Some(StatusFilter::Failed);
    }
    let bytes = token.as_bytes();
    if bytes.len() != 3 || !(b'1'..=b'5').contains(&bytes[0]) {
        return None;
    }
    if token.ends_with("xx") {
        return Some(StatusFilter::Class(u16::from(bytes[0] - b'0')));
    }
    token.parse::<u16>().ok().map(StatusFilter::Exact)
}

fn parse_window(token: &str) -> Option<i64> {
    let unit = token.chars().last()?;
    let digits = &token[..token.len() - unit.len_utf8()];
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let n: i64 = digits.parse().ok()?;
    let per = match unit {
        'm' => 60_000,
        'h' => 3_600_000,
        'd' => 86_400_000,
        _ => return None,
    };
    Some(n.saturating_mul(per))
}

fn contains_ci_ascii_word(text: &str, needle_lower_ascii: &str) -> bool {
    if text.is_ascii() {
        let h = text.as_bytes();
        let n = needle_lower_ascii.as_bytes();
        if n.len() > h.len() {
            return false;
        }
        return h.windows(n.len()).any(|w| w.eq_ignore_ascii_case(n));
    }
    text.to_lowercase().contains(needle_lower_ascii)
}

fn entry_contains_plain_ascii_word(entry: &HistoryEntry, word_lower_ascii: &str) -> bool {
    if contains_ci_ascii_word(&entry.draft.url, word_lower_ascii) {
        return true;
    }
    if entry.draft.url.trim().is_empty() {
        let target = entry.display_target();
        if !target.is_empty() && contains_ci_ascii_word(&target, word_lower_ascii) {
            return true;
        }
    }
    for p in entry.draft.params.iter().filter(|p| p.enabled) {
        if contains_ci_ascii_word(&p.key, word_lower_ascii)
            || contains_ci_ascii_word(&p.value, word_lower_ascii)
        {
            return true;
        }
    }
    for extra in [
        &entry.saved_name,
        &entry.env_name,
        &entry.detail,
        &entry.status_label,
    ]
    .into_iter()
    .flatten()
    {
        if contains_ci_ascii_word(extra, word_lower_ascii) {
            return true;
        }
    }
    false
}

fn push_lowercased(out: &mut String, s: &str) {
    for c in s.chars() {
        for lc in c.to_lowercase() {
            out.push(lc);
        }
    }
}

/// 被普通词搜索的文本：URL（或非 HTTP 回退目标）加上启用的查询参数、名称、环境与操作摘要，统一小写。
fn haystack(entry: &HistoryEntry) -> String {
    let mut text = String::with_capacity(entry.draft.url.len() + 32);
    push_lowercased(&mut text, &entry.draft.url);
    if entry.draft.url.trim().is_empty() {
        let target = entry.display_target();
        if !target.is_empty() {
            text.push(' ');
            push_lowercased(&mut text, &target);
        }
    }
    for p in entry.draft.params.iter().filter(|p| p.enabled) {
        text.push(' ');
        push_lowercased(&mut text, &p.key);
        text.push('=');
        push_lowercased(&mut text, &p.value);
    }
    for extra in [
        &entry.saved_name,
        &entry.env_name,
        &entry.detail,
        &entry.status_label,
    ]
    .into_iter()
    .flatten()
    {
        text.push(' ');
        push_lowercased(&mut text, extra);
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{KeyValue, RequestDraft, Ulid};

    const NOW: i64 = 1_700_000_000_000;

    fn entry(method: Method, url: &str, status: Option<u16>, age_ms: i64) -> HistoryEntry {
        HistoryEntry {
            id: Ulid::generate(),
            timestamp: NOW - age_ms,
            draft: RequestDraft {
                method,
                url: url.into(),
                params: vec![KeyValue::new("Page", "2")],
                ..Default::default()
            },
            status,
            duration_ms: 1,
            body_len: None,
            error: None,
            folder: None,
            response: None,
            saved_id: None,
            saved_name: None,
            env_id: None,
            env_name: None,
            is_sse: false,
            schedule_id: None,
            schedule_name: None,
            status_label: None,
            detail: None,
        }
    }

    fn hit(q: &str, e: &HistoryEntry) -> bool {
        HistoryQuery::parse(q).matches(e, NOW)
    }

    #[test]
    fn empty_query_matches_all() {
        let e = entry(Method::Get, "https://a", Some(200), 0);
        assert!(HistoryQuery::parse("   ").is_empty());
        assert!(hit("", &e));
    }

    #[test]
    fn query_matches_url_words() {
        let e = entry(
            Method::Get,
            "https://API.example.com/Users/{{id}}",
            Some(200),
            0,
        );
        assert!(hit("users", &e));
        assert!(hit("example users", &e));
        assert!(!hit("example orders", &e));
        assert!(hit("{{id}}", &e));
        // 查询参数也算进 URL
        assert!(hit("page=2", &e));
        // url: 前缀强制当普通词：这里的 get 不是方法
        let g = entry(Method::Post, "https://a/get-items", Some(200), 0);
        assert!(!hit("get", &g));
        assert!(hit("url:get", &g));
        // Mixed ASCII and Unicode names/queries match identically across fast & fallback paths.
        let mut uni = entry(Method::Get, "https://API.example.com/items", Some(200), 0);
        uni.saved_name = Some("获取Users列表".into());
        uni.env_name = Some("Prod环境".into());
        assert!(hit("users", &uni));
        assert!(hit("获取", &uni));
        assert!(hit("prod page=2", &uni));
        assert!(!hit("missing", &uni));
    }

    #[test]
    fn query_method_and_status_classes() {
        let ok = entry(Method::Get, "https://a", Some(204), 0);
        let missing = entry(Method::Delete, "https://a", Some(404), 0);
        assert!(hit("GET", &ok));
        assert!(!hit("post", &ok));
        assert!(hit("get delete", &missing), "同类条件是或");
        assert!(hit("2xx", &ok));
        assert!(!hit("2xx", &missing));
        assert!(hit("status:404", &missing));
        assert!(hit("404 500", &missing));
        assert!(!hit("status:4xx get", &missing), "不同类条件是且");
        // 600 / 2x 不是状态，当普通词
        assert!(!hit("600", &ok));
    }

    #[test]
    fn query_failed_and_time_windows() {
        let failed = entry(Method::Get, "https://a", None, 2 * 3_600_000);
        let recent = entry(Method::Get, "https://a", Some(200), 10 * 60_000);
        assert!(hit("failed", &failed));
        assert!(!hit("failed", &recent));
        assert!(!hit("2xx", &failed));
        assert!(hit("30m", &recent));
        assert!(!hit("1h", &failed));
        assert!(hit("24h", &failed));
        assert!(hit("7d failed", &failed));
        // 多个时间窗取最严的
        assert!(!hit("7d 1h", &failed));
        assert!(!hit("1h 7d", &failed));
    }

    fn tagged(f: impl FnOnce(&mut HistoryEntry)) -> HistoryEntry {
        let mut e = entry(Method::Get, "https://a", Some(200), 0);
        f(&mut e);
        e
    }

    #[test]
    fn protocol_classification() {
        use crate::model::BodyKind;
        assert_eq!(
            HistoryProtocol::classify(&tagged(|_| {})),
            HistoryProtocol::Http
        );
        assert_eq!(
            HistoryProtocol::classify(&tagged(|e| e.is_sse = true)),
            HistoryProtocol::Sse
        );
        assert_eq!(
            HistoryProtocol::classify(&tagged(|e| {
                e.draft.body = BodyKind::GraphQl {
                    query: "{a}".into(),
                    variables: String::new(),
                    operation_name: String::new(),
                }
            })),
            HistoryProtocol::GraphQl
        );
        assert_eq!(
            HistoryProtocol::classify(&tagged(|e| e.draft.kind = RequestKind::WebSocket)),
            HistoryProtocol::WebSocket
        );
        assert_eq!(
            HistoryProtocol::classify(&tagged(|e| e.draft.kind = RequestKind::Mcp)),
            HistoryProtocol::Mcp
        );
        assert_eq!(
            HistoryProtocol::classify(&tagged(|e| e.draft.kind = RequestKind::Grpc)),
            HistoryProtocol::Grpc
        );
        assert_eq!(
            HistoryProtocol::classify(&tagged(|e| e.draft.kind = RequestKind::SocketIo)),
            HistoryProtocol::SocketIo
        );
        assert_eq!(
            HistoryProtocol::classify(&tagged(|e| e.draft.kind = RequestKind::Mqtt)),
            HistoryProtocol::Mqtt
        );
        assert_eq!(
            HistoryProtocol::classify(&tagged(|e| e.draft.kind = RequestKind::StunTurn)),
            HistoryProtocol::StunTurn
        );
        assert_eq!(
            HistoryProtocol::classify(&tagged(|e| e.draft.kind = RequestKind::WebRtc)),
            HistoryProtocol::WebRtc
        );
        assert_eq!(
            HistoryProtocol::parse("stun"),
            Some(HistoryProtocol::StunTurn)
        );
        assert_eq!(
            HistoryProtocol::parse("turn"),
            Some(HistoryProtocol::StunTurn)
        );
        assert_eq!(HistoryProtocol::parse("rtc"), Some(HistoryProtocol::WebRtc));
        assert_eq!(
            HistoryProtocol::parse("webrtc"),
            Some(HistoryProtocol::WebRtc)
        );
    }

    #[test]
    fn query_protocol_env_and_source_tokens() {
        let sse = tagged(|e| {
            e.is_sse = true;
            e.env_name = Some("Prod".into());
            e.saved_id = Some(Ulid::generate());
            e.saved_name = Some("Chat stream".into());
        });
        let plain = tagged(|_| {});
        assert!(hit("type:sse", &sse));
        assert!(hit("sse", &sse));
        assert!(!hit("sse", &plain));
        assert!(hit("type:http", &plain));
        assert!(!hit("type:http", &sse));
        // bare `http` is still a URL word
        assert!(hit("http", &plain));
        assert!(hit("env:prod", &sse));
        assert!(!hit("env:prod", &plain));
        assert!(hit("env:none", &plain));
        assert!(!hit("env:none", &sse));
        assert!(hit("saved", &sse));
        assert!(!hit("saved", &plain));
        assert!(hit("temp", &plain));
        assert!(hit("source:temp", &plain));
        let scheduled = tagged(|e| {
            e.schedule_id = Some(Ulid::generate());
            e.schedule_name = Some("Nightly Ping".into());
        });
        assert!(hit("scheduled", &scheduled));
        assert!(hit("schedule", &scheduled));
        assert!(hit("source:schedule", &scheduled));
        assert!(!hit("temp", &scheduled));
        assert!(!hit("scheduled", &plain));
        // saved / environment names are searchable as free text
        assert!(hit("chat", &sse));
        assert!(hit("type:sse env:prod saved", &sse));
    }

    #[test]
    fn structured_filter_combines_dimensions() {
        let saved_ok = tagged(|e| e.saved_id = Some(Ulid::generate()));
        let temp_fail = tagged(|e| e.status = None);
        let filter = HistoryFilter {
            source: Some(HistorySource::Saved),
            status: Some(HistoryStatusGroup::Success),
            ..Default::default()
        };
        assert_eq!(filter.active_count(), 2);
        assert!(filter.matches(&saved_ok));
        assert!(!filter.matches(&temp_fail));
        assert!(HistoryFilter::default().is_empty());
        assert!(HistoryStatusGroup::Error.matches(&temp_fail));
        let env = HistoryFilter {
            env: HistoryEnvFilter::None,
            ..Default::default()
        };
        assert!(env.matches(&saved_ok));
    }

    #[test]
    fn retention_counts_and_retains() {
        let day = 86_400_000;
        let entries = vec![
            entry(Method::Get, "https://a/new", Some(200), day),
            entry(Method::Get, "https://a/10d", Some(200), 10 * day),
            entry(Method::Get, "https://a/40d", Some(200), 40 * day),
            entry(Method::Get, "https://a/100d", Some(200), 100 * day),
        ];
        assert_eq!(
            HistoryRetention::OlderThan7Days.removal_count(&entries, NOW),
            3
        );
        assert_eq!(
            HistoryRetention::OlderThan30Days.removal_count(&entries, NOW),
            2
        );
        assert_eq!(
            HistoryRetention::OlderThan90Days.removal_count(&entries, NOW),
            1
        );
        assert_eq!(HistoryRetention::All.removal_count(&entries, NOW), 4);
        let kept = HistoryRetention::OlderThan30Days.retain(&entries, NOW);
        assert_eq!(kept.len(), 2);
        assert!(HistoryRetention::All.retain(&entries, NOW).is_empty());
    }

    #[test]
    fn legacy_entries_without_new_fields_still_load() {
        let json = r#"{"id":"01ARZ3NDEKTSV4RRFFQ69G5FAV","timestamp":1,"draft":{"method":"GET","url":"https://a"}}"#;
        let e: HistoryEntry = serde_json::from_str(json).unwrap();
        assert!(
            e.saved_id.is_none()
                && e.env_name.is_none()
                && !e.is_sse
                && e.status_label.is_none()
                && e.detail.is_none()
        );
        assert!(e.is_error());
        assert!(e.is_failed());
        assert!(!e.is_success());
        let back = serde_json::to_string(&e).unwrap();
        assert!(
            !back.contains("saved_id")
                && !back.contains("is_sse")
                && !back.contains("status_label")
                && !back.contains("detail")
        );
    }

    #[test]
    fn non_http_entries_status_and_search() {
        use crate::mcp::McpTransport;
        let mut mcp_ok = entry(Method::Get, "", None, 0);
        mcp_ok.draft.kind = RequestKind::Mcp;
        mcp_ok.draft.mcp.transport = McpTransport::Stdio;
        mcp_ok.draft.mcp.stdio.command = "npx".into();
        mcp_ok.draft.mcp.stdio.args = vec!["-y".into(), "demo-mcp".into()];
        mcp_ok.status_label = Some("OK".into());
        mcp_ok.detail = Some("tool: search_docs".into());

        assert!(mcp_ok.is_success());
        assert!(!mcp_ok.is_error());
        assert!(!mcp_ok.is_failed());
        assert!(HistoryStatusGroup::Success.matches(&mcp_ok));
        assert!(!HistoryStatusGroup::Error.matches(&mcp_ok));
        assert!(!hit("failed", &mcp_ok));
        assert!(hit("mcp search_docs", &mcp_ok));
        assert!(hit("npx", &mcp_ok));
        assert!(hit("demo-mcp", &mcp_ok));
        assert_eq!(mcp_ok.display_target(), "npx -y demo-mcp");

        let mut mcp_err = mcp_ok.clone();
        mcp_err.status_label = Some("RPC -32602".into());
        mcp_err.error = Some("invalid params".into());
        assert!(!mcp_err.is_success());
        assert!(mcp_err.is_error());
        assert!(mcp_err.is_failed());
        assert!(HistoryStatusGroup::Error.matches(&mcp_err));
        assert!(hit("failed", &mcp_err));
        assert!(hit("-32602", &mcp_err));

        let mut s3_ok = entry(Method::Get, "", Some(200), 0);
        s3_ok.draft.kind = RequestKind::S3;
        s3_ok.draft.s3.endpoint = "https://s3.example.com/".into();
        s3_ok.draft.s3.bucket = "assets".into();
        assert_eq!(s3_ok.display_target(), "https://s3.example.com/assets");
        assert!(hit("assets", &s3_ok));
        assert!(hit("s3.example.com", &s3_ok));
    }
}
