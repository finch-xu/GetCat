//! 命令面板用的模糊匹配：查询的字符按顺序出现在文本里即命中（子序列），再按「像不像」打分。
//!
//! 加分：在单词开头（文本开头、分隔符或小写→大写之后）、紧接上一个命中字符、命中在文本开头；
//! 减分：命中之间隔得远。大小写不敏感。打分只用于同一次查询内排序，绝对值没有意义。

/// 命中结果：分数越高越像；`positions` 是命中字符在文本里的字符下标（供高亮）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FuzzyMatch {
    pub score: u32,
    pub positions: Vec<usize>,
}

const BASE: i64 = 16;
const WORD_START: i64 = 16;
const CONSECUTIVE: i64 = 28;
const FIRST_CHAR: i64 = 12;
const GAP: i64 = 2;
/// 只看文本前这么多个字符：打分是 O(查询 × 文本²)，长 URL 不该拖慢每次按键。
const MAX_TEXT_CHARS: usize = 256;

/// 空查询算命中（分数 0）；查询里的空白被忽略。
pub fn score(query: &str, text: &str) -> Option<FuzzyMatch> {
    let needle: Vec<char> = query
        .chars()
        .filter(|c| !c.is_whitespace())
        .flat_map(char::to_lowercase)
        .collect();
    if needle.is_empty() {
        return Some(FuzzyMatch {
            score: 0,
            positions: Vec::new(),
        });
    }
    // 先确认是子序列（从左贪心），不是就直接返回，避免为未命中候选分配 chars / lower
    let mut probe = 0;
    for c in text.chars().take(MAX_TEXT_CHARS) {
        let lc = c.to_lowercase().next().unwrap_or(c);
        if lc == needle[probe] {
            probe += 1;
            if probe == needle.len() {
                break;
            }
        }
    }
    if probe < needle.len() {
        return None;
    }
    let chars: Vec<char> = text.chars().take(MAX_TEXT_CHARS).collect();
    let lower: Vec<char> = chars
        .iter()
        .map(|c| c.to_lowercase().next().unwrap_or(*c))
        .collect();
    // 动态规划找最佳对齐：best[i * m + j] = needle[..=i] 以 text[j] 结尾的最高分
    let n = needle.len();
    let m = lower.len();
    let neg = i64::MIN / 4;
    let mut best = vec![neg; n * m];
    let mut from = vec![u16::MAX; n * m];
    for j in 0..m {
        if lower[j] == needle[0] {
            best[j] =
                BASE + bonus(&chars, j) + if j == 0 { FIRST_CHAR } else { 0 } - (j as i64).min(10);
        }
    }
    for i in 1..n {
        let (prev_all, cur_all) = best.split_at_mut(i * m);
        let prev_row = &prev_all[(i - 1) * m..];
        let cur_row = &mut cur_all[..m];
        let from_row = &mut from[i * m..(i + 1) * m];
        // Gap penalty saturates at 8 (`-GAP * 8`), so maintain the running best over `k <= j - 9`.
        let mut best_far = neg;
        let mut arg_far = u16::MAX;
        for j in i..m {
            if j >= i + 8 {
                let k = j - 9;
                let prev = prev_row[k];
                if prev != neg && prev > best_far {
                    best_far = prev;
                    arg_far = k as u16;
                }
            }
            if lower[j] != needle[i] {
                continue;
            }
            let (mut top, mut arg) = if arg_far != u16::MAX {
                (best_far - GAP * 8, arg_far)
            } else {
                (neg, u16::MAX)
            };
            let k_start = (i - 1).max(j.saturating_sub(8));
            for (offset, &prev) in prev_row[k_start..j].iter().enumerate() {
                if prev == neg {
                    continue;
                }
                let k = k_start + offset;
                let gap = (j - k - 1) as i64;
                let step = if gap == 0 {
                    CONSECUTIVE
                } else {
                    -GAP * gap.min(8)
                };
                let s = prev + step;
                if s > top {
                    top = s;
                    arg = k as u16;
                }
            }
            if arg != u16::MAX {
                cur_row[j] = top + BASE + bonus(&chars, j);
                from_row[j] = arg;
            }
        }
    }
    let last_row = &best[(n - 1) * m..n * m];
    let (end, total) = last_row
        .iter()
        .copied()
        .enumerate()
        .filter(|(_, s)| *s > neg)
        .max_by_key(|(j, s)| (*s, std::cmp::Reverse(*j)))?;
    let mut positions = vec![0; n];
    let mut j = end;
    for i in (0..n).rev() {
        positions[i] = j;
        if i > 0 {
            j = from[i * m + j] as usize;
        }
    }
    Some(FuzzyMatch {
        score: total.max(1) as u32,
        positions,
    })
}

