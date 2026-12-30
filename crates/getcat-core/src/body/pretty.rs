//! 单遍、无 DOM 的 JSON 美化器。
//!
//! 只追踪"是否在字符串内 / 是否在转义中 / 嵌套深度"，O(n) 时间、O(1) 额外状态，
//! 不校验合法性（非法输入尽力缩进、绝不 panic）。

use std::sync::atomic::{AtomicBool, Ordering};

use crate::body::line_index::LineIndex;
use crate::body::text::TextDoc;

pub const CHECK_INTERVAL: usize = 1 << 20;
/// 缩进深度上限：更深的层级不再增加缩进。没有上限时，10 万层嵌套的 `[[[[…` 会让输出按深度平方膨胀
/// （每层一行、每行 2·深度 个空格），远超 1.5× 的预分配与 3× 的内存预算。
pub const MAX_INDENT_DEPTH: usize = 64;
const NEWLINE_SPACES: [u8; 1 + MAX_INDENT_DEPTH * 2] = {
    let mut buf = [b' '; 1 + MAX_INDENT_DEPTH * 2];
    buf[0] = b'\n';
    buf
};

/// Above this buffer capacity, grow in fixed [`CHUNKED_GROWTH_STEP`] increments via
/// `reserve_exact` instead of `Vec`'s default 2× doubling, preventing transient 150+ MiB spikes
/// on dense compact JSON without needing a trailing `shrink_to_fit()` copy.
const CHUNKED_GROWTH_THRESHOLD: usize = 16 * 1024 * 1024;
const CHUNKED_GROWTH_STEP: usize = 8 * 1024 * 1024;
/// Shrink `LineIndex` starts vector if trailing unused capacity exceeds this many entries (1 MiB).
const LINE_STARTS_SHRINK_EXCESS: usize = 256 * 1024;

/// 输入是否是合法 JSON。走 serde 的解析器，但用 `IgnoredAny` 丢弃所有值：不建 DOM、不分配。
///
/// [`pretty_json`] 对非法输入只做尽力缩进、从不报错，所以「格式化请求体」这类由用户触发、
/// 需要给出失败反馈的场景，得先过这道把关。
pub fn is_valid_json(input: &[u8]) -> bool {
    serde_json::from_slice::<serde::de::IgnoredAny>(input).is_ok()
}

pub fn pretty_json(input: &[u8]) -> Vec<u8> {
    pretty_json_cancellable(input, || false).expect("never cancelled")
}

pub fn pretty_json_cancellable(
    input: &[u8],
    should_cancel: impl FnMut() -> bool,
) -> Option<Vec<u8>> {
    pretty_json_core::<false>(input, should_cancel).map(|(out, _, _)| out)
}

/// Formats JSON and builds a [`TextDoc`] (text + [`LineIndex`] + longest line) in a single pass.
///
/// Validates input UTF-8 once up front; when valid, skips re-validating the formatted output and
/// skips both `memchr` passes in `LineIndex::build_cancellable`. Falls back cleanly to lossy
/// UTF-8 + standard indexing if the input contains invalid UTF-8 bytes.
pub fn pretty_json_to_text_doc(input: &[u8]) -> TextDoc {
    pretty_json_to_text_doc_with(input, || false).expect("never cancelled")
}

/// Cancellable variant of [`pretty_json_to_text_doc`] taking an `AtomicBool` cancel flag.
pub fn pretty_json_to_text_doc_cancellable(input: &[u8], cancel: &AtomicBool) -> Option<TextDoc> {
    pretty_json_to_text_doc_with(input, || cancel.load(Ordering::Relaxed))
}

