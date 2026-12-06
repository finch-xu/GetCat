//! 两次响应的逐行对比。两边都是 JSON 时先统一美化，比的是内容而不是空白与换行。

use std::borrow::Cow;

use similar::{ChangeTag, TextDiff};

/// 单边超过这个大小不比：逐行 diff 是 O(N·D)，几 MB 的正文会卡住几秒，结果也没法看。
pub const MAX_DIFF_BYTES: usize = 2 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiffTag {
    Equal,
    Delete,
    Insert,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffLine {
    pub tag: DiffTag,
    /// 左边（旧）的行号，从 1 开始；新增行没有。
    pub old_line: Option<usize>,
    /// 右边（新）的行号；删除行没有。
    pub new_line: Option<usize>,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DiffError {
    #[error("too large to compare ({0} bytes)")]
    TooLarge(usize),
}

/// 逐行对比 `old` 与 `new`。
pub fn lines(old: &str, new: &str) -> Result<Vec<DiffLine>, DiffError> {
    for side in [old, new] {
        if side.len() > MAX_DIFF_BYTES {
            return Err(DiffError::TooLarge(side.len()));
        }
    }
    let (old, new) = normalize_pair(old, new);
    let diff = TextDiff::from_lines(old.as_ref(), new.as_ref());
    Ok(diff
        .iter_all_changes()
        .map(|c| DiffLine {
            tag: match c.tag() {
                ChangeTag::Equal => DiffTag::Equal,
                ChangeTag::Delete => DiffTag::Delete,
                ChangeTag::Insert => DiffTag::Insert,
            },
            old_line: c.old_index().map(|i| i + 1),
            new_line: c.new_index().map(|i| i + 1),
            text: c.value().trim_end_matches(['\n', '\r']).to_string(),
        })
        .collect())
}

/// (删除行数, 新增行数)。
pub fn counts(diff: &[DiffLine]) -> (usize, usize) {
    diff.iter().fold((0, 0), |(d, i), l| match l.tag {
        DiffTag::Delete => (d + 1, i),
        DiffTag::Insert => (d, i + 1),
        DiffTag::Equal => (d, i),
    })
}

/// 两边都能解析成 JSON 时都美化；否则原样（只有一边是 JSON 时美化反而制造差异）。
fn normalize_pair<'a>(old: &'a str, new: &'a str) -> (Cow<'a, str>, Cow<'a, str>) {
    if crate::body::pretty::is_valid_json(old.as_bytes())
        && crate::body::pretty::is_valid_json(new.as_bytes())
        && let (Ok(a), Ok(b)) = (
            serde_json::from_str::<serde_json::Value>(old),
            serde_json::from_str::<serde_json::Value>(new),
        )
        && let (Ok(a), Ok(b)) = (
            serde_json::to_string_pretty(&a),
            serde_json::to_string_pretty(&b),
        )
    {
        return (Cow::Owned(a), Cow::Owned(b));
    }
    (Cow::Borrowed(old), Cow::Borrowed(new))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diff_lines_marks_changes() {
        let d = lines("a\nb\nc\n", "a\nB\nc\nd\n").unwrap();
        let tags: Vec<(DiffTag, &str)> = d.iter().map(|l| (l.tag, l.text.as_str())).collect();
        assert_eq!(
            tags,
            [
                (DiffTag::Equal, "a"),
                (DiffTag::Delete, "b"),
                (DiffTag::Insert, "B"),
                (DiffTag::Equal, "c"),
                (DiffTag::Insert, "d"),
            ]
        );
        assert_eq!(d[1].old_line, Some(2));
        assert_eq!(d[1].new_line, None);
        assert_eq!(d[4].new_line, Some(4));
        assert_eq!(counts(&d), (1, 2));
    }

    #[test]
    fn json_is_pretty_printed_before_diff() {
        let d = lines(r#"{"a":1,"b":2}"#, "{\n  \"a\": 1,\n  \"b\": 3\n}").unwrap();
        assert_eq!(counts(&d), (1, 1));
        assert!(
            d.iter()
                .any(|l| l.tag == DiffTag::Insert && l.text.contains("\"b\": 3"))
        );
        // 只有一边是 JSON：不美化，按原文比
        let d = lines(r#"{"a":1}"#, "not json").unwrap();
        assert_eq!(counts(&d), (1, 1));
        assert_eq!(d[0].text, r#"{"a":1}"#);
    }

    #[test]
    fn diff_refuses_huge_inputs() {
        let big = "x".repeat(MAX_DIFF_BYTES + 1);
        assert_eq!(
            lines(&big, "y").unwrap_err(),
            DiffError::TooLarge(MAX_DIFF_BYTES + 1)
        );
        assert!(lines("", "").unwrap().is_empty());
    }
}
