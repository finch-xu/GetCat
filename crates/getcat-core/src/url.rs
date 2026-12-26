//! 把 RequestDraft 的 URL、Path 参数、Query 参数合成最终 `url::Url`。

use std::ops::Range;

use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use url::Url;

use crate::model::{KeyValue, RequestDraft};

/// One query key/value pair parsed directly from the raw URL string without expanding
/// `{{var}}` templates or re-encoding bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawQueryParam {
    pub key: String,
    pub value: String,
    /// Byte range of this `key=value` (or bare `key`) slice within the raw URL string.
    pub byte_range: Range<usize>,
    /// True when the raw slice contains `%` or `+`, which could change wire encoding if moved
    /// into the Params table with `encode_url = true`.
    pub has_raw_encoding: bool,
}

/// Effective query-parameter summary combining raw URL query pairs and enabled Params table rows
/// in exact wire send order (`url` first, then `table`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueryPreview {
    pub url_params: Vec<RawQueryParam>,
    /// Enabled non-empty table rows.
    pub enabled_table_count: usize,
    /// Exact keys appearing in BOTH the URL query string and enabled table rows (first-seen order).
    pub cross_source_duplicates: Vec<String>,
    /// Total effective query pairs sent (`url_params.len() + enabled_table_count`).
    pub total_count: usize,
    /// True when all URL query pairs can be moved into the Params table without altering wire
    /// encoding, splitting a `{{var}}` placeholder, or dropping empty-key pairs.
    pub can_move_safely: bool,
}

fn has_balanced_template_braces(s: &str) -> bool {
    let mut rest = s;
    while let Some(open) = rest.find("{{") {
        let after = &rest[open + 2..];
        let Some(close) = after.find("}}") else {
            return false;
        };
        if after[..close].contains("{{") {
            return false;
        }
        rest = &after[close + 2..];
    }
    !rest.contains("}}")
}

/// Parses raw query pairs from `raw_url` (between the first `?` and optional `#fragment`) without
/// expanding variables or percent-decoding values.
pub fn parse_raw_query_pairs(raw_url: &str) -> Vec<RawQueryParam> {
    let before_frag = &raw_url[..raw_url.find('#').unwrap_or(raw_url.len())];
    let Some(q_pos) = before_frag.find('?') else {
        return Vec::new();
    };
    let query_start = q_pos + 1;
    let query = &before_frag[query_start..];
    if query.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut offset = 0usize;
    for pair in query.split('&') {
        let pair_start = query_start + offset;
        let pair_end = pair_start + pair.len();
        offset += pair.len() + 1;
        if pair.is_empty() {
            continue;
        }
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        let has_raw_encoding =
            key.contains('%') || key.contains('+') || value.contains('%') || value.contains('+');
        out.push(RawQueryParam {
            key: key.to_string(),
            value: value.to_string(),
            byte_range: pair_start..pair_end,
            has_raw_encoding,
        });
    }
    out
}

/// Summarizes URL-embedded query params and enabled Params table rows, flagging cross-source
/// duplicate keys and checking whether migrating URL query params into the table is lossless.
pub fn preview_query_params(
    raw_url: &str,
    table_params: &[KeyValue],
    encode_url: bool,
) -> QueryPreview {
    let url_params = parse_raw_query_pairs(raw_url);
    let enabled_table: Vec<&KeyValue> = table_params
        .iter()
        .filter(|p| p.enabled && !p.key.is_empty())
        .collect();
    let mut cross_source_duplicates = Vec::new();
    for u in &url_params {
        if !u.key.is_empty()
            && enabled_table.iter().any(|t| t.key == u.key)
            && !cross_source_duplicates.iter().any(|k| k == &u.key)
        {
            cross_source_duplicates.push(u.key.clone());
        }
    }
    let can_move_safely = !url_params.is_empty()
        && encode_url
        && url_params.iter().all(|p| {
            !p.key.is_empty()
                && !p.has_raw_encoding
                && has_balanced_template_braces(&p.key)
                && has_balanced_template_braces(&p.value)
        });
    QueryPreview {
        total_count: url_params.len() + enabled_table.len(),
        enabled_table_count: enabled_table.len(),
        url_params,
        cross_source_duplicates,
        can_move_safely,
    }
}

