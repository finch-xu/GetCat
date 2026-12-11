//! JSON with Comments (JSONC) helpers: conditional comment/trailing-comma stripping
//! for outbound payloads and comment-preserving formatting for the editor.
//!
//! Comments supported outside JSON string literals:
//! - Line comments: `// ...` and `# ...`
//! - Block comments: `/* ... */`
//!
//! Stripping follows Yaak's conditional rule: comments (and trailing commas introduced
//! by commenting out fields) are stripped **only** when the resulting payload is valid JSON.
//! Otherwise the original input is returned untouched.

use std::borrow::Cow;
use std::ops::Range;

use crate::body::pretty::{MAX_INDENT_DEPTH, is_valid_json, pretty_json};

const NEWLINE_SPACES: [u8; 1 + MAX_INDENT_DEPTH * 2] = {
    let mut buf = [b' '; 1 + MAX_INDENT_DEPTH * 2];
    buf[0] = b'\n';
    buf
};

/// Scans `input` for JSONC comments outside string literals.
/// Returns `None` if an unclosed `/*` block comment is encountered.
fn scan_comments(input: &str) -> Option<Vec<Range<usize>>> {
    let bytes = input.as_bytes();
    let mut spans = Vec::new();
    let mut in_str = false;
    let mut escaped = false;
    let mut i = 0;

    while i < bytes.len() {
        if in_str {
            if escaped {
                escaped = false;
                i += 1;
                continue;
            }
            match memchr::memchr2(b'"', b'\\', &bytes[i..]) {
                Some(rel) => {
                    let hit = i + rel;
                    if bytes[hit] == b'\\' {
                        escaped = true;
                    } else {
                        in_str = false;
                    }
                    i = hit + 1;
                }
                None => break,
            }
            continue;
        }

        match bytes[i] {
            b'"' => {
                in_str = true;
                i += 1;
            }
            b'/' if bytes.get(i + 1) == Some(&b'/') => {
                let start = i;
                i += 2;
                while i < bytes.len() && bytes[i] != b'\n' && bytes[i] != b'\r' {
                    i += 1;
                }
                spans.push(start..i);
            }
            b'#' => {
                let start = i;
                i += 1;
                while i < bytes.len() && bytes[i] != b'\n' && bytes[i] != b'\r' {
                    i += 1;
                }
                spans.push(start..i);
            }
            b'/' if bytes.get(i + 1) == Some(&b'*') => {
                let start = i;
                i += 2;
                let mut closed = None;
                while i + 1 < bytes.len() {
                    if bytes[i] == b'*' && bytes[i + 1] == b'/' {
                        closed = Some(i + 2);
                        break;
                    }
                    i += 1;
                }
                let end = closed?;
                spans.push(start..end);
                i = end;
            }
            _ => i += 1,
        }
    }

    Some(spans)
}

/// Returns byte ranges of `//`, `#`, and closed `/* ... */` comments outside JSON strings.
/// Returns an empty `Vec` if there are no comments or if a block comment is unclosed.
pub fn comment_spans(input: &str) -> Vec<Range<usize>> {
    scan_comments(input).unwrap_or_default()
}

/// Removes trailing commas immediately before `}` or `]` outside JSON string literals.
fn strip_trailing_commas(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut in_str = false;
    let mut escaped = false;
    let mut i = 0;

    while i < bytes.len() {
        if in_str {
            if escaped {
                escaped = false;
                out.push(bytes[i] as char);
                i += 1;
                continue;
            }
            match memchr::memchr2(b'"', b'\\', &bytes[i..]) {
                Some(rel) => {
                    let hit = i + rel;
                    out.push_str(&input[i..=hit]);
                    if bytes[hit] == b'\\' {
                        escaped = true;
                    } else {
                        in_str = false;
                    }
                    i = hit + 1;
                }
                None => {
                    out.push_str(&input[i..]);
                    break;
                }
            }
            continue;
        }

        if bytes[i] == b'"' {
            in_str = true;
            out.push('"');
            i += 1;
            continue;
        }

        if bytes[i] == b',' {
            let mut j = i + 1;
            while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            if matches!(bytes.get(j), Some(b'}' | b']')) {
                // Drop this trailing comma; preserve the whitespace after it.
                i += 1;
                continue;
            }
        }

        // Copy up to the next `"` or `,` (or one UTF-8 char if `bytes[i]` is non-ASCII).
        let start = i;
        i += 1;
        while i < bytes.len() && !matches!(bytes[i], b'"' | b',') {
            i += 1;
        }
        out.push_str(&input[start..i]);
    }

    out
}

