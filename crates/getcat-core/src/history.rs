//! 历史记录的搜索语法：侧栏搜索框里的一行文字 → 过滤条件。
//!
//! 空格分隔、条件之间是「且」；同类的方法 / 状态之间是「或」：
//! - 普通词：URL（含查询参数）里包含它，不区分大小写；`url:xxx` 强制按普通词处理
//! - 方法名：`get`、`POST` …
//! - 状态：`200`、`4xx`、`status:5xx`；`failed` 表示网络错误（没有状态码）
//! - 时间窗：`30m`、`1h`、`24h`、`7d`（最近这么久以内）

use crate::model::{HistoryEntry, Method};

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HistoryQuery {
    words: Vec<String>,
    methods: Vec<Method>,
    statuses: Vec<StatusFilter>,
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
        if !self.statuses.is_empty() && !self.statuses.iter().any(|s| s.matches(entry.status)) {
            return false;
        }
        if let Some(window) = self.within_ms
            && now_ms.saturating_sub(entry.timestamp) > window
        {
            return false;
        }
        if self.words.is_empty() {
            return true;
        }
        let haystack = haystack(entry);
        self.words.iter().all(|w| haystack.contains(w.as_str()))
    }
}

impl StatusFilter {
    fn matches(self, status: Option<u16>) -> bool {
        match (self, status) {
            (StatusFilter::Failed, None) => true,
            (StatusFilter::Exact(want), Some(code)) => code == want,
            (StatusFilter::Class(class), Some(code)) => code / 100 == class,
            _ => false,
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

/// 被普通词搜索的文本：URL 加上启用的查询参数，统一小写。
fn haystack(entry: &HistoryEntry) -> String {
    let mut text = entry.draft.url.to_lowercase();
    for p in entry.draft.params.iter().filter(|p| p.enabled) {
        text.push(' ');
        text.push_str(&p.key.to_lowercase());
        text.push('=');
        text.push_str(&p.value.to_lowercase());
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
}