/// Builds a non-secret wire-order query preview string (e.g. `?delay=2&type=json&delay=0.1`)
/// directly from raw URL query pairs followed by enabled table rows, never expanding `{{var}}`.
pub fn format_wire_query_preview(raw_url: &str, table_params: &[KeyValue]) -> String {
    let url_params = parse_raw_query_pairs(raw_url);
    let enabled_table = table_params
        .iter()
        .filter(|p| p.enabled && !p.key.is_empty());
    let mut parts: Vec<String> = Vec::new();
    for p in url_params {
        parts.push(format!("{}={}", p.key, p.value));
    }
    for p in enabled_table {
        parts.push(format!("{}={}", p.key, p.value));
    }
    if parts.is_empty() {
        String::new()
    } else {
        format!("?{}", parts.join("&"))
    }
}

/// Moves URL query parameters to the front of `table_params` while stripping `?query` (and
/// preserving `#fragment`), keeping exact wire send order. Returns `None` if the migration
/// could change encoding or split template placeholders.
pub fn move_url_query_to_table(
    raw_url: &str,
    table_params: &[KeyValue],
    encode_url: bool,
) -> Option<(String, Vec<KeyValue>)> {
    let preview = preview_query_params(raw_url, table_params, encode_url);
    if !preview.can_move_safely {
        return None;
    }
    let frag_pos = raw_url.find('#').unwrap_or(raw_url.len());
    let before_frag = &raw_url[..frag_pos];
    let fragment = &raw_url[frag_pos..];
    let q_pos = before_frag.find('?')?;
    let mut next_url = String::with_capacity(q_pos + fragment.len());
    next_url.push_str(&before_frag[..q_pos]);
    next_url.push_str(fragment);

    let mut next_params: Vec<KeyValue> = preview
        .url_params
        .into_iter()
        .map(|p| KeyValue::new(p.key, p.value))
        .collect();
    next_params.extend(table_params.iter().cloned());
    Some((next_url, next_params))
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum UrlError {
    #[error("URL must not be empty")]
    Empty,
    #[error("Invalid URL: {0}")]
    Invalid(String),
}

/// 提取 `{name}` 形式的 Path 参数名，按首次出现顺序去重；`{}` 与未闭合的 `{` 忽略。
pub fn extract_path_params(url: &str) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    let mut rest = url;
    while let Some(start) = rest.find('{') {
        let after = &rest[start + 1..];
        let Some(end) = after.find('}') else { break };
        let name = &after[..end];
        if !name.is_empty() && !name.contains('{') && !names.iter().any(|n| n == name) {
            names.push(name.to_string());
        }
        rest = &after[end + 1..];
    }
    names
}

/// 路径段编码集：除 RFC 3986 unreserved（字母数字与 `-._~`）外全部百分号编码，
/// 因此参数值中的 `/`、`?`、`#`、`{}` 都不会改变 URL 结构。
const PATH_SEGMENT: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');

/// 对原始 URL 做单遍扫描：每个 `{name}` 只根据 `params` 查找一次，
/// 替换结果不再参与后续匹配，因此参数值里出现 `{other}` 也不会被二次替换。
fn substitute_path_params(url: &str, params: &[KeyValue], encode: bool) -> String {
    let mut out = String::with_capacity(url.len());
    let mut rest = url;
    while let Some(start) = rest.find('{') {
        let Some(len) = rest[start + 1..].find('}') else {
            break;
        };
        let name = &rest[start + 1..start + 1 + len];
        let token_end = start + 1 + len + 1;
        out.push_str(&rest[..start]);
        match params
            .iter()
            .find(|p| p.enabled && !p.key.is_empty() && p.key == name)
        {
            Some(p) if encode => {
                out.push_str(&utf8_percent_encode(&p.value, PATH_SEGMENT).to_string())
            }
            Some(p) => out.push_str(&p.value),
            None => out.push_str(&rest[start..token_end]),
        }
        rest = &rest[token_end..];
    }
    out.push_str(rest);
    out
}

/// `://` 之前是否是一个真正的 scheme（RFC 3986：字母开头，只含字母数字与 `+-.`）。
/// `localhost:8080/cb?to=https://x` 的 `://` 在 query 里，前面含 `:` `/` `?`，不算。
fn has_scheme(url: &str) -> bool {
    let Some((scheme, _)) = url.split_once("://") else {
        return false;
    };
    let mut chars = scheme.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_alphabetic())
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
}

