//! 多语种 Release Notes 提取：从 GitHub Release 正文或 OSS 静态 manifest 的 `notes` 字段中，
//! 按当前界面语言提取对应的 Markdown 片段。
//!
//! 格式约定由 `scripts/ci/render-release-notes.py` 统一产出：
//! ```markdown
//! <!-- getcat-notes:en -->
//! ...English Markdown...
//! <!-- /getcat-notes:en -->
//!
//! <details>
//! <summary>简体中文</summary>
//!
//! <!-- getcat-notes:zh-CN -->
//! ...简体中文 Markdown...
//! <!-- /getcat-notes:zh-CN -->
//!
//! </details>
//! ```
//!
//! HTML 注释在 GitHub 页面上不可见，客户端据此精确切片而不依赖 `<details>` 排版或标题文案。
//! 面对旧版发布正文或无标记正文时自动回退为原文；若原文仅是一条 URL（旧版 `latest.json`
//! 缺少 `notes` 时 `gpui-updater-core` 会回退为 `notes_url`），返回 `None`。

const OPEN_PREFIX: &str = "<!-- getcat-notes:";
const CLOSE_PREFIX: &str = "<!-- /getcat-notes:";
const COMMENT_SUFFIX: &str = "-->";

/// 从多语种 Release Notes 原文中按 `locale` 提取适合展示的 Markdown。
///
/// 匹配顺序：
/// 1. 存在 `<!-- getcat-notes:<lang> -->` 标记时：精确匹配 `locale`（大小写不敏感）→ `en` → 第一个非空语种；
/// 2. 不存在任何标记时：若原文只是单行 `http://` / `https://` 链接则返回 `None`，否则返回去除首尾空白后的原文。
pub fn extract_for_locale(raw: &str, locale: &str) -> Option<String> {
    let sections = parse_marked_sections(raw);
    if !sections.is_empty() {
        let want = locale.trim();
        if let Some((_, body)) = sections
            .iter()
            .find(|(lang, _)| lang.eq_ignore_ascii_case(want))
        {
            return Some((*body).to_string());
        }
        if let Some((_, body)) = sections
            .iter()
            .find(|(lang, _)| lang.eq_ignore_ascii_case("en"))
        {
            return Some((*body).to_string());
        }
        return sections.first().map(|(_, body)| (*body).to_string());
    }

    let trimmed = raw.trim();
    if trimmed.is_empty() || is_bare_url(trimmed) {
        return None;
    }
    Some(trimmed.to_string())
}

/// 顺序解析所有合法且非空的 `<!-- getcat-notes:<lang> --> ... <!-- /getcat-notes:<lang> -->` 区块。
fn parse_marked_sections(raw: &str) -> Vec<(&str, &str)> {
    let mut sections = Vec::new();
    let mut cursor = 0;

    while let Some(rel_open) = raw[cursor..].find(OPEN_PREFIX) {
        let open_start = cursor + rel_open;
        let lang_start = open_start + OPEN_PREFIX.len();
        let Some(rel_open_end) = raw[lang_start..].find(COMMENT_SUFFIX) else {
            break;
        };
        let lang = raw[lang_start..lang_start + rel_open_end].trim();
        let body_start = lang_start + rel_open_end + COMMENT_SUFFIX.len();

        if lang.is_empty() || lang.contains('\n') {
            cursor = body_start;
            continue;
        }

        let Some((body_end, next_cursor)) = find_closing_marker(raw, body_start, lang) else {
            cursor = body_start;
            continue;
        };

        let body = raw[body_start..body_end].trim();
        if !body.is_empty() {
            sections.push((lang, body));
        }
        cursor = next_cursor;
    }

    sections
}

/// 在 `from` 之后查找与 `lang` 匹配的 `<!-- /getcat-notes:<lang> -->`（大小写不敏感，容忍两端空白）。
fn find_closing_marker(raw: &str, from: usize, lang: &str) -> Option<(usize, usize)> {
    let mut pos = from;
    while let Some(rel) = raw[pos..].find(CLOSE_PREFIX) {
        let close_start = pos + rel;
        let close_lang_start = close_start + CLOSE_PREFIX.len();
        let rel_end = raw[close_lang_start..].find(COMMENT_SUFFIX)?;
        let close_lang = raw[close_lang_start..close_lang_start + rel_end].trim();
        let after_close = close_lang_start + rel_end + COMMENT_SUFFIX.len();
        if close_lang.eq_ignore_ascii_case(lang) {
            return Some((close_start, after_close));
        }
        pos = after_close;
    }
    None
}