/// Strips `//`, `#`, and `/* ... */` comments (and trailing commas revealed by stripping
/// comments) **only** when the stripped result is valid JSON.
///
/// If the input contains no comments, has an unclosed block comment, or is still not valid
/// JSON after stripping, returns `Cow::Borrowed(input)` unchanged.
pub fn strip_json_comments(input: &str) -> Cow<'_, str> {
    if !input.as_bytes().iter().any(|&b| matches!(b, b'/' | b'#')) {
        return Cow::Borrowed(input);
    }
    let Some(spans) = scan_comments(input) else {
        return Cow::Borrowed(input);
    };
    if spans.is_empty() {
        return Cow::Borrowed(input);
    }

    let mut no_comments = String::with_capacity(input.len());
    let mut cursor = 0;
    for span in &spans {
        no_comments.push_str(&input[cursor..span.start]);
        let comment = &input[span.clone()];
        if comment.starts_with("/*") {
            let newlines = comment.bytes().filter(|&b| b == b'\n').count();
            if newlines > 0 {
                for _ in 0..newlines {
                    no_comments.push('\n');
                }
            } else {
                // Keep a single space so adjacent tokens like `1/*c*/2` never fuse into `12`.
                no_comments.push(' ');
            }
        }
        cursor = span.end;
    }
    no_comments.push_str(&input[cursor..]);

    let candidate = if no_comments.as_bytes().contains(&b',') {
        strip_trailing_commas(&no_comments)
    } else {
        no_comments
    };

    if is_valid_json(candidate.as_bytes()) {
        Cow::Owned(candidate)
    } else {
        Cow::Borrowed(input)
    }
}

#[inline]
fn newline(out: &mut Vec<u8>, depth: usize) {
    out.extend_from_slice(&NEWLINE_SPACES[..1 + depth.min(MAX_INDENT_DEPTH) * 2]);
}