fn bonus(chars: &[char], j: usize) -> i64 {
    if j == 0 {
        return WORD_START;
    }
    let prev = chars[j - 1];
    let cur = chars[j];
    if !prev.is_alphanumeric() || (prev.is_lowercase() && cur.is_uppercase()) {
        WORD_START
    } else {
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(q: &str, t: &str) -> u32 {
        score(q, t).map(|m| m.score).unwrap_or(0)
    }

    #[test]
    fn fuzzy_no_match() {
        assert!(score("xyz", "Get users").is_none());
        assert!(score("sg", "Get users").is_none(), "顺序不对不算");
        assert_eq!(score("", "anything").unwrap().score, 0);
    }

    #[test]
    fn fuzzy_subsequence_and_ranking() {
        // 单词开头的命中胜过词中间的
        assert!(s("gu", "Get users") > s("gu", "debug output"));
        // 连续命中胜过分散
        assert!(s("user", "users list") > s("user", "u-s-e-r"));
        // 前缀胜过中间
        assert!(s("new", "New Tab") > s("new", "Open new window"));
        // 驼峰算单词开头
        assert!(s("ct", "closeTab") > s("ct", "select"));
        // 大小写不敏感
        assert!(score("GET", "get users").is_some());
    }

    #[test]
    fn fuzzy_positions() {
        let m = score("gus", "Get users").unwrap();
        assert_eq!(m.positions, vec![0, 4, 5]);
        let m = score("ab", "xaxb ab").unwrap();
        // 选更好的那组：词开头的 a 接连续的 b
        assert_eq!(m.positions, vec![5, 6]);
        // 多字节字符按字符下标
        let m = score("用户", "获取用户列表").unwrap();
        assert_eq!(m.positions, vec![2, 3]);
    }

    /// Reference O(N * M^2) DP to verify the O(N * M) prefix-max optimization produces identical
    /// scores and tie-breaking positions across wide gaps (> 8) and repeated characters.
    fn score_reference(query: &str, text: &str) -> Option<FuzzyMatch> {
        let needle: Vec<char> = query
            .chars()
            .filter(|c| !c.is_whitespace())
            .flat_map(char::to_lowercase)
            .collect();
        if needle.is_empty() {
            return Some(FuzzyMatch {
                score: 0,
                positions: Vec::new(),
            });
        }
        let chars: Vec<char> = text.chars().take(MAX_TEXT_CHARS).collect();
        let lower: Vec<char> = chars
            .iter()
            .map(|c| c.to_lowercase().next().unwrap_or(*c))
            .collect();
        let n = needle.len();
        let m = lower.len();
        let neg = i64::MIN / 4;
        let mut best = vec![vec![neg; m]; n];
        let mut from = vec![vec![usize::MAX; m]; n];
        for j in 0..m {
            if lower[j] == needle[0] {
                best[0][j] = BASE + bonus(&chars, j) + if j == 0 { FIRST_CHAR } else { 0 }
                    - (j as i64).min(10);
            }
        }
        for i in 1..n {
            for j in i..m {
                if lower[j] != needle[i] {
                    continue;
                }
                let mut top = neg;
                let mut arg = usize::MAX;
                for (k, &prev) in best[i - 1].iter().enumerate().take(j).skip(i - 1) {
                    if prev == neg {
                        continue;
                    }
                    let gap = (j - k - 1) as i64;
                    let step = if gap == 0 {
                        CONSECUTIVE
                    } else {
                        -GAP * gap.min(8)
                    };
                    let s = prev + step;
                    if s > top {
                        top = s;
                        arg = k;
                    }
                }
                if arg != usize::MAX {
                    best[i][j] = top + BASE + bonus(&chars, j);
                    from[i][j] = arg;
                }
            }
        }
        let (end, total) = (0..m)
            .map(|j| (j, best[n - 1][j]))
            .filter(|(_, s)| *s > neg)
            .max_by_key(|(j, s)| (*s, std::cmp::Reverse(*j)))?;
        let mut positions = vec![0; n];
        let mut j = end;
        for i in (0..n).rev() {
            positions[i] = j;
            if i > 0 {
                j = from[i][j];
            }
        }
        Some(FuzzyMatch {
            score: total.max(1) as u32,
            positions,
        })
    }

    #[test]
    fn optimized_dp_matches_reference_across_wide_gaps_and_ties() {
        let cases = [
            ("abc", "a0123456789b0123456789c"),
            ("abc", "a_xxxxxxxxxx_a_yyyyyyyyyy_b_zzzzzzzzzz_c"),
            (
                "api",
                "https://api.example.com/v1/applications/internal/api/items",
            ),
            (
                "usrid",
                "GET /v2/organizations/org-12345/users/userId/profile",
            ),
            ("aaa", "a a a a a a a a a a a a a a a"),
            ("ab", "axxxxxxxxbxxxxxxxxab"),
            ("getuser", "get_very_long_segment_here_user_list_getUser"),
            ("miss", "https://example.com/not-here"),
        ];
        for (q, t) in cases {
            assert_eq!(score(q, t), score_reference(q, t), "q={q:?} t={t:?}");
        }
    }
}