/// 判断文本是否仅是一条单行 HTTP(S) URL：旧版 `latest.json` 缺少 `notes` 字段时，
/// `StaticManifestSource` 会把 `notes_url` 填进 `Release.notes`，不应把它当成正文渲染。
fn is_bare_url(text: &str) -> bool {
    !text.contains(char::is_whitespace)
        && (text.starts_with("https://") || text.starts_with("http://"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_MULTILINGUAL: &str = r#"<!-- getcat-notes:en -->
## What's New
- Multi-level folders
<!-- /getcat-notes:en -->

<details>
<summary>简体中文</summary>

<!-- getcat-notes:zh-CN -->
## 更新内容
- 多级文件夹
<!-- /getcat-notes:zh-CN -->

</details>

<details>
<summary>繁體中文</summary>

<!-- getcat-notes:zh-TW -->
## 更新內容
- 多層資料夾
<!-- /getcat-notes:zh-TW -->

</details>

<details>
<summary>日本語</summary>

<!-- getcat-notes:ja -->
## 更新内容
- ネストされたフォルダ
<!-- /getcat-notes:ja -->

</details>

<details>
<summary>Français</summary>

<!-- getcat-notes:fr -->
## Nouveautés
- Dossiers imbriqués
<!-- /getcat-notes:fr -->

</details>

---
**Full Changelog**: https://github.com/finch-xu/GetCat/compare/v1.1.0...v1.2.0
"#;

    #[test]
    fn extracts_exact_locale_for_all_five_languages() {
        assert_eq!(
            extract_for_locale(SAMPLE_MULTILINGUAL, "en").as_deref(),
            Some("## What's New\n- Multi-level folders")
        );
        assert_eq!(
            extract_for_locale(SAMPLE_MULTILINGUAL, "zh-CN").as_deref(),
            Some("## 更新内容\n- 多级文件夹")
        );
        assert_eq!(
            extract_for_locale(SAMPLE_MULTILINGUAL, "zh-TW").as_deref(),
            Some("## 更新內容\n- 多層資料夾")
        );
        assert_eq!(
            extract_for_locale(SAMPLE_MULTILINGUAL, "ja").as_deref(),
            Some("## 更新内容\n- ネストされたフォルダ")
        );
        assert_eq!(
            extract_for_locale(SAMPLE_MULTILINGUAL, "fr").as_deref(),
            Some("## Nouveautés\n- Dossiers imbriqués")
        );
    }

    #[test]
    fn locale_matching_is_case_insensitive() {
        assert_eq!(
            extract_for_locale(SAMPLE_MULTILINGUAL, "zh-cn").as_deref(),
            Some("## 更新内容\n- 多级文件夹")
        );
        assert_eq!(
            extract_for_locale(SAMPLE_MULTILINGUAL, "EN").as_deref(),
            Some("## What's New\n- Multi-level folders")
        );
    }

    #[test]
    fn falls_back_to_english_when_locale_is_missing() {
        let partial = "\
<!-- getcat-notes:en -->
English body
<!-- /getcat-notes:en -->
<details><summary>简体中文</summary>
<!-- getcat-notes:zh-CN -->
中文正文
<!-- /getcat-notes:zh-CN -->
</details>";
        assert_eq!(
            extract_for_locale(partial, "ja").as_deref(),
            Some("English body")
        );
        assert_eq!(
            extract_for_locale(partial, "de").as_deref(),
            Some("English body")
        );
    }

    #[test]
    fn falls_back_to_first_non_empty_section_when_english_missing() {
        let zh_only = "\
<!-- getcat-notes:zh-CN -->
仅中文发布说明
<!-- /getcat-notes:zh-CN -->";
        assert_eq!(
            extract_for_locale(zh_only, "fr").as_deref(),
            Some("仅中文发布说明")
        );
    }

    #[test]
    fn ignores_empty_marked_sections() {
        let with_empty = "\
<!-- getcat-notes:ja -->
   
<!-- /getcat-notes:ja -->
<!-- getcat-notes:en -->
Fallback EN
<!-- /getcat-notes:en -->";
        assert_eq!(
            extract_for_locale(with_empty, "ja").as_deref(),
            Some("Fallback EN")
        );
    }

    #[test]
    fn returns_plain_markdown_when_no_markers_present() {
        let plain = "\n## Release 1.0.0\n- Initial release\n";
        assert_eq!(
            extract_for_locale(plain, "zh-CN").as_deref(),
            Some("## Release 1.0.0\n- Initial release")
        );
    }

    #[test]
    fn suppresses_blank_and_bare_url_notes() {
        assert_eq!(extract_for_locale("", "en"), None);
        assert_eq!(extract_for_locale("   \n\t ", "en"), None);
        assert_eq!(
            extract_for_locale(
                "https://github.com/finch-xu/GetCat/releases/tag/v1.1.0",
                "en"
            ),
            None
        );
        assert_eq!(
            extract_for_locale("  http://localhost:8080/notes  ", "zh-CN"),
            None
        );
    }

    #[test]
    fn markdown_containing_url_is_still_rendered() {
        let body = "See https://github.com/finch-xu/GetCat/releases/tag/v1.1.0 for details.";
        assert_eq!(extract_for_locale(body, "en").as_deref(), Some(body));
    }

    #[test]
    fn handles_unclosed_marker_without_panicking() {
        let broken = "<!-- getcat-notes:en -->\nUnclosed content";
        // 没有成对闭合时按无标记原文退化，不崩溃也不吞内容
        assert_eq!(extract_for_locale(broken, "en").as_deref(), Some(broken));
    }
}