pub fn build_url(draft: &RequestDraft) -> Result<Url, UrlError> {
    let raw = draft.url.trim();
    if raw.is_empty() {
        return Err(UrlError::Empty);
    }
    let encode = draft.options.encode_url;
    let substituted = substitute_path_params(raw, &draft.path_params, encode);
    let with_scheme = if has_scheme(&substituted) {
        substituted
    } else {
        format!("http://{substituted}")
    };
    let enabled: Vec<&KeyValue> = draft
        .params
        .iter()
        .filter(|p| p.enabled && !p.key.is_empty())
        .collect();
    if !encode && !enabled.is_empty() {
        // Preserve pre-encoded path/query bytes verbatim without re-encoding via query_pairs_mut.
        let mut combined = with_scheme;
        let mut has_query = combined.contains('?');
        let hash_pos = combined.find('#');
        let frag = hash_pos.map(|i| combined.split_off(i));
        for p in enabled {
            combined.push(if has_query { '&' } else { '?' });
            has_query = true;
            combined.push_str(&p.key);
            combined.push('=');
            combined.push_str(&p.value);
        }
        if let Some(f) = frag {
            combined.push_str(&f);
        }
        let url = Url::parse(&combined).map_err(|e| UrlError::Invalid(e.to_string()))?;
        if !matches!(url.scheme(), "http" | "https") {
            return Err(UrlError::Invalid(format!(
                "Unsupported scheme: {}",
                url.scheme()
            )));
        }
        return Ok(url);
    }
    let mut url = Url::parse(&with_scheme).map_err(|e| UrlError::Invalid(e.to_string()))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(UrlError::Invalid(format!(
            "Unsupported scheme: {}",
            url.scheme()
        )));
    }
    if !enabled.is_empty() {
        let mut pairs = url.query_pairs_mut();
        for p in enabled {
            pairs.append_pair(&p.key, &p.value);
        }
    }
    Ok(url)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{KeyValue, RequestDraft};

    fn draft(url: &str) -> RequestDraft {
        RequestDraft {
            url: url.into(),
            ..Default::default()
        }
    }

    #[test]
    fn empty_url_is_error() {
        assert_eq!(build_url(&draft("   ")), Err(UrlError::Empty));
    }

    #[test]
    fn missing_scheme_defaults_to_http() {
        let u = build_url(&draft("example.com/a")).unwrap();
        assert_eq!(u.as_str(), "http://example.com/a");
    }

    #[test]
    fn unsupported_scheme_is_error() {
        assert!(matches!(
            build_url(&draft("ftp://x.com")),
            Err(UrlError::Invalid(_))
        ));
    }

    #[test]
    fn substitutes_enabled_path_params() {
        let mut d = draft("https://x.com/users/{id}/posts/{post}");
        d.path_params = vec![
            KeyValue::new("id", "42"),
            KeyValue {
                enabled: false,
                ..KeyValue::new("post", "9")
            },
        ];
        let u = build_url(&d).unwrap();
        assert_eq!(u.path(), "/users/42/posts/%7Bpost%7D");
    }

    #[test]
    fn appends_enabled_query_params_and_keeps_existing() {
        let mut d = draft("https://x.com/s?q=1");
        d.params = vec![
            KeyValue::new("page", "2"),
            KeyValue {
                enabled: false,
                ..KeyValue::new("skip", "x")
            },
            KeyValue::new("", "ignored-empty-key"),
            KeyValue::new("t", "a b"),
        ];
        let u = build_url(&d).unwrap();
        assert_eq!(u.query(), Some("q=1&page=2&t=a+b"));
    }

    #[test]
    fn no_params_leaves_query_untouched() {
        let u = build_url(&draft("https://x.com/s")).unwrap();
        assert_eq!(u.as_str(), "https://x.com/s");
    }

    #[test]
    fn extracts_path_param_names_in_order_without_duplicates() {
        assert_eq!(
            extract_path_params("/a/{id}/b/{id}/{name}?x={}"),
            vec!["id".to_string(), "name".to_string()]
        );
        assert!(extract_path_params("https://x.com/plain").is_empty());
        assert!(extract_path_params("https://x.com/{unclosed").is_empty());
    }

    #[test]
    fn path_param_values_are_encoded_as_single_segment() {
        let mut d = draft("https://x.com/files/{name}");
        d.path_params = vec![KeyValue::new("name", "a/b c")];
        assert_eq!(build_url(&d).unwrap().path(), "/files/a%2Fb%20c");
    }

    #[test]
    fn path_param_values_are_not_resubstituted() {
        let mut d = draft("https://x.com/users/{id}");
        d.path_params = vec![KeyValue::new("id", "{post}"), KeyValue::new("post", "999")];
        assert_eq!(build_url(&d).unwrap().path(), "/users/%7Bpost%7D");
    }

    #[test]
    fn scheme_in_query_does_not_count_as_url_scheme() {
        let u = build_url(&draft("localhost:8080/cb?to=https://x")).unwrap();
        assert_eq!(u.scheme(), "http");
        assert_eq!(u.host_str(), Some("localhost"));
        assert_eq!(u.port(), Some(8080));
        assert_eq!(u.query(), Some("to=https://x"));
        assert!(has_scheme("https://a.b"));
        assert!(has_scheme("h2+c.x://a"));
        assert!(!has_scheme("localhost:8080/cb?to=https://x"));
        assert!(!has_scheme("1abc://x"));
        assert!(!has_scheme("example.com/a"));
    }

    #[test]
    fn encode_url_false_preserves_pre_encoded_segments_and_queries() {
        let mut d = draft("https://x.com/files/{name}");
        d.path_params = vec![KeyValue::new("name", "a%2Fb")];
        d.params = vec![KeyValue::new("q", "hello%20world")];
        // Default encodes `%` to `%25`.
        let encoded = build_url(&d).unwrap();
        assert_eq!(encoded.path(), "/files/a%252Fb");
        assert_eq!(encoded.query(), Some("q=hello%2520world"));

        // Disabled leaves pre-encoded sequences untouched.
        d.options.encode_url = false;
        let raw = build_url(&d).unwrap();
        assert_eq!(raw.path(), "/files/a%2Fb");
        assert_eq!(raw.query(), Some("q=hello%20world"));
    }

    #[test]
    fn query_preview_detects_cross_source_duplicates_and_preserves_wire_order() {
        let table = vec![
            KeyValue::new("delay", "0.1"),
            KeyValue {
                enabled: false,
                ..KeyValue::new("type", "disabled")
            },
        ];
        let preview = preview_query_params(
            "http://127.0.0.1:18765/slow?delay=2&type=json",
            &table,
            true,
        );
        assert_eq!(preview.url_params.len(), 2);
        assert_eq!(preview.enabled_table_count, 1);
        assert_eq!(preview.total_count, 3);
        assert_eq!(preview.cross_source_duplicates, vec!["delay".to_string()]);
        assert!(preview.can_move_safely);
        assert_eq!(
            format_wire_query_preview("http://127.0.0.1:18765/slow?delay=2&type=json", &table),
            "?delay=2&type=json&delay=0.1"
        );

        let (moved_url, moved_params) = move_url_query_to_table(
            "http://127.0.0.1:18765/slow?delay=2&type=json#top",
            &table,
            true,
        )
        .unwrap();
        assert_eq!(moved_url, "http://127.0.0.1:18765/slow#top");
        assert_eq!(moved_params.len(), 4);
        assert_eq!(
            (moved_params[0].key.as_str(), moved_params[0].value.as_str()),
            ("delay", "2")
        );
        assert_eq!(
            (moved_params[1].key.as_str(), moved_params[1].value.as_str()),
            ("type", "json")
        );
        assert_eq!(
            (moved_params[2].key.as_str(), moved_params[2].value.as_str()),
            ("delay", "0.1")
        );
        assert!(!moved_params[3].enabled);
    }

    #[test]
    fn query_move_refuses_pre_encoded_unencoded_mode_or_split_templates() {
        assert!(!preview_query_params("https://x.com/s?q=a%20b", &[], true).can_move_safely);
        assert!(!preview_query_params("https://x.com/s?q=a+b", &[], true).can_move_safely);
        assert!(!preview_query_params("https://x.com/s?q=1", &[], false).can_move_safely);
        assert!(!preview_query_params("https://x.com/s?=onlyval", &[], true).can_move_safely);
        assert!(!preview_query_params("https://x.com/s?a={{x&b=y}}", &[], true).can_move_safely);
        // Balanced template values are safe to move without expanding secrets.
        let ok = preview_query_params("https://x.com/s?token={{api_key}}", &[], true);
        assert!(ok.can_move_safely);
        assert_eq!(ok.url_params[0].value, "{{api_key}}");
    }
}