/// Cancellable variant of [`pretty_json_to_text_doc`] taking a closure predicate.
pub fn pretty_json_to_text_doc_with(
    input: &[u8],
    mut should_cancel: impl FnMut() -> bool,
) -> Option<TextDoc> {
    if should_cancel() {
        return None;
    }
    if std::str::from_utf8(input).is_ok() {
        let (out, starts, longest_line) = pretty_json_core::<true>(input, should_cancel)?;
        debug_assert!(
            std::str::from_utf8(&out).is_ok(),
            "pretty_json must preserve UTF-8 validity"
        );
        // SAFETY: `input` was validated as UTF-8 above, and `pretty_json_core` only copies
        // slices verbatim (stopping only on ASCII bytes < 0x80) and inserts ASCII bytes.
        let text = unsafe { String::from_utf8_unchecked(out) };
        let index = LineIndex::from_parts(starts, text.len());
        Some(TextDoc::from_parts(text, index, longest_line))
    } else {
        let (out, _, _) = pretty_json_core::<false>(input, &mut should_cancel)?;
        TextDoc::from_bytes_cancellable(out, should_cancel)
    }
}

#[inline]
fn initial_capacity(input_len: usize) -> usize {
    // 1.5× covers typical record-style JSON (~1.25×–1.45×) in a single allocation, avoiding a
    // full-buffer realloc copy (which doubles transient peak working set on Windows VirtualAlloc).
    // Untouched tail pages stay unmapped under demand-zero paging; denser inputs grow in 8 MiB steps.
    input_len.saturating_add(input_len / 2)
}

#[cold]
#[inline(never)]
fn grow_capacity(out: &mut Vec<u8>, additional: usize) {
    if out.capacity() >= CHUNKED_GROWTH_THRESHOLD {
        let extra = additional.max(CHUNKED_GROWTH_STEP);
        out.reserve_exact(extra);
    } else {
        out.reserve(additional);
    }
}

#[inline]
fn ensure_capacity(out: &mut Vec<u8>, additional: usize) {
    if out.capacity() - out.len() < additional {
        grow_capacity(out, additional);
    }
}

#[inline]
fn push_byte(out: &mut Vec<u8>, b: u8) {
    ensure_capacity(out, 1);
    out.push(b);
}

#[inline]
fn push_slice(out: &mut Vec<u8>, slice: &[u8]) {
    ensure_capacity(out, slice.len());
    out.extend_from_slice(slice);
}

struct LineTracker {
    starts: Vec<u32>,
    best_ix: Option<usize>,
    best_len: usize,
}

impl LineTracker {
    fn new(input_len: usize) -> Self {
        let est_lines = if input_len == 0 {
            0
        } else {
            (input_len / 32).max(1)
        };
        let mut starts = Vec::with_capacity(est_lines);
        starts.push(0);
        Self {
            starts,
            best_ix: None,
            best_len: 0,
        }
    }

    #[inline]
    fn on_newline(&mut self, nl_pos: usize) {
        let next = nl_pos + 1;
        debug_assert!(next <= u32::MAX as usize);
        let line_ix = self.starts.len() - 1;
        let span_len = next - self.starts[line_ix] as usize;
        if span_len >= self.best_len {
            self.best_len = span_len;
            self.best_ix = Some(line_ix);
        }
        self.starts.push(next as u32);
    }

    fn finish(mut self, total_len: usize) -> (Vec<u32>, Option<usize>) {
        assert!(
            total_len <= u32::MAX as usize,
            "LineIndex supports at most 4 GiB of text"
        );
        if total_len == 0 {
            self.starts.clear();
            return (self.starts, None);
        }
        if self.starts.last() == Some(&(total_len as u32)) {
            self.starts.pop();
        } else {
            let line_ix = self.starts.len() - 1;
            let span_len = total_len - self.starts[line_ix] as usize;
            if span_len >= self.best_len {
                self.best_ix = Some(line_ix);
            }
        }
        if self.starts.capacity() - self.starts.len() > LINE_STARTS_SHRINK_EXCESS {
            self.starts.shrink_to_fit();
        }
        (self.starts, self.best_ix)
    }
}

