//! Shared read-only result viewer for HTTP, MCP, and WebSocket responses:
//! supports text selection, WYSIWYC copy, JSON pretty/raw formatting, Markdown rendering,
//! soft wrap, and in-response search.

use std::sync::OnceLock;

use getcat_core::body::pretty::{is_valid_json, pretty_json};
use gpui_kit::component::{
    ActiveTheme, Disableable as _, Icon, IconName, Selectable as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    clipboard::Clipboard,
    h_flex,
    input::{Editor, EditorState, Search},
    scroll::{Scrollbar, ScrollbarAxis},
    tab::TabBar,
    text::{FrontmatterPlugin, MarkdownExtensions, TextView},
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, AppContext as _, Div, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Role, ScrollHandle, SharedString, StatefulInteractiveElement as _,
    Styled as _, Window, div, point,
};

use crate::assets::ICON_WRAP_TEXT;
use crate::i18n::tr;
use crate::state::settings;
use crate::{FindInResponse, ToggleResponseWrap};

/// Maximum payload size rendered as rich Markdown; larger bodies fall back to plain text.
pub const MARKDOWN_RENDER_LIMIT: usize = 128 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResultFormat {
    Json,
    Markdown,
    Plain,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ViewMode {
    #[default]
    Formatted,
    Raw,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedResult {
    pub format: ResultFormat,
    pub displayed: SharedString,
    pub render_markdown: bool,
}

/// Platform shortcut label for copying the currently displayed response.
pub fn copy_shortcut_label(cx: &App) -> Option<SharedString> {
    crate::shortcuts::display_for_id("copy_response", cx)
}

/// Returns pretty-printed JSON if `raw` is a valid JSON object or array.
pub fn try_pretty_json(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if !(trimmed.starts_with('{') || trimmed.starts_with('[')) {
        return None;
    }
    if !is_valid_json(trimmed.as_bytes()) {
        return None;
    }
    Some(String::from_utf8_lossy(&pretty_json(trimmed.as_bytes())).into_owned())
}

/// Heuristic check for Markdown syntax in the leading 8 KiB of text.
pub fn looks_like_markdown(text: &str) -> bool {
    let mut end = text.len().min(8 * 1024);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    let sample = &text[..end];
    if sample.contains("```")
        || sample.contains("|**")
        || sample.contains("|---")
        || sample.contains("| ---")
    {
        return true;
    }
    if sample.contains("**") {
        // Require a closing pair so stray `**` isn't mistaken for bold.
        if let Some(first) = sample.find("**")
            && sample[first + 2..].contains("**")
        {
            return true;
        }
    }
    if let Some(mid) = sample.find("](")
        && sample[..mid].contains('[')
        && sample[mid + 2..].contains(')')
    {
        return true;
    }
    let mut list_items = 0usize;
    for line in sample.lines() {
        let trimmed = line.trim_start();
        if is_atx_heading(trimmed) {
            return true;
        }
        if is_list_line(trimmed) {
            list_items += 1;
            if list_items >= 2 {
                return true;
            }
        }
    }
    false
}

fn is_atx_heading(line: &str) -> bool {
    let hashes = line.bytes().take_while(|b| *b == b'#').count();
    (1..=6).contains(&hashes) && line.as_bytes().get(hashes) == Some(&b' ')
}

fn is_list_line(line: &str) -> bool {
    if line.starts_with("- ") || line.starts_with("* ") {
        return true;
    }
    let digits = line.bytes().take_while(|b| b.is_ascii_digit()).count();
    digits > 0 && line.as_bytes().get(digits..digits + 2) == Some(b". ")
}

/// Returns `true` if `Content-Type` identifies Markdown.
pub fn is_markdown_content_type(ct: Option<&str>) -> bool {
    let Some(ct) = ct else {
        return false;
    };
    let mime = ct.split(';').next().unwrap_or("").trim();
    mime.eq_ignore_ascii_case("text/markdown") || mime.eq_ignore_ascii_case("text/x-markdown")
}

/// Prepares `raw` for display in `mode` (or plain text when `is_binary` is true).
pub fn prepare_result(raw: &str, mode: ViewMode, is_binary: bool) -> PreparedResult {
    if is_binary {
        return PreparedResult {
            format: ResultFormat::Plain,
            displayed: SharedString::from(raw.to_string()),
            render_markdown: false,
        };
    }
    let trimmed = raw.trim();
    if (trimmed.starts_with('{') || trimmed.starts_with('[')) && is_valid_json(trimmed.as_bytes()) {
        let displayed = if mode == ViewMode::Formatted {
            String::from_utf8_lossy(&pretty_json(trimmed.as_bytes())).into_owned()
        } else {
            raw.to_string()
        };
        return PreparedResult {
            format: ResultFormat::Json,
            displayed: displayed.into(),
            render_markdown: false,
        };
    }
    PreparedResult {
        format: ResultFormat::Markdown,
        displayed: SharedString::from(raw.to_string()),
        render_markdown: mode == ViewMode::Formatted && raw.len() <= MARKDOWN_RENDER_LIMIT,
    }
}

/// Reusable read-only editor pair + scroll handle for MCP and WebSocket result panes.
pub struct ResultViewerState {
    json_editor: Option<Entity<EditorState>>,
    text_editor: Option<Entity<EditorState>>,
    pub md_scroll: ScrollHandle,
    last_text: SharedString,
    last_is_json: bool,
    last_was_markdown: bool,
    applied_wrap: bool,
}

impl ResultViewerState {
    pub fn new(_window: &mut Window, cx: &mut App) -> Self {
        let wrap = settings::current(cx).wrap_response_body;
        Self {
            json_editor: None,
            text_editor: None,
            md_scroll: ScrollHandle::new(),
            last_text: SharedString::default(),
            last_is_json: false,
            last_was_markdown: false,
            applied_wrap: wrap,
        }
    }

    fn new_editor(
        language: &'static str,
        wrap: bool,
        window: &mut Window,
        cx: &mut App,
    ) -> Entity<EditorState> {
        cx.new(|cx| {
            EditorState::new(window, cx)
                .language(language)
                .line_number(true)
                .soft_wrap(wrap)
                .searchable(true)
        })
    }

    pub fn sync(
        &mut self,
        prepared: Option<&PreparedResult>,
        wrap: bool,
        window: &mut Window,
        cx: &mut App,
    ) {
        if wrap != self.applied_wrap {
            if let Some(editor) = &self.json_editor {
                editor.update(cx, |e, cx| e.set_soft_wrap(wrap, window, cx));
            }
            if let Some(editor) = &self.text_editor {
                editor.update(cx, |e, cx| e.set_soft_wrap(wrap, window, cx));
            }
            self.applied_wrap = wrap;
        }
        let Some(p) = prepared else {
            if !self.last_text.is_empty() || self.last_is_json || self.last_was_markdown {
                if !self.last_was_markdown {
                    let editor = if self.last_is_json {
                        self.json_editor.as_ref()
                    } else {
                        self.text_editor.as_ref()
                    };
                    if let Some(editor) = editor {
                        editor.update(cx, |e, cx| e.set_value("", window, cx));
                    }
                }
                self.last_text = SharedString::default();
                self.last_is_json = false;
                self.last_was_markdown = false;
            }
            return;
        };
        if p.render_markdown {
            if p.displayed != self.last_text || !self.last_was_markdown {
                self.md_scroll
                    .set_offset(point(gpui_kit::px(0.), gpui_kit::px(0.)));
                self.last_text = p.displayed.clone();
                self.last_is_json = false;
                self.last_was_markdown = true;
            }
            return;
        }
        let is_json = p.format == ResultFormat::Json;
        let (slot, language) = if is_json {
            (&mut self.json_editor, "json")
        } else {
            (&mut self.text_editor, "text")
        };
        let just_created = slot.is_none();
        let editor =
            slot.get_or_insert_with(|| Self::new_editor(language, self.applied_wrap, window, cx));
        if just_created
            || p.displayed != self.last_text
            || is_json != self.last_is_json
            || self.last_was_markdown
        {
            let text = p.displayed.clone();
            editor.update(cx, |e, cx| e.set_value(text, window, cx));
            self.md_scroll
                .set_offset(point(gpui_kit::px(0.), gpui_kit::px(0.)));
            self.last_text = p.displayed.clone();
            self.last_is_json = is_json;
            self.last_was_markdown = false;
        }
    }

    pub fn open_search(
        &self,
        is_json: bool,
        switched_from_markdown: bool,
        window: &mut Window,
        cx: &mut App,
    ) {
        let Some(editor) = (if is_json {
            self.json_editor.clone()
        } else {
            self.text_editor.clone()
        }) else {
            return;
        };
        editor.update(cx, |e, cx| e.focus(window, cx));
        if switched_from_markdown {
            // Defer across two frames so the freshly mounted Editor enters GPUI's dispatch tree.
            window.on_next_frame(move |window, _| {
                window.on_next_frame(move |window, cx| {
                    editor.update(cx, |e, cx| e.focus(window, cx));
                    window.dispatch_action(Box::new(Search), cx);
                });
            });
        } else {
            window.dispatch_action(Box::new(Search), cx);
        }
    }

    pub fn render_body(
        &self,
        id_prefix: &'static str,
        prepared: &PreparedResult,
        aria_label: SharedString,
        cx: &App,
    ) -> AnyElement {
        if prepared.render_markdown {
            return render_markdown_scroll(
                id_prefix.into(),
                prepared.displayed.clone(),
                &self.md_scroll,
                aria_label,
            );
        }
        let Some(editor) = (if prepared.format == ResultFormat::Json {
            self.json_editor.as_ref()
        } else {
            self.text_editor.as_ref()
        }) else {
            return div().into_any_element();
        };
        Editor::new(editor)
            .bordered(false)
            .aria_label(aria_label)
            .font_family(cx.theme().mono_font_family.clone())
            .text_size(cx.theme().mono_font_size)
            .readonly(true)
            .size_full()
            .into_any_element()
    }
}

/// Shared Markdown extensions enabling YAML frontmatter rendering across previews.
///
/// Cloning the cached instance preserves its internal revision so `TextViewState`
/// hits its fast path on subsequent frames without re-parsing.
pub fn markdown_extensions() -> MarkdownExtensions {
    static EXTENSIONS: OnceLock<MarkdownExtensions> = OnceLock::new();
    EXTENSIONS
        .get_or_init(|| {
            MarkdownExtensions::default()
                .frontmatter()
                .plugin(FrontmatterPlugin::new())
        })
        .clone()
}

/// Strips a single leading UTF-8 BOM without reallocating when absent.
///
/// `markdown-rs` only recognizes frontmatter when `---` starts at byte 0; raw
/// response storage, copy, and save keep the original bytes untouched.
pub fn strip_markdown_bom(text: SharedString) -> SharedString {
    match text.as_ref().strip_prefix('\u{feff}') {
        Some(rest) => SharedString::from(rest.to_string()),
        None => text,
    }
}

/// Strips a single leading UTF-8 BOM from a borrowed Markdown slice.
pub fn strip_markdown_bom_str(text: &str) -> &str {
    text.strip_prefix('\u{feff}').unwrap_or(text)
}

/// Renders selectable Markdown inside a vertically scrollable container with a scrollbar.
pub fn render_markdown_scroll(
    id_prefix: SharedString,
    text: SharedString,
    scroll: &ScrollHandle,
    aria_label: SharedString,
) -> AnyElement {
    let md_id = SharedString::from(format!("{id_prefix}-md"));
    let scroll_id = SharedString::from(format!("{id_prefix}-md-scroll"));
    div()
        .relative()
        .size_full()
        .min_h_0()
        .child(
            div()
                .id(scroll_id)
                .size_full()
                .min_w_0()
                .overflow_scroll()
                .track_scroll(scroll)
                .p_3()
                .text_sm()
                .role(Role::Group)
                .aria_label(aria_label)
                .child(
                    TextView::markdown(md_id, strip_markdown_bom(text))
                        .selectable(true)
                        .markdown_extensions(markdown_extensions()),
                ),
        )
        .child(Scrollbar::new(scroll).axis(ScrollbarAxis::Both))
        .into_any_element()
}

/// Compact 32px toolbar shared by MCP and WebSocket result panels (Scheme B).
#[allow(clippy::too_many_arguments)]
pub fn render_result_toolbar(
    id_prefix: &'static str,
    prepared: Option<&PreparedResult>,
    mode: ViewMode,
    wrap: bool,
    leading: Option<AnyElement>,
    trailing: Option<AnyElement>,
    on_mode: impl Fn(ViewMode, &mut Window, &mut App) + 'static,
    on_find: impl Fn(&mut Window, &mut App) + 'static,
    on_toggle_wrap: impl Fn(&mut Window, &mut App) + 'static,
    cx: &App,
) -> Div {
    let format = prepared.map_or(ResultFormat::Plain, |p| p.format);
    let has_content = prepared.is_some();
    let wrap_available = has_content && prepared.is_some_and(|p| !p.render_markdown);
    let displayed = prepared.map(|p| p.displayed.clone()).unwrap_or_default();

    let mode_switch = (format != ResultFormat::Plain).then(|| {
        let (first_label, second_label): (SharedString, SharedString) = match format {
            ResultFormat::Json => ("Pretty".into(), "Raw".into()),
            ResultFormat::Markdown => (tr!("response.markdown_mode"), tr!("response.raw_mode")),
            ResultFormat::Plain => unreachable!(),
        };
        TabBar::new(SharedString::from(format!("{id_prefix}-mode")))
            .segmented()
            .xsmall()
            .selected_index(if mode == ViewMode::Formatted { 0 } else { 1 })
            .on_click(move |ix: &usize, window, cx| {
                let next = if *ix == 0 {
                    ViewMode::Formatted
                } else {
                    ViewMode::Raw
                };
                on_mode(next, window, cx);
            })
            .child(first_label)
            .child(second_label)
    });

    let copy_tooltip = match copy_shortcut_label(cx) {
        Some(key) => format!("{} ({key})", tr!("response.copy_result")),
        None => tr!("response.copy_result").to_string(),
    };
    let find_id = SharedString::from(format!("{id_prefix}-find"));
    let wrap_id = SharedString::from(format!("{id_prefix}-wrap"));
    let copy_id = SharedString::from(format!("{id_prefix}-copy"));

    let wrap_btn = Button::new(wrap_id)
        .ghost()
        .xsmall()
        .icon(Icon::empty().path(ICON_WRAP_TEXT))
        .selected(wrap && wrap_available)
        .disabled(!wrap_available)
        .accessibility_label(if wrap_available {
            tr!("response.wrap_lines")
        } else {
            tr!("response.wrap_unavailable")
        })
        .on_click(move |_, window, cx| on_toggle_wrap(window, cx));
    let wrap_btn = if wrap_available {
        wrap_btn.tooltip_with_action(tr!("response.wrap_lines"), &ToggleResponseWrap, None)
    } else {
        wrap_btn.tooltip(tr!("response.wrap_unavailable"))
    };

    h_flex()
        .h_8()
        .px_3()
        .gap_2()
        .items_center()
        .justify_between()
        .border_b_1()
        .border_color(cx.theme().border)
        .child(
            h_flex()
                .flex_1()
                .min_w_0()
                .gap_2()
                .items_center()
                .children(leading)
                .children(mode_switch),
        )
        .child(
            h_flex()
                .flex_none()
                .gap_1()
                .items_center()
                .when(has_content, |h| {
                    h.child(
                        Clipboard::new(copy_id)
                            .value(displayed)
                            .tooltip(copy_tooltip),
                    )
                    .child(
                        Button::new(find_id)
                            .ghost()
                            .xsmall()
                            .icon(IconName::Search)
                            .accessibility_label(tr!("response.find"))
                            .tooltip_with_action(tr!("response.find"), &FindInResponse, None)
                            .on_click(move |_, window, cx| on_find(window, cx)),
                    )
                    .child(wrap_btn)
                })
                .children(trailing),
        )
}

#[cfg(test)]
mod tests {
    use super::{
        Entity, IntoElement, MARKDOWN_RENDER_LIMIT, ResultFormat, SharedString, TextView, ViewMode,
        Window, div, is_markdown_content_type, looks_like_markdown, markdown_extensions,
        prepare_result, strip_markdown_bom, strip_markdown_bom_str, try_pretty_json,
    };

    #[test]
    fn try_pretty_json_validates_and_preserves_key_order() {
        assert_eq!(try_pretty_json("plain text"), None);
        assert_eq!(try_pretty_json("42"), None);
        assert_eq!(try_pretty_json("{not json"), None);
        let pretty = try_pretty_json(r#"{"z":1,"a":2}"#).expect("valid object");
        assert_eq!(pretty, "{\n  \"z\": 1,\n  \"a\": 2\n}");
    }

    #[test]
    fn looks_like_markdown_detects_common_constructs() {
        assert!(looks_like_markdown("# Title\n\nBody"));
        assert!(looks_like_markdown(
            "Here is code:\n```rust\nfn main() {}\n```"
        ));
        assert!(looks_like_markdown("See [GetCat](https://example.com)"));
        assert!(looks_like_markdown("This is **bold** text"));
        assert!(looks_like_markdown("- first\n- second"));
        assert!(looks_like_markdown("1. first\n2. second"));
        assert!(looks_like_markdown("| col |\n| --- |\n| val |"));

        assert!(!looks_like_markdown("Hello world"));
        assert!(!looks_like_markdown("- single dash item only"));
        assert!(!looks_like_markdown("a ** b"));
    }

    #[test]
    fn markdown_content_type_matches_with_parameters() {
        assert!(is_markdown_content_type(Some("text/markdown")));
        assert!(is_markdown_content_type(Some(
            "Text/Markdown; charset=utf-8"
        )));
        assert!(is_markdown_content_type(Some("text/x-markdown")));
        assert!(!is_markdown_content_type(Some("text/plain")));
        assert!(!is_markdown_content_type(None));
    }

    #[test]
    fn prepare_result_switches_modes_and_enforces_size_limit() {
        let json_raw = r#"{"b":1,"a":2}"#;
        let pretty = prepare_result(json_raw, ViewMode::Formatted, false);
        assert_eq!(pretty.format, ResultFormat::Json);
        assert!(!pretty.render_markdown);
        assert_eq!(pretty.displayed.as_ref(), "{\n  \"b\": 1,\n  \"a\": 2\n}");

        let raw = prepare_result(json_raw, ViewMode::Raw, false);
        assert_eq!(raw.format, ResultFormat::Json);
        assert_eq!(raw.displayed.as_ref(), json_raw);

        let md = prepare_result("# Heading", ViewMode::Formatted, false);
        assert_eq!(md.format, ResultFormat::Markdown);
        assert!(md.render_markdown);

        let md_raw = prepare_result("# Heading", ViewMode::Raw, false);
        assert_eq!(md_raw.format, ResultFormat::Markdown);
        assert!(!md_raw.render_markdown);

        let big = "# Big\n".repeat(MARKDOWN_RENDER_LIMIT / 6 + 10);
        assert!(big.len() > MARKDOWN_RENDER_LIMIT);
        let big_res = prepare_result(&big, ViewMode::Formatted, false);
        assert!(!big_res.render_markdown);

        let bin = prepare_result("00 01 02", ViewMode::Formatted, true);
        assert_eq!(bin.format, ResultFormat::Plain);
        assert!(!bin.render_markdown);
    }

    #[gpui_kit::test]
    fn result_viewer_lazily_creates_editors_and_clears_on_none(cx: &mut gpui_kit::TestAppContext) {
        use super::ResultViewerState;
        use gpui_kit::Empty;

        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::install(cx);
        });
        let (_, cx) = cx.add_window_view(|_, _| Empty);
        cx.update(|window, cx| {
            let mut viewer = ResultViewerState::new(window, cx);
            assert!(viewer.json_editor.is_none());
            assert!(viewer.text_editor.is_none());

            // Markdown mode renders without allocating either EditorState.
            let md = prepare_result("# Title", ViewMode::Formatted, false);
            viewer.sync(Some(&md), false, window, cx);
            assert!(viewer.json_editor.is_none());
            assert!(viewer.text_editor.is_none());

            // Switching the same text from Markdown to Raw lazily creates and populates text_editor.
            let raw_md = prepare_result("# Title", ViewMode::Raw, false);
            viewer.sync(Some(&raw_md), false, window, cx);
            assert!(viewer.json_editor.is_none());
            let text_ed = viewer
                .text_editor
                .as_ref()
                .expect("text_editor created on Raw");
            assert_eq!(text_ed.read(cx).text().to_string(), "# Title");

            // Syncing JSON lazily creates json_editor and updates it.
            let json = prepare_result(r#"{"a":1}"#, ViewMode::Formatted, false);
            viewer.sync(Some(&json), true, window, cx);
            let json_ed = viewer
                .json_editor
                .clone()
                .expect("json_editor created on Json");
            assert_eq!(json_ed.read(cx).text().to_string(), "{\n  \"a\": 1\n}");

            // Syncing None clears cached text and the active editor buffer.
            viewer.sync(None, true, window, cx);
            assert!(viewer.last_text.is_empty());
            assert_eq!(json_ed.read(cx).text().to_string(), "");
        });
    }

    #[test]
    fn strip_markdown_bom_removes_only_leading_bom() {
        let with_bom = SharedString::from("\u{feff}---\nurl: https://example.com\n---");
        assert_eq!(
            strip_markdown_bom(with_bom).as_ref(),
            "---\nurl: https://example.com\n---"
        );
        assert_eq!(
            strip_markdown_bom_str("\u{feff}---\nurl: https://example.com\n---"),
            "---\nurl: https://example.com\n---"
        );

        // No leading BOM: must preserve the exact backing allocation (use a string longer
        // than SharedString's inline SSO buffer so as_ptr() refers to the heap allocation).
        let plain = SharedString::from("# Heading\n\n".repeat(8));
        let plain_ptr = plain.as_ptr();
        let expected_plain = plain.clone();
        let unchanged = strip_markdown_bom(plain);
        assert_eq!(unchanged.as_ptr(), plain_ptr);
        assert_eq!(unchanged.as_ref(), expected_plain.as_ref());

        // Non-leading BOM characters in the body stay untouched.
        let inner = SharedString::from("before\u{feff}after");
        assert_eq!(strip_markdown_bom(inner).as_ref(), "before\u{feff}after");
        assert_eq!(
            strip_markdown_bom_str("before\u{feff}after"),
            "before\u{feff}after"
        );
    }

    #[gpui_kit::test]
    fn markdown_frontmatter_renders_with_leading_bom_and_complex_yaml_fallback(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        use gpui_kit::component::{Theme, ThemeMode, text::TextViewState};
        use gpui_kit::test::TestWindowExt as _;
        use gpui_kit::{AppContext as _, Context, ParentElement as _, Render, Styled as _};

        struct HostView {
            tv: Entity<TextViewState>,
        }

        impl Render for HostView {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                div().size_full().child(
                    TextView::new(&self.tv)
                        .selectable(true)
                        .markdown_extensions(markdown_extensions()),
                )
            }
        }

        cx.executor().allow_parking();
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::install(cx);
        });

        let src = "\u{feff}---\nurl: https://learn.catonthe.top/intro.md\ndescription: 全书导读：测试摘要。\n---\n\n# 第 0 章 导读";
        let (view, cx) = cx.add_window_view(|_, cx| {
            let tv = cx.new(|cx| {
                TextViewState::markdown(strip_markdown_bom_str(src), cx).selectable(true)
            });
            HostView { tv }
        });
        let tv = cx.read(|cx| view.read(cx).tv.clone());

        for mode in [ThemeMode::Light, ThemeMode::Dark] {
            cx.update(|window, cx| {
                Theme::change(mode, None, cx);
                window.render_frame(cx);
            });
            cx.run_until_parked();
            cx.update(|window, cx| {
                window.render_frame(cx);
            });
        }

        cx.update(|_, cx| {
            let rendered = tv.read(cx).rendered_text();
            let text = rendered.as_str();
            assert!(
                text.contains(
                    "url: https://learn.catonthe.top/intro.md\ndescription: 全书导读：测试摘要。"
                ),
                "expected FrontmatterPlugin key/value output, got: {text:?}"
            );
            assert!(
                text.contains("第 0 章 导读"),
                "expected heading text, got: {text:?}"
            );
            assert!(
                !text.contains("---"),
                "frontmatter fence must not appear in rendered text: {text:?}"
            );
        });

        // Complex YAML values unsupported by FrontmatterPlugin must fall back cleanly.
        let complex = "---\ntags: [a, b]\n---\n\nBody";
        cx.update(|window, cx| {
            tv.update(cx, |s, cx| {
                s.set_text(strip_markdown_bom_str(complex), cx);
            });
            window.render_frame(cx);
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            window.render_frame(cx);
            let rendered = tv.read(cx).rendered_text();
            let text = rendered.as_str();
            assert!(
                text.contains("tags: [a, b]"),
                "expected YAML fallback block, got: {text:?}"
            );
            assert!(text.contains("Body"), "expected body text, got: {text:?}");
        });
    }
}