/// Formats JSON or JSONC while preserving comments (`//`, `#`, `/* ... */`) and object key order.
/// Returns `None` if the input is not valid UTF-8 or is not valid JSON even after stripping comments.
pub fn pretty_jsonc(input: &[u8]) -> Option<Vec<u8>> {
    let s = std::str::from_utf8(input).ok()?;
    let spans = scan_comments(s)?;
    if spans.is_empty() {
        return is_valid_json(input).then(|| pretty_json(input));
    }

    let stripped = strip_json_comments(s);
    if !is_valid_json(stripped.as_bytes()) {
        return None;
    }

    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len() + bytes.len() / 2);
    let mut depth: usize = 0;
    let mut in_str = false;
    let mut escaped = false;
    let mut pending_open: Option<u8> = None;
    let mut pending_newline = false;
    let mut had_inline_token = false;
    let mut span_ix = 0usize;
    let mut i = 0usize;

    while i < bytes.len() {
        if in_str {
            if escaped {
                out.push(bytes[i]);
                escaped = false;
                i += 1;
                continue;
            }
            match memchr::memchr2(b'"', b'\\', &bytes[i..]) {
                Some(rel) => {
                    let hit = i + rel;
                    out.extend_from_slice(&bytes[i..=hit]);
                    if bytes[hit] == b'\\' {
                        escaped = true;
                    } else {
                        in_str = false;
                    }
                    i = hit + 1;
                }
                None => {
                    out.extend_from_slice(&bytes[i..]);
                    break;
                }
            }
            continue;
        }

        if let Some(span) = spans.get(span_ix)
            && i == span.start
        {
            let comment = &bytes[span.clone()];
            let is_line_comment = comment.starts_with(b"//") || comment.starts_with(b"#");
            if had_inline_token {
                if pending_open.take().is_some() {
                    depth += 1;
                }
                out.push(b' ');
                out.extend_from_slice(comment);
                if is_line_comment {
                    pending_newline = true;
                }
            } else {
                if pending_open.take().is_some() {
                    depth += 1;
                    newline(&mut out, depth);
                } else if pending_newline {
                    newline(&mut out, depth);
                }
                out.extend_from_slice(comment);
                pending_newline = true;
            }
            span_ix += 1;
            i = span.end;
            continue;
        }

        let b = bytes[i];
        i += 1;

        if b == b'\n' {
            had_inline_token = false;
            continue;
        }
        if b.is_ascii_whitespace() {
            continue;
        }

        if let Some(closer) = pending_open.take() {
            if b == closer {
                out.push(b);
                had_inline_token = true;
                pending_newline = false;
                continue;
            }
            depth += 1;
            newline(&mut out, depth);
            pending_newline = false;
        } else if pending_newline && !matches!(b, b'}' | b']') {
            newline(&mut out, depth);
            pending_newline = false;
        }

        match b {
            b'"' => {
                in_str = true;
                had_inline_token = true;
                out.push(b);
            }
            b'{' => {
                out.push(b);
                pending_open = Some(b'}');
                had_inline_token = true;
            }
            b'[' => {
                out.push(b);
                pending_open = Some(b']');
                had_inline_token = true;
            }
            b'}' | b']' => {
                depth = depth.saturating_sub(1);
                newline(&mut out, depth);
                out.push(b);
                pending_newline = false;
                had_inline_token = true;
            }
            b',' => {
                out.push(b);
                pending_newline = true;
                had_inline_token = true;
            }
            b':' => {
                out.extend_from_slice(b": ");
                had_inline_token = true;
            }
            _ => {
                out.push(b);
                had_inline_token = true;
            }
        }
    }

    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_line_hash_and_block_comments_when_valid_json() {
        let input = r#"{
  // line comment
  "url": "https://example.com/a//b#c", // trailing comment
  # hash comment
  "desc": "/* inside string */",
  /* block comment */
  "n": /* inline */ 42
}"#;
        let stripped = strip_json_comments(input);
        assert!(matches!(stripped, Cow::Owned(_)));
        let v: serde_json::Value = serde_json::from_str(&stripped).unwrap();
        assert_eq!(v["url"], "https://example.com/a//b#c");
        assert_eq!(v["desc"], "/* inside string */");
        assert_eq!(v["n"], 42);
    }

    #[test]
    fn handles_escaped_quotes_before_comment_tokens() {
        let input = "{\n  \"q\": \"a\\\"//still-string\",\n  // real comment\n  \"ok\": true\n}";
        let stripped = strip_json_comments(input);
        let v: serde_json::Value = serde_json::from_str(&stripped).unwrap();
        assert_eq!(v["q"], "a\"//still-string");
        assert_eq!(v["ok"], true);
    }

    #[test]
    fn strips_trailing_comma_revealed_by_commenting_out_last_field() {
        let input = "{\n  \"a\": 1,\n  // \"b\": 2\n}";
        let stripped = strip_json_comments(input);
        let v: serde_json::Value = serde_json::from_str(&stripped).unwrap();
        assert_eq!(v, serde_json::json!({ "a": 1 }));

        let arr = "[\n  1,\n  # 2\n]";
        let v: serde_json::Value = serde_json::from_str(&strip_json_comments(arr)).unwrap();
        assert_eq!(v, serde_json::json!([1]));
    }

    #[test]
    fn returns_borrowed_unchanged_for_plain_json_or_non_json_or_unclosed_block() {
        let plain = r#"{"a":1,"url":"https://x/#y"}"#;
        assert!(matches!(strip_json_comments(plain), Cow::Borrowed(_)));

        let invalid = "{\n  // comment\n  \"a\": not_json\n}";
        assert!(matches!(strip_json_comments(invalid), Cow::Borrowed(_)));
        assert_eq!(strip_json_comments(invalid), invalid);

        let unclosed = "{\n  /* unclosed\n  \"a\": 1\n}";
        assert!(matches!(strip_json_comments(unclosed), Cow::Borrowed(_)));

        // Block comment between digits does not fuse `1/*c*/2` into valid `12`.
        let fused = "[1/*c*/2]";
        assert!(matches!(strip_json_comments(fused), Cow::Borrowed(_)));
    }

    #[test]
    fn pretty_jsonc_preserves_comments_key_order_and_is_idempotent() {
        let input = "{\n// top\n\"z\":1, // inline\n// mid\n\"a\":[1,2], /* block */\n# tail\n}";
        let once = String::from_utf8(pretty_jsonc(input.as_bytes()).unwrap()).unwrap();
        assert!(once.contains("// top"));
        assert!(once.contains("// inline"));
        assert!(once.contains("// mid"));
        assert!(once.contains("/* block */"));
        assert!(once.contains("# tail"));
        assert!(once.find("\"z\"").unwrap() < once.find("\"a\"").unwrap());
        let twice = String::from_utf8(pretty_jsonc(once.as_bytes()).unwrap()).unwrap();
        assert_eq!(once, twice, "pretty_jsonc must be idempotent");
    }

    #[test]
    fn pretty_jsonc_rejects_trailing_comma_without_comments_and_broken_jsonc() {
        assert_eq!(pretty_jsonc(br#"{"a": 1,}"#), None);
        assert_eq!(pretty_jsonc(b"{\n// comment\n\"a\":\n}"), None);
        assert_eq!(pretty_jsonc(b"{\n/* unclosed\n\"a\": 1\n}"), None);
    }
}