fn pretty_json_core<const INDEXED: bool>(
    input: &[u8],
    mut should_cancel: impl FnMut() -> bool,
) -> Option<(Vec<u8>, Vec<u32>, Option<usize>)> {
    let input = input.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(input);
    let mut out: Vec<u8> = Vec::with_capacity(initial_capacity(input.len()));
    let mut tracker = if INDEXED {
        Some(LineTracker::new(input.len()))
    } else {
        None
    };
    let mut depth: usize = 0;
    let mut in_str = false;
    let mut escaped = false;
    // 刚读到 `{` / `[`，尚未决定它是空容器（紧凑输出）还是需要换行缩进
    let mut pending_open: Option<u8> = None;
    // 单调递增的取消检查点：无论索引如何推进，每 CHECK_INTERVAL 字节至少检查一次（含 i = 0）
    let mut chunk_start = 0usize;

    while chunk_start < input.len() {
        if should_cancel() {
            return None;
        }
        let chunk_end = (chunk_start + CHECK_INTERVAL).min(input.len());
        let mut i = chunk_start;

        while i < chunk_end {
            if in_str {
                if escaped {
                    let b = input[i];
                    let pos = out.len();
                    push_byte(&mut out, b);
                    if INDEXED
                        && b == b'\n'
                        && let Some(t) = tracker.as_mut()
                    {
                        t.on_newline(pos);
                    }
                    escaped = false;
                    i += 1;
                    continue;
                }
                let found = if INDEXED {
                    memchr::memchr3(b'"', b'\\', b'\n', &input[i..chunk_end])
                } else {
                    memchr::memchr2(b'"', b'\\', &input[i..chunk_end])
                };
                match found {
                    Some(rel) => {
                        let hit = i + rel;
                        push_slice(&mut out, &input[i..=hit]);
                        match input[hit] {
                            b'\\' => escaped = true,
                            b'"' => in_str = false,
                            b'\n' if INDEXED => {
                                if let Some(t) = tracker.as_mut() {
                                    t.on_newline(out.len() - 1);
                                }
                            }
                            _ => {}
                        }
                        i = hit + 1;
                    }
                    None => {
                        push_slice(&mut out, &input[i..chunk_end]);
                        i = chunk_end;
                    }
                }
                continue;
            }

            let b = input[i];
            i += 1;

            if b.is_ascii_whitespace() {
                continue;
            }

            if let Some(closer) = pending_open.take() {
                if b == closer {
                    push_byte(&mut out, b);
                    continue;
                }
                depth += 1;
                newline(&mut out, depth, tracker.as_mut());
            }

            match b {
                b'"' => {
                    in_str = true;
                    push_byte(&mut out, b);
                }
                b'{' => {
                    push_byte(&mut out, b);
                    pending_open = Some(b'}');
                }
                b'[' => {
                    push_byte(&mut out, b);
                    pending_open = Some(b']');
                }
                b'}' | b']' => {
                    depth = depth.saturating_sub(1);
                    newline(&mut out, depth, tracker.as_mut());
                    push_byte(&mut out, b);
                }
                b',' => {
                    push_byte(&mut out, b);
                    newline(&mut out, depth, tracker.as_mut());
                }
                b':' => push_slice(&mut out, b": "),
                _ => push_byte(&mut out, b),
            }
        }
        chunk_start = chunk_end;
    }

    let (starts, longest_line) = match tracker {
        Some(t) => t.finish(out.len()),
        None => (Vec::new(), None),
    };
    Some((out, starts, longest_line))
}

