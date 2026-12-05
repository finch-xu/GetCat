//! Shared read-only result viewer for HTTP, MCP, and WebSocket responses:
//! supports text selection, WYSIWYC copy, JSON pretty/raw formatting, Markdown rendering,
//! soft wrap, and in-response search.

use getcat_core::body::pretty::{is_valid_json, pretty_json};
use gpui_kit::component::{
    ActiveTheme, Disableable as _, Icon, IconName, Selectable as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    clipboard::Clipboard,
    h_flex,
    input::{Editor, EditorState, Search},
    scroll::{Scrollbar, ScrollbarAxis},
    tab::TabBar,
    text::TextView,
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
pub fn copy_shortcut_label() -> &'static str {
    if cfg!(target_os = "macos") {
        "⌘⇧C"
    } else {
        "Ctrl+Shift+C"
    }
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
    if let Some(pretty) = try_pretty_json(raw) {
        let displayed = if mode == ViewMode::Formatted {
            pretty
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
    pub json_editor: Entity<EditorState>,
    pub text_editor: Entity<EditorState>,
    pub md_scroll: ScrollHandle,
    last_text: SharedString,
    last_is_json: bool,
    applied_wrap: bool,
}

impl ResultViewerState {
    pub fn new(window: &mut Window, cx: &mut App) -> Self {
        let wrap = settings::settings(cx).wrap_response_body;
        let json_editor = cx.new(|cx| {
            EditorState::new(window, cx)
                .language("json")
                .line_number(true)
                .soft_wrap(wrap)
                .searchable(true)
        });
        let text_editor = cx.new(|cx| {
            EditorState::new(window, cx)
                .language("text")
                .line_number(true)
                .soft_wrap(wrap)
                .searchable(true)
        });
        Self {
            json_editor,
            text_editor,
            md_scroll: ScrollHandle::new(),
            last_text: SharedString::default(),
            last_is_json: false,
            applied_wrap: wrap,
        }
    }

    pub fn sync(
        &mut self,
        prepared: Option<&PreparedResult>,
        wrap: bool,
        window: &mut Window,
        cx: &mut App,
    ) {
        if wrap != self.applied_wrap {
            self.json_editor
                .update(cx, |e, cx| e.set_soft_wrap(wrap, window, cx));
            self.text_editor
                .update(cx, |e, cx| e.set_soft_wrap(wrap, window, cx));
            self.applied_wrap = wrap;
        }
        let Some(p) = prepared else {
            return;
        };
        let is_json = p.format == ResultFormat::Json;
        if p.displayed != self.last_text || is_json != self.last_is_json {
            let text = p.displayed.clone();
            let editor = if is_json {
                &self.json_editor
            } else {
                &self.text_editor
            };
            editor.update(cx, |e, cx| e.set_value(text, window, cx));
            self.md_scroll
                .set_offset(point(gpui_kit::px(0.), gpui_kit::px(0.)));
            self.last_text = p.displayed.clone();
            self.last_is_json = is_json;
        }
    }

    pub fn open_search(
        &self,
        is_json: bool,
        switched_from_markdown: bool,
        window: &mut Window,
        cx: &mut App,
    ) {
        let editor = if is_json {
            self.json_editor.clone()
        } else {
            self.text_editor.clone()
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
        let editor = if prepared.format == ResultFormat::Json {
            &self.json_editor
        } else {
            &self.text_editor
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
                .child(TextView::markdown(md_id, text).selectable(true)),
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

    let copy_tooltip = format!(
        "{} ({})",
        tr!("response.copy_result"),
        copy_shortcut_label()
    );
    let find_id = SharedString::from(format!("{id_prefix}-find"));
    let wrap_id = SharedString::from(format!("{id_prefix}-wrap"));
    let copy_id = SharedString::from(format!("{id_prefix}-copy"));

    let wrap_btn = Button::new(wrap_id)
        .ghost()
        .xsmall()
        .icon(Icon::empty().path(ICON_WRAP_TEXT))
        .selected(wrap && wrap_available)
        .disabled(!wrap_available)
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
        MARKDOWN_RENDER_LIMIT, ResultFormat, ViewMode, is_markdown_content_type,
        looks_like_markdown, prepare_result, try_pretty_json,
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
}