#[inline]
fn newline(out: &mut Vec<u8>, depth: usize, tracker: Option<&mut LineTracker>) {
    let nl_pos = out.len();
    push_slice(out, &NEWLINE_SPACES[..1 + depth.min(MAX_INDENT_DEPTH) * 2]);
    if let Some(t) = tracker {
        t.on_newline(nl_pos);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pretty(s: &str) -> String {
        String::from_utf8(pretty_json(s.as_bytes())).unwrap()
    }

    #[test]
    fn formats_nested_structures() {
        let input = r#"{"a":1,"b":[1,2,{"c":"x}y"}],"d":{},"e":[ ]}"#;
        let expected = "{\n  \"a\": 1,\n  \"b\": [\n    1,\n    2,\n    {\n      \"c\": \"x}y\"\n    }\n  ],\n  \"d\": {},\n  \"e\": []\n}";
        assert_eq!(pretty(input), expected);
    }

    #[test]
    fn validity_check_accepts_only_real_json() {
        assert!(is_valid_json(br#"{"a":1,"b":[1,2,null]}"#));
        assert!(is_valid_json(b"[]"));
        assert!(is_valid_json(b"  {\"a\": 1}  "));
        // 裸标量也是合法 JSON 文档
        assert!(is_valid_json(b"42"));

        assert!(!is_valid_json(b""), "空输入不是合法 JSON");
        assert!(!is_valid_json(b"   "));
        assert!(!is_valid_json(br#"{"a":1,}"#), "尾随逗号");
        assert!(!is_valid_json(br#"{"a":"#), "截断");
        assert!(!is_valid_json(b"{'a':1}"), "单引号");
        assert!(!is_valid_json(&[0xFF, 0xFE, b'{']), "非 UTF-8 字节");
        // pretty_json 对这些只会尽力缩进，不会报错——正是需要这道把关的原因
        assert!(!pretty_json(br#"{"a":1,}"#).is_empty());
    }

    #[test]
    fn is_idempotent() {
        let once = pretty(r#"{"a":[1,{"b":null}],"c":"d"}"#);
        assert_eq!(pretty(&once), once);
    }

    #[test]
    fn preserves_escapes_and_string_contents() {
        assert_eq!(
            pretty(r#"{"q":"a\"b","bs":"\\","sp":"x  y","colon":"a:b"}"#),
            "{\n  \"q\": \"a\\\"b\",\n  \"bs\": \"\\\\\",\n  \"sp\": \"x  y\",\n  \"colon\": \"a:b\"\n}"
        );
    }

    #[test]
    fn passes_through_unicode_bytes() {
        assert_eq!(pretty(r#"{"名":"值"}"#), "{\n  \"名\": \"值\"\n}");
    }

    #[test]
    fn scalar_top_level_unchanged() {
        assert_eq!(pretty("123"), "123");
        assert_eq!(pretty("\"s\""), "\"s\"");
    }

    #[test]
    fn malformed_input_does_not_panic() {
        let _ = pretty_json(b"{{{");
        let _ = pretty_json(b"]]]");
        let _ = pretty_json(b"{\"a\":");
        let _ = pretty_json(&[0xFF, 0xFE, b'{']);
    }

    #[test]
    fn cancellation_checked_at_start() {
        assert_eq!(pretty_json_cancellable(b"{\"a\":1}", || true), None);
    }

    #[test]
    fn cancellation_checked_inside_long_whitespace_runs() {
        let big = format!("[{}]", " ".repeat(2 * CHECK_INTERVAL));
        let mut calls = 0;
        let out = pretty_json_cancellable(big.as_bytes(), || {
            calls += 1;
            calls > 2
        });
        assert_eq!(out, None);
        assert_eq!(calls, 3);
    }

    #[test]
    fn cancellation_checked_every_interval() {
        let big = format!("[{}]", "1,".repeat(CHECK_INTERVAL)); // > 2 MiB
        let mut calls = 0;
        let out = pretty_json_cancellable(big.as_bytes(), || {
            calls += 1;
            calls > 2
        });
        assert_eq!(out, None);
        assert_eq!(calls, 3);
    }

    #[test]
    fn indent_depth_is_capped() {
        let depth = 4 * MAX_INDENT_DEPTH;
        let input = format!("{}1{}", "[".repeat(depth), "]".repeat(depth));
        let out = pretty(&input);
        let max_indent = out
            .lines()
            .map(|l| l.len() - l.trim_start().len())
            .max()
            .unwrap();
        assert_eq!(max_indent, 2 * MAX_INDENT_DEPTH);
        // 输出大小受缩进上限约束：每行最多 2·MAX_INDENT_DEPTH 个空格 + 1 个符号 + 换行
        assert!(
            out.len() <= input.len() * (2 * MAX_INDENT_DEPTH + 2),
            "{}",
            out.len()
        );
        // 结构不变：括号数与输入相同，且仍然幂等
        assert_eq!(out.matches('[').count(), depth);
        assert_eq!(out.matches(']').count(), depth);
        assert_eq!(pretty(&out), out);
    }

    #[test]
    fn escape_spanning_check_interval_boundary_is_preserved() {
        // Place a `\"` escape right across the CHECK_INTERVAL chunk boundary.
        let prefix = "{\"s\":\"";
        let pad_len = CHECK_INTERVAL - prefix.len() - 1;
        let mut input = String::with_capacity(CHECK_INTERVAL + 16);
        input.push_str(prefix);
        input.extend(std::iter::repeat_n('a', pad_len));
        input.push('\\'); // index CHECK_INTERVAL - 1
        input.push('"'); // index CHECK_INTERVAL (escaped quote, must NOT close string)
        input.push_str("tail\",\"b\":1}");
        let out = pretty(&input);
        assert!(out.contains("\\\"tail\","), "escaped quote split string");
        assert!(out.ends_with("\"b\": 1\n}"));
    }

    #[test]
    fn single_pass_text_doc_matches_two_pass_on_all_shapes() {
        let cases: &[&[u8]] = &[
            b"",
            b"   \n\t  ",
            b"42",
            b"{}",
            b"[]",
            br#"{"a":1,"b":[1,2,{"c":"x}y"}],"d":{},"e":[ ]}"#,
            "{\"名\":\"值\",\"list\":[\"a\",\"b\"]}".as_bytes(),
            // Malformed JSON: raw newlines and escaped newlines inside strings, trailing newline.
            b"\"line1\nline2\"",
            b"\"line1\\\nline2\"",
            b"\"unterminated\n",
            b"{{{",
            // Invalid UTF-8 bytes fall back cleanly.
            &[0xFF, 0xFE, b'{', b'"', b'a', b'"', b':', b'1', b'}'],
        ];
        for &input in cases {
            let single = pretty_json_to_text_doc(input);
            let two_pass = TextDoc::from_bytes(pretty_json(input));
            assert_eq!(
                single.text(),
                two_pass.text(),
                "text mismatch for {input:?}"
            );
            assert_eq!(
                single.line_count(),
                two_pass.line_count(),
                "line_count mismatch for {input:?}"
            );
            assert_eq!(
                single.longest_line(),
                two_pass.longest_line(),
                "longest_line mismatch for {input:?}"
            );
            for ix in 0..two_pass.line_count() {
                assert_eq!(single.index().span(ix), two_pass.index().span(ix));
                assert_eq!(single.line(ix), two_pass.line(ix));
            }
        }
    }

    #[test]
    fn single_pass_text_doc_respects_atomic_cancel() {
        let cancel = AtomicBool::new(true);
        assert!(pretty_json_to_text_doc_cancellable(br#"{"a":1}"#, &cancel).is_none());
        cancel.store(false, Ordering::Relaxed);
        let doc = pretty_json_to_text_doc_cancellable(br#"{"a":1}"#, &cancel).unwrap();
        assert_eq!(doc.line_count(), 3);
        assert_eq!(doc.line(1), "  \"a\": 1");
    }

    #[test]
    fn guarded_growth_avoids_doubling_on_dense_json() {
        // Construct > 16 MiB dense JSON (`[1,1,...]`) whose pretty output (~43 MiB) exceeds
        // initial 1.5× capacity (~26 MiB), verifying stepped 8 MiB growth caps excess capacity
        // strictly below CHUNKED_GROWTH_STEP without a doubling spike or shrink_to_fit copy.
        let count = 9_000_000;
        let mut input = Vec::with_capacity(count * 2 + 2);
        input.push(b'[');
        for i in 0..count {
            if i > 0 {
                input.push(b',');
            }
            input.push(b'1');
        }
        input.push(b']');

        let out = pretty_json(&input);
        assert!(
            out.capacity() - out.len() <= CHUNKED_GROWTH_STEP,
            "excess capacity {} exceeded chunked growth step {}",
            out.capacity() - out.len(),
            CHUNKED_GROWTH_STEP,
        );
    }
}
