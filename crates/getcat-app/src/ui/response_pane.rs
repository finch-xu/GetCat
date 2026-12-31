//! 响应面板：状态行、Pretty/Raw 与 Body/Headers 切换、按档位分派的 Body 视图、虚拟化 Headers 列表。

use getcat_core::body::tier::ViewTier;
use getcat_core::http::{BodyStore, RequestError};
use getcat_core::model::HttpVersionPref;
use gpui_kit::component::{
    ActiveTheme, Disableable, Icon, IconName, Selectable, Sizable, WindowExt,
    alert::Alert,
    button::{Button, ButtonVariants},
    clipboard::Clipboard,
    dialog::DialogFooter,
    h_flex,
    input::{Editor, Input, InputState, SelectAll},
    kbd::Kbd,
    popover::Popover,
    scroll::{Scrollbar, ScrollbarAxis},
    tab::{Tab, TabBar},
    tag::Tag,
    text::{TextView, TextViewState},
    tooltip::Tooltip,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
// 显式导入而非 `use gpui_kit::*`：本文件含 `#[cfg(test)] mod tests`，通配符会引入 gpui 重导出的
// `#[test]` 属性宏并与标准库同名冲突。编译器报"找不到 X"时把 X 加进这里，不要改回通配符。
use gpui_kit::base::{Presence, Transition};
use gpui_kit::{
    Anchor, Animation, AnimationExt as _, AnyElement, App, AppContext as _, Context,
    DefiniteLength, Div, ElementId, Entity, Focusable as _, FontWeight, InteractiveElement,
    IntoElement, ObjectFit, ParentElement, Render, Role, ScrollHandle, ScrollStrategy,
    SharedString, StatefulInteractiveElement, Styled, StyledImage as _, WeakEntity, Window, bounce,
    div, ease_in_out, img, point, px, relative, rems,
};

use crate::assets::ICON_WRAP_TEXT;
use crate::i18n::tr;
use crate::state::request_tab::{
    LlmJsonMode, RequestSection, RequestTab, ResponseSection, SseBodyMode,
};
use crate::state::response::{
    ImageView, JsonBodyMode, MediaViewMode, OpsReport, PreparedDoc, ResponseState, ResponseView,
    SseLive, SseView,
};
use crate::state::settings;
use crate::state::variables;
use crate::ui::body_view::{
    HexData, render_hex_lines, render_json_table, render_sse_events, render_text_lines,
};
use crate::ui::llm_inspector;
use crate::ui::ops_table::{PostRowKind, row_texts, scope_label};
use crate::ui::response_info::{SelectableOrder, kv_row};
use crate::ui::result_viewer::{
    MARKDOWN_RENDER_LIMIT, copy_shortcut_label, is_markdown_content_type, render_markdown_scroll,
};
use crate::ui::text::{
    cert_warning_label, content_kind_label, error_detail, error_kind, op_detail, op_outcome_label,
    tier_notice,
};
use crate::ui::{format_bytes, format_duration, format_live_elapsed_for, status_color};
use crate::{
    DiagnoseActiveTab, FindInResponse, OpenEnvironments, OpenImportCurl, OpenTemplates,
    SendRequest, ToggleResponseWrap,
};
use getcat_core::model::{PreOpKind, RenderMode, ResponseExample, Ulid, VarScope, VariableSets};
use getcat_core::ops::{OpOutcome, OpSkip};
use getcat_core::script::ConsoleLevel;

/// Isolated child view for live SSE streaming.
///
/// Keeps a persistent `Entity<TextViewState>` and feeds only incremental delta slices via
/// `TextViewState::push_str`, avoiding O(N^2) full-string cloning, `strip_prefix` scanning, and
/// full `RequestTab::render()` redraws on every token batch.
pub struct SseLiveView {
    text_view: Option<Entity<TextViewState>>,
    /// Byte offset into the displayed answer text already pushed to `text_view` when `synced_is_delta`.
    pushed_len: usize,
    /// True when `text_view` reflects the incremental answer text rather than raw fallback bytes.
    synced_is_delta: bool,
    event_count: usize,
    plain_text: SharedString,
    raw_text: SharedString,
    thinking_text: SharedString,
    refusal_text: SharedString,
    tool_calls: Vec<(usize, String, String)>,
    mode: SseBodyMode,
    markdown: bool,
    parse_think_tags: bool,
    text_len: usize,
    tab: WeakEntity<RequestTab>,
    scroll: ScrollHandle,
}

impl SseLiveView {
    pub fn new(
        mode: SseBodyMode,
        markdown: bool,
        parse_think_tags: bool,
        tab: WeakEntity<RequestTab>,
        scroll: ScrollHandle,
    ) -> Self {
        let mode = match mode {
            SseBodyMode::Events => SseBodyMode::Raw,
            other => other,
        };
        Self {
            text_view: None,
            pushed_len: 0,
            synced_is_delta: false,
            event_count: 0,
            plain_text: SharedString::default(),
            raw_text: SharedString::default(),
            thinking_text: SharedString::default(),
            refusal_text: SharedString::default(),
            tool_calls: Vec::new(),
            mode,
            markdown,
            parse_think_tags,
            text_len: 0,
            tab,
            scroll,
        }
    }

    /// Splits live reasoning and answer text, hiding incomplete leading `<think>...` blocks from
    /// Concise mode when `parse_think_tags` is enabled.
    fn split_live_blocks(live: &SseLive, parse_think_tags: bool) -> (&str, &str) {
        if !live.stream.reasoning.is_empty() {
            return (&live.stream.reasoning, &live.stream.text);
        }
        if parse_think_tags {
            match getcat_core::llm::split_think_tags(&live.stream.text) {
                (Some(think), rest) => return (think, rest),
                (None, _) => {
                    let trimmed = live.stream.text.trim_start();
                    if let Some(after) = trimmed.strip_prefix("<think>") {
                        return (after.trim_start_matches(['\r', '\n']), "");
                    }
                }
            }
        }
        ("", &live.stream.text)
    }

    /// Synchronizes live SSE state into this isolated child view, pushing only the newly arrived
    /// delta slice into `TextViewState` whenever streaming Markdown text grows.
    pub fn sync_live(
        &mut self,
        live: &SseLive,
        mode: SseBodyMode,
        markdown: bool,
        parse_think_tags: bool,
        cx: &mut Context<Self>,
    ) {
        let mode = match mode {
            SseBodyMode::Events => SseBodyMode::Raw,
            other => other,
        };
        let mut needs_view_notify = false;
        if self.mode != mode {
            self.mode = mode;
            needs_view_notify = true;
        }
        if self.markdown != markdown {
            self.markdown = markdown;
            needs_view_notify = true;
        }
        if self.parse_think_tags != parse_think_tags {
            self.parse_think_tags = parse_think_tags;
            self.synced_is_delta = false;
            self.pushed_len = 0;
            needs_view_notify = true;
        }
        if self.event_count != live.event_count {
            self.event_count = live.event_count;
            needs_view_notify = true;
        }

        if mode == SseBodyMode::Raw {
            let raw = live.raw_text();
            self.text_len = raw.len();
            if self.raw_text != raw {
                self.raw_text = raw;
                needs_view_notify = true;
            }
            if needs_view_notify {
                cx.notify();
            }
            return;
        }

        let (thinking_slice, answer_slice) = Self::split_live_blocks(live, parse_think_tags);
        if self.thinking_text.as_ref() != thinking_slice {
            self.thinking_text = SharedString::from(thinking_slice.to_string());
            needs_view_notify = true;
        }
        if self.refusal_text.as_ref() != live.stream.refusal.as_str() {
            self.refusal_text = SharedString::from(live.stream.refusal.clone());
            needs_view_notify = true;
        }
        let tools_changed = self.tool_calls.len() != live.stream.tool_calls.len()
            || self
                .tool_calls
                .iter()
                .zip(live.stream.tool_calls.iter())
                .any(|((_, n1, a1), tc)| n1 != &tc.name || a1 != &tc.raw_arguments);
        if tools_changed {
            self.tool_calls = live
                .stream
                .tool_calls
                .iter()
                .enumerate()
                .map(|(i, tc)| (i + 1, tc.name.clone(), tc.raw_arguments.clone()))
                .collect();
            needs_view_notify = true;
        }

        if live.stream.has_structured_content() {
            let len = answer_slice.len();
            let was_empty = self.text_len == 0;
            let was_md = self.text_len <= MARKDOWN_RENDER_LIMIT;
            self.text_len = len;
            let use_md = self.markdown && len > 0 && len <= MARKDOWN_RENDER_LIMIT;

            if use_md {
                if let Some(tv) = &self.text_view {
                    if !self.synced_is_delta || len < self.pushed_len {
                        tv.update(cx, |s, cx| s.set_text(answer_slice, cx));
                        self.pushed_len = len;
                        self.synced_is_delta = true;
                        needs_view_notify = true;
                    } else if len > self.pushed_len {
                        let delta = &answer_slice[self.pushed_len..];
                        tv.update(cx, |s, cx| s.push_str(delta, cx));
                        self.pushed_len = len;
                    }
                } else {
                    let tv =
                        cx.new(|cx| TextViewState::markdown(answer_slice, cx).selectable(true));
                    self.text_view = Some(tv);
                    self.pushed_len = len;
                    self.synced_is_delta = true;
                    needs_view_notify = true;
                }
                if was_empty || !was_md {
                    needs_view_notify = true;
                }
                if !self.plain_text.is_empty() {
                    self.plain_text = SharedString::default();
                }
            } else {
                if (len == 0 || len > MARKDOWN_RENDER_LIMIT) && self.text_view.take().is_some() {
                    self.pushed_len = 0;
                    self.synced_is_delta = false;
                }
                if self.plain_text.as_ref() != answer_slice {
                    self.plain_text = SharedString::from(answer_slice.to_string());
                    needs_view_notify = true;
                }
            }
        } else {
            let display = live.display_text();
            let len = display.len();
            let was_empty = self.text_len == 0;
            self.text_len = len;
            let use_md = self.markdown && len > 0 && len <= MARKDOWN_RENDER_LIMIT;
            if use_md {
                if let Some(tv) = &self.text_view {
                    tv.update(cx, |s, cx| s.set_text(display.as_ref(), cx));
                } else {
                    let tv =
                        cx.new(|cx| TextViewState::markdown(display.as_ref(), cx).selectable(true));
                    self.text_view = Some(tv);
                    needs_view_notify = true;
                }
                self.synced_is_delta = false;
                self.pushed_len = 0;
                if was_empty {
                    needs_view_notify = true;
                }
                if !self.plain_text.is_empty() {
                    self.plain_text = SharedString::default();
                }
            } else {
                if len > MARKDOWN_RENDER_LIMIT && self.text_view.take().is_some() {
                    self.pushed_len = 0;
                    self.synced_is_delta = false;
                }
                if self.plain_text != display {
                    self.plain_text = display;
                    needs_view_notify = true;
                }
            }
        }

        if needs_view_notify {
            cx.notify();
        }
    }

    #[cfg(test)]
    pub(crate) fn pushed_len(&self) -> usize {
        self.pushed_len
    }

    #[cfg(test)]
    pub(crate) fn has_text_view(&self) -> bool {
        self.text_view.is_some()
    }
}

impl Render for SseLiveView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mode = self.mode;
        let empty = self.text_len == 0;
        let render_md = self.markdown
            && !empty
            && self.text_len <= MARKDOWN_RENDER_LIMIT
            && self.text_view.is_some();
        let tab_md = self.tab.clone();
        let tab_mode = self.tab.clone();
        let tab_adv = self.tab.clone();
        let live_mode_ix = match mode {
            SseBodyMode::Text => 0,
            SseBodyMode::Advanced => 1,
            SseBodyMode::Raw | SseBodyMode::Events => 2,
        };
        let has_pre_answer = !self.thinking_text.is_empty()
            || !self.tool_calls.is_empty()
            || !self.refusal_text.is_empty();

        let body: AnyElement = match mode {
            SseBodyMode::Raw => div()
                .relative()
                .flex_1()
                .min_h_0()
                .w_full()
                .child(
                    div()
                        .id("sse-live-body")
                        .debug_selector(|| "sse-live-body".into())
                        .size_full()
                        .min_w_0()
                        .overflow_y_scroll()
                        .track_scroll(&self.scroll)
                        .p_3()
                        .role(Role::Group)
                        .aria_label(tr!("response.sse_live_aria"))
                        .font_family(cx.theme().mono_font_family.clone())
                        .text_size(cx.theme().mono_font_size)
                        .when(self.raw_text.is_empty(), |d| {
                            d.text_color(cx.theme().muted_foreground)
                                .child(tr!("response.waiting_first_byte"))
                        })
                        .when(!self.raw_text.is_empty(), |d| {
                            d.child(self.raw_text.clone())
                        }),
                )
                .child(Scrollbar::vertical(&self.scroll))
                .into_any_element(),
            SseBodyMode::Advanced => {
                let info = cx.theme().info;
                let warning = cx.theme().warning;
                let success = cx.theme().success;
                let danger = cx.theme().danger;
                let muted = cx.theme().muted_foreground;
                let border = cx.theme().border;
                let radius = cx.theme().radius_lg;
                let mono = cx.theme().mono_font_family.clone();
                let mono_size = cx.theme().mono_font_size;

                let has_any = has_pre_answer || !empty;
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .child(
                        v_flex()
                            .flex_none()
                            .w(px(184.))
                            .h_full()
                            .p_2()
                            .gap_1()
                            .border_r_1()
                            .border_color(border)
                            .bg(cx.theme().secondary.opacity(0.16))
                            .text_xs()
                            .child(
                                div()
                                    .px_1()
                                    .pb_1()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(muted)
                                    .child(tr!("llm_view.outline_title")),
                            )
                            .when(!self.thinking_text.is_empty(), |v| {
                                v.child(
                                    h_flex()
                                        .px_1p5()
                                        .py_1()
                                        .gap_1p5()
                                        .items_center()
                                        .child(div().w(px(7.)).h(px(7.)).rounded_full().bg(info))
                                        .child(tr!("llm_view.sec_thinking")),
                                )
                            })
                            .children(self.tool_calls.iter().map(|(ix, name, _)| {
                                h_flex()
                                    .px_1p5()
                                    .py_1()
                                    .gap_1p5()
                                    .items_center()
                                    .child(div().w(px(7.)).h(px(7.)).rounded_full().bg(warning))
                                    .child(div().truncate().child(tr!(
                                        "llm_view.sec_tool_item",
                                        index = *ix,
                                        name = if name.is_empty() {
                                            "—".to_string()
                                        } else {
                                            name.clone()
                                        }
                                    )))
                            }))
                            .when(!self.refusal_text.is_empty(), |v| {
                                v.child(
                                    h_flex()
                                        .px_1p5()
                                        .py_1()
                                        .gap_1p5()
                                        .items_center()
                                        .text_color(danger)
                                        .child(div().w(px(7.)).h(px(7.)).rounded_full().bg(danger))
                                        .child(tr!("llm_view.sec_refusal")),
                                )
                            })
                            .when(!empty, |v| {
                                v.child(
                                    h_flex()
                                        .px_1p5()
                                        .py_1()
                                        .gap_1p5()
                                        .items_center()
                                        .child(div().w(px(7.)).h(px(7.)).rounded_full().bg(success))
                                        .child(tr!("llm_view.sec_answer")),
                                )
                            }),
                    )
                    .child(
                        div()
                            .relative()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .child(
                                v_flex()
                                    .id("sse-live-body")
                                    .debug_selector(|| "sse-live-body".into())
                                    .size_full()
                                    .overflow_y_scroll()
                                    .track_scroll(&self.scroll)
                                    .p_3()
                                    .gap_3()
                                    .when(!has_any, |v| {
                                        v.child(
                                            div()
                                                .text_xs()
                                                .text_color(muted)
                                                .child(tr!("response.waiting_first_byte")),
                                        )
                                    })
                                    .when(!self.thinking_text.is_empty(), |v| {
                                        v.child(
                                            v_flex()
                                                .rounded(radius)
                                                .border_1()
                                                .border_color(border)
                                                .overflow_hidden()
                                                .child(
                                                    h_flex()
                                                        .px_3()
                                                        .py_1p5()
                                                        .gap_1p5()
                                                        .items_center()
                                                        .border_b_1()
                                                        .border_color(border)
                                                        .bg(cx.theme().secondary.opacity(0.24))
                                                        .text_xs()
                                                        .font_weight(FontWeight::SEMIBOLD)
                                                        .child(
                                                            div()
                                                                .w(px(7.))
                                                                .h(px(7.))
                                                                .rounded_full()
                                                                .bg(info),
                                                        )
                                                        .child(tr!("llm_view.sec_thinking")),
                                                )
                                                .child(
                                                    div()
                                                        .p_3()
                                                        .font_family(mono.clone())
                                                        .text_size(mono_size)
                                                        .child(self.thinking_text.clone()),
                                                ),
                                        )
                                    })
                                    .children(self.tool_calls.iter().map(|(ix, name, args)| {
                                        v_flex()
                                            .rounded(radius)
                                            .border_1()
                                            .border_color(border)
                                            .overflow_hidden()
                                            .child(
                                                h_flex()
                                                    .px_3()
                                                    .py_1p5()
                                                    .gap_1p5()
                                                    .items_center()
                                                    .border_b_1()
                                                    .border_color(border)
                                                    .bg(cx.theme().secondary.opacity(0.24))
                                                    .text_xs()
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .child(
                                                        div()
                                                            .w(px(7.))
                                                            .h(px(7.))
                                                            .rounded_full()
                                                            .bg(warning),
                                                    )
                                                    .child(tr!(
                                                        "llm_view.sec_tool_item",
                                                        index = *ix,
                                                        name = if name.is_empty() {
                                                            "—".to_string()
                                                        } else {
                                                            name.clone()
                                                        }
                                                    )),
                                            )
                                            .child(
                                                div()
                                                    .p_3()
                                                    .font_family(mono.clone())
                                                    .text_size(mono_size)
                                                    .child(args.clone()),
                                            )
                                    }))
                                    .when(!self.refusal_text.is_empty(), |v| {
                                        v.child(
                                            v_flex()
                                                .rounded(radius)
                                                .border_1()
                                                .border_color(danger.opacity(0.5))
                                                .p_3()
                                                .gap_1()
                                                .child(
                                                    div()
                                                        .text_xs()
                                                        .font_weight(FontWeight::SEMIBOLD)
                                                        .text_color(danger)
                                                        .child(tr!("llm_view.sec_refusal")),
                                                )
                                                .child(
                                                    div()
                                                        .text_sm()
                                                        .child(self.refusal_text.clone()),
                                                ),
                                        )
                                    })
                                    .when(!empty, |v| {
                                        v.child(
                                            v_flex()
                                                .rounded(radius)
                                                .border_1()
                                                .border_color(border)
                                                .overflow_hidden()
                                                .child(
                                                    h_flex()
                                                        .px_3()
                                                        .py_1p5()
                                                        .gap_1p5()
                                                        .items_center()
                                                        .border_b_1()
                                                        .border_color(border)
                                                        .bg(cx.theme().secondary.opacity(0.24))
                                                        .text_xs()
                                                        .font_weight(FontWeight::SEMIBOLD)
                                                        .child(
                                                            div()
                                                                .w(px(7.))
                                                                .h(px(7.))
                                                                .rounded_full()
                                                                .bg(success),
                                                        )
                                                        .child(tr!("llm_view.sec_answer")),
                                                )
                                                .child(
                                                    div()
                                                        .p_3()
                                                        .when(!render_md, |d| {
                                                            d.font_family(mono.clone())
                                                                .text_size(mono_size)
                                                        })
                                                        .when(render_md, |d| d.text_sm())
                                                        .child(
                                                            if let Some(tv) = self
                                                                .text_view
                                                                .as_ref()
                                                                .filter(|_| render_md)
                                                            {
                                                                TextView::new(tv)
                                                                    .selectable(true)
                                                                    .into_any_element()
                                                            } else {
                                                                div()
                                                                    .child(self.plain_text.clone())
                                                                    .into_any_element()
                                                            },
                                                        ),
                                                ),
                                        )
                                    }),
                            )
                            .child(Scrollbar::vertical(&self.scroll)),
                    )
                    .into_any_element()
            }
            SseBodyMode::Text | SseBodyMode::Events => div()
                .relative()
                .flex_1()
                .min_h_0()
                .w_full()
                .child(
                    div()
                        .id("sse-live-body")
                        .debug_selector(|| "sse-live-body".into())
                        .size_full()
                        .min_w_0()
                        .overflow_y_scroll()
                        .track_scroll(&self.scroll)
                        .p_3()
                        .role(Role::Group)
                        .aria_label(tr!("response.sse_live_aria"))
                        .when(!render_md, |d| {
                            d.font_family(cx.theme().mono_font_family.clone())
                                .text_size(cx.theme().mono_font_size)
                        })
                        .when(render_md, |d| d.text_sm())
                        .when(empty && has_pre_answer, |d| {
                            let status = if !self.tool_calls.is_empty() {
                                tr!("llm_view.streaming_tools")
                            } else {
                                tr!("llm_view.streaming_thinking")
                            };
                            let btn_label = tr!("llm_view.switch_to_advanced");
                            d.child(
                                v_flex()
                                    .p_4()
                                    .gap_2()
                                    .rounded(cx.theme().radius_lg)
                                    .border_1()
                                    .border_color(cx.theme().border)
                                    .bg(cx.theme().secondary.opacity(0.2))
                                    .child(
                                        h_flex()
                                            .gap_2()
                                            .items_center()
                                            .text_sm()
                                            .font_weight(FontWeight::MEDIUM)
                                            .child(crate::ui::animated_spinner(cx))
                                            .child(status),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(cx.theme().muted_foreground)
                                            .child(tr!("llm_view.streaming_concise_hint")),
                                    )
                                    .child(
                                        h_flex().pt_1().child(
                                            Button::new("sse-live-open-advanced")
                                                .outline()
                                                .xsmall()
                                                .label(btn_label.clone())
                                                .accessibility_label(btn_label)
                                                .on_click(move |_, _, cx| {
                                                    if let Some(tab) = tab_adv.upgrade() {
                                                        tab.update(cx, |this, cx| {
                                                            this.set_sse_live_mode(
                                                                SseBodyMode::Advanced,
                                                                cx,
                                                            )
                                                        });
                                                    }
                                                }),
                                        ),
                                    ),
                            )
                        })
                        .when(empty && !has_pre_answer, |d| {
                            d.text_color(cx.theme().muted_foreground)
                                .child(tr!("response.waiting_first_byte"))
                        })
                        .when(!empty, |d| {
                            if let Some(tv) = self.text_view.as_ref().filter(|_| render_md) {
                                d.child(TextView::new(tv).selectable(true))
                            } else {
                                d.child(self.plain_text.clone())
                            }
                        }),
                )
                .child(Scrollbar::vertical(&self.scroll))
                .into_any_element(),
        };

        v_flex()
            .size_full()
            .min_h_0()
            .child(
                h_flex()
                    .flex_none()
                    .px_3()
                    .py_1()
                    .gap_2()
                    .items_center()
                    .justify_between()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(tr!("response.sse_streaming", events = self.event_count))
                    .child(
                        h_flex()
                            .flex_none()
                            .gap_1p5()
                            .items_center()
                            .when(mode == SseBodyMode::Text, |h| {
                                h.child(
                                    TabBar::new("sse-live-markdown-toggle")
                                        .segmented()
                                        .xsmall()
                                        .selected_index(if self.markdown { 0 } else { 1 })
                                        .on_click(move |ix: &usize, _, cx| {
                                            if let Some(tab) = tab_md.upgrade() {
                                                let md = *ix == 0;
                                                tab.update(cx, |this, cx| {
                                                    this.set_sse_markdown(md, cx)
                                                });
                                            }
                                        })
                                        .child(tr!("llm_view.render_mode"))
                                        .child(tr!("llm_view.plain_mode")),
                                )
                            })
                            .child(
                                TabBar::new("sse-live-mode-toggle")
                                    .segmented()
                                    .xsmall()
                                    .selected_index(live_mode_ix)
                                    .on_click(move |ix: &usize, _, cx| {
                                        if let Some(tab) = tab_mode.upgrade() {
                                            let next = match *ix {
                                                0 => SseBodyMode::Text,
                                                1 => SseBodyMode::Advanced,
                                                _ => SseBodyMode::Raw,
                                            };
                                            tab.update(cx, |this, cx| {
                                                this.set_sse_live_mode(next, cx)
                                            });
                                        }
                                    })
                                    .child(tr!("llm_view.mode_concise"))
                                    .child(tr!("llm_view.mode_advanced"))
                                    .child(tr!("response.sse_mode_raw")),
                            ),
                    ),
            )
            .child(body)
    }
}

pub(crate) fn empty_state(text: impl Into<SharedString>, cx: &App) -> AnyElement {
    empty_state_frame(cx).child(text.into()).into_any_element()
}

/// 等待首字节时的正文占位：一行「等待响应…」加四行长短不一的骨架。
/// 骨架自带 2 s 的明暗呼吸；系统要求减弱动态效果时换成同色的静态条。
// Use a single 24 FPS container animation over 4 static rounded bars instead of 4 uncapped
// `Skeleton::new()` animations (60-120 Hz) or an `Svg` alpha pulse: `gpui-pre`'s
// `SvgRenderer::render_alpha_mask` scales SVGs uniformly by width (aspect-locked square atlas
// tiles) and `ContentMask` only clips rectangles, so an SVG cannot stretch cleanly into rounded
// bars of arbitrary widths.
fn render_waiting_skeleton(cx: &App) -> AnyElement {
    let reduce_motion = cx.reduce_motion();
    let radius = cx.theme().radius;
    let color = cx.theme().skeleton;
    let bar = |width: f32| -> AnyElement {
        div()
            .h_2p5()
            .w(relative(width))
            .rounded(radius)
            .bg(color)
            .into_any_element()
    };
    let bars = v_flex().gap_3().children([0.82, 0.64, 0.74, 0.46].map(bar));
    let bars_el = if reduce_motion {
        bars.into_any_element()
    } else {
        let mut anim = Animation::new(std::time::Duration::from_secs(2))
            .repeat_synced()
            .with_easing(bounce(ease_in_out));
        if settings::current(cx).render_mode == RenderMode::Default {
            anim = anim.with_max_fps(24.0);
        }
        bars.with_animation("waiting-skeleton", anim, |el, delta| {
            el.opacity(1.0 - delta * 0.5)
        })
        .into_any_element()
    };
    v_flex()
        .size_full()
        .p_4()
        .gap_3()
        .child(
            div()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(tr!("response.waiting_first_byte")),
        )
        .child(bars_el)
        .into_any_element()
}

fn empty_state_frame(cx: &App) -> Div {
    div()
        .size_full()
        .flex()
        .items_center()
        .justify_center()
        .text_sm()
        .text_color(cx.theme().muted_foreground)
}

/// 档位提示：官方 `Alert` 的 banner 形态，底色 / 边框 / 图标全部来自主题。
fn notice_bar(text: impl Into<SharedString>) -> AnyElement {
    Alert::warning("tier-notice", text.into())
        .banner()
        .xsmall()
        .into_any_element()
}

/// 全局 / 每个环境 / 每个分类里所有非空的 secret 变量值，去重后按字节长度**降序**排列。
///
/// 长度必须降序：如果 secret A = "abc"、secret B = "abcXYZ" 同时存在，先换 A 会把 B 切掉
/// 一角——"abcXYZ" 变成 "••••••XYZ"，"XYZ" 这部分本属于 B、却没被掩码，明文露了出来。
/// 从最长的开始替换就不会有这个问题：位置上如果两个 secret 都能匹配，长的一定先被处理。
fn secret_values(sets: &VariableSets) -> Vec<String> {
    // 用 BTreeSet 去重（`dedup()` 只去掉相邻重复，排序后长度相同的重复值不一定相邻）
    let unique: std::collections::BTreeSet<String> = sets
        .globals
        .iter()
        .chain(sets.environments.iter().flat_map(|e| e.variables.iter()))
        .chain(sets.folders.values().flat_map(|vars| vars.iter()))
        .filter(|v| v.secret && !v.value.is_empty())
        .map(|v| v.value.clone())
        .collect();
    let mut values: Vec<String> = unique.into_iter().collect();
    values.sort_by_key(|v| std::cmp::Reverse(v.len()));
    values
}

/// 把 `secrets`（须已按 [`secret_values`] 的长度降序排列）里在 `text` 中出现的子串
/// 依次换成掩码。断言失败详情里的载荷（如 `Mismatch` 的 actual/expected）可能夹带
/// 发送时用 `{{secret_var}}` 替换出来的明文，渲染前统一在这里掩掉。
fn mask_with(text: &str, secrets: &[String]) -> String {
    let mut masked = text.to_string();
    for value in secrets {
        if masked.contains(value.as_str()) {
            masked = masked.replace(value.as_str(), "••••••");
        }
    }
    masked
}

/// 提取到的变量当前是否标了 secret（决定「操作」页签里这条提取值要不要掩码显示）。
fn is_extracted_var_secret(
    sets: &VariableSets,
    scope: VarScope,
    folder: Option<Ulid>,
    env_id: Option<Ulid>,
    key: &str,
) -> bool {
    let vars = match scope {
        VarScope::Global => sets.globals.as_slice(),
        VarScope::Environment => sets
            .env(env_id)
            .map(|e| e.variables.as_slice())
            .unwrap_or(&[]),
        VarScope::Folder => folder.map(|id| sets.folder_vars(id)).unwrap_or(&[]),
    };
    vars.iter().any(|v| v.key == key && v.secret)
}

/// 「操作」页签：前置在前、后置在后，每条一行：状态色圆点 + 操作描述 + 原因 / 提取值。
fn render_ops_report(
    report: &OpsReport,
    folder: Option<Ulid>,
    env_id: Option<Ulid>,
    tab: WeakEntity<RequestTab>,
    focus_handle: gpui_kit::FocusHandle,
    cx: &App,
) -> AnyElement {
    let sets = variables::variables(cx);
    // 每次渲染只算一遍、排一次序，逐行复用——secret 列表与行数无关
    let secrets = secret_values(sets);
    let line = |ix: usize,
                title: SharedString,
                outcome: &OpOutcome,
                extra: Option<SharedString>| {
        let (tone, color) = match outcome {
            OpOutcome::Passed => (crate::ui::StatusTone::Success, cx.theme().success),
            OpOutcome::Failed(_) => (crate::ui::StatusTone::Danger, cx.theme().danger),
            OpOutcome::Skipped(_) => (crate::ui::StatusTone::Warning, cx.theme().warning),
        };
        let detail = op_detail(outcome).map(|text| SharedString::from(mask_with(&text, &secrets)));
        let is_no_env = matches!(outcome, OpOutcome::Skipped(OpSkip::NoActiveEnvironment));
        let is_scope_skip = matches!(
            outcome,
            OpOutcome::Skipped(OpSkip::NoActiveEnvironment | OpSkip::NoFolder)
        );
        let edit_tab = tab.clone();
        let env_focus = focus_handle.clone();
        v_flex()
            .id(("op-result", ix))
            .py_1()
            .gap_0p5()
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(crate::ui::status_indicator(tone, color, cx))
                    .child(div().text_sm().child(title))
                    .child(
                        div()
                            .text_xs()
                            .text_color(color)
                            .child(op_outcome_label(outcome)),
                    ),
            )
            .when_some(detail.or(extra), |v, text| {
                v.child(
                    div()
                        .pl_4()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(text),
                )
            })
            .when(is_scope_skip, |v| {
                v.child(
                    h_flex()
                        .pl_4()
                        .pt_0p5()
                        .gap_1p5()
                        .items_center()
                        .when(is_no_env, |h| {
                            h.child(
                                Button::new(("op-fix-env", ix))
                                    .outline()
                                    .xsmall()
                                    .label(tr!("response.extract_select_env"))
                                    .accessibility_label(tr!("response.extract_select_env"))
                                    .on_click(move |_, window, cx| {
                                        env_focus.dispatch_action(&OpenEnvironments, window, cx);
                                    }),
                            )
                        })
                        .child(
                            Button::new(("op-edit-rule", ix))
                                .ghost()
                                .xsmall()
                                .label(tr!("ops.edit_rule"))
                                .accessibility_label(tr!("ops.edit_rule"))
                                .on_click(move |_, _, cx| {
                                    if let Some(t) = edit_tab.upgrade() {
                                        t.update(cx, |tab, cx| {
                                            tab.response_maximized = false;
                                            tab.request_section = RequestSection::Ops;
                                            cx.notify();
                                        });
                                    }
                                }),
                        ),
                )
            })
    };
    let mut rows: Vec<AnyElement> = Vec::new();
    let mut row_ix = 0usize;
    let mut next_ix = || {
        let i = row_ix;
        row_ix += 1;
        i
    };

    for (op, outcome) in &report.pre {
        let PreOpKind::SetVariable { scope, key, .. } = &op.kind;
        let title = tr!(
            "ops.set_line",
            scope = scope_label(*scope),
            key = key.clone()
        );
        rows.push(line(next_ix(), title, outcome, None).into_any_element());
    }

    for s in &report.pre_scripts {
        if let Some(err) = &s.error {
            let masked_err = mask_with(err, &secrets);
            let title: SharedString = match s.folder {
                Some(fid) => {
                    let tree = crate::state::collections::collections(cx);
                    format!(
                        "{} ({})",
                        tr!("scripts.pre_error_label"),
                        tree.path_label(fid)
                    )
                    .into()
                }
                None => tr!("scripts.pre_error_label"),
            };
            rows.push(
                v_flex()
                    .id(("op-result", next_ix()))
                    .py_1()
                    .gap_0p5()
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(crate::ui::status_indicator(
                                crate::ui::StatusTone::Danger,
                                cx.theme().danger,
                                cx,
                            ))
                            .child(div().text_sm().child(title))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(cx.theme().danger)
                                    .child(tr!("ops.result_failed")),
                            ),
                    )
                    .child(
                        div()
                            .pl_4()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(masked_err),
                    )
                    .into_any_element(),
            );
        }
    }

    for (ix, (op, outcome)) in report.post.results.iter().enumerate() {
        let title: SharedString =
            format!("{} · {}", PostRowKind::from_op(op).label(), row_texts(op).0).into();
        // 提取值按结果行号对应（core 的 `Extracted.index`），不按 key 反查——同一个 key
        // 提取两次也对得上；`apply_extracted` 已把写不进去的行从 extracted 移除，
        // 找得到的都是真正写入的。
        let extra = report
            .post
            .extracted
            .iter()
            .find(|e| e.index == ix)
            .map(|e| {
                let value = if is_extracted_var_secret(sets, e.scope, folder, env_id, &e.key) {
                    "••••••".to_string()
                } else {
                    e.value.clone()
                };
                tr!("ops.extracted_line", key = e.key.clone(), value = value)
            });
        rows.push(line(next_ix(), title, outcome, extra).into_any_element());
    }

    for s in &report.post.script_outcomes {
        for t in &s.tests {
            let color = if t.passed {
                cx.theme().success
            } else {
                cx.theme().danger
            };
            let status_label = if t.passed {
                tr!("ops.result_passed")
            } else {
                tr!("ops.result_failed")
            };
            let test_name = mask_with(&t.name, &secrets);
            let err_detail = t.error.as_ref().map(|e| mask_with(e, &secrets));
            rows.push(
                v_flex()
                    .id(("op-result", next_ix()))
                    .py_1()
                    .gap_0p5()
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(crate::ui::status_indicator(
                                if t.passed {
                                    crate::ui::StatusTone::Success
                                } else {
                                    crate::ui::StatusTone::Danger
                                },
                                color,
                                cx,
                            ))
                            .child(div().text_sm().child(test_name))
                            .child(div().text_xs().text_color(color).child(status_label)),
                    )
                    .when_some(err_detail, |v, msg| {
                        v.child(
                            div()
                                .pl_4()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(msg),
                        )
                    })
                    .into_any_element(),
            );
        }
        if let Some(err) = &s.error {
            let masked_err = mask_with(err, &secrets);
            let title: SharedString = match s.folder {
                Some(fid) => {
                    let tree = crate::state::collections::collections(cx);
                    format!(
                        "{} ({})",
                        tr!("scripts.post_error_label"),
                        tree.path_label(fid)
                    )
                    .into()
                }
                None => tr!("scripts.post_error_label"),
            };
            rows.push(
                v_flex()
                    .id(("op-result", next_ix()))
                    .py_1()
                    .gap_0p5()
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(crate::ui::status_indicator(
                                crate::ui::StatusTone::Danger,
                                cx.theme().danger,
                                cx,
                            ))
                            .child(div().text_sm().child(title))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(cx.theme().danger)
                                    .child(tr!("ops.result_failed")),
                            ),
                    )
                    .child(
                        div()
                            .pl_4()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(masked_err),
                    )
                    .into_any_element(),
            );
        }
    }

    let console_logs: Vec<(ConsoleLevel, String)> = report
        .pre_scripts
        .iter()
        .chain(report.post.script_outcomes.iter())
        .flat_map(|s| s.logs.iter())
        .map(|entry| (entry.level, mask_with(&entry.message, &secrets)))
        .collect();
    if !console_logs.is_empty() {
        let mono = cx.theme().mono_font_family.clone();
        let muted = cx.theme().muted_foreground;
        let log_rows: Vec<AnyElement> = console_logs
            .into_iter()
            .enumerate()
            .map(|(ix, (level, msg))| {
                let (tag, color) = match level {
                    ConsoleLevel::Log => ("[LOG]", muted),
                    ConsoleLevel::Warn => ("[WARN]", cx.theme().warning),
                    ConsoleLevel::Error => ("[ERROR]", cx.theme().danger),
                };
                h_flex()
                    .id(("console-log", ix))
                    .gap_2()
                    .items_start()
                    .font_family(mono.clone())
                    .text_xs()
                    .child(div().flex_none().text_color(color).child(tag))
                    .child(div().flex_1().min_w_0().child(msg))
                    .into_any_element()
            })
            .collect();
        rows.push(
            v_flex()
                .id("script-console-section")
                .mt_3()
                .pt_2()
                .border_t_1()
                .border_color(cx.theme().border)
                .gap_1()
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(muted)
                        .child(tr!("scripts.console_title")),
                )
                .children(log_rows)
                .into_any_element(),
        );
    }

    v_flex()
        .id("ops-section")
        .size_full()
        .min_h_0()
        .overflow_y_scroll()
        .p_3()
        .children(rows)
        .into_any_element()
}

impl RequestTab {
    pub fn render_response_pane(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if self.body_mode == crate::state::request_tab::BodyMode::GraphQl
            && (self.gql_sub.phase.is_active()
                || !self.gql_sub.items.is_empty()
                || matches!(
                    self.gql_sub.phase,
                    crate::state::graphql::GqlSubPhase::Failed(_)
                        | crate::state::graphql::GqlSubPhase::Completed
                ))
        {
            return self.render_gql_subscription_pane(cx);
        }
        // Ensure any dehydrated response is hydrated before reading docs/editor below.
        self.rehydrate_response(window, cx);
        // 只取用得上的两样（一个 bool、一个 Copy 枚举），不整份 clone 证书——
        // 那是八个 String，每帧重绘都要重新分配一遍
        let (
            is_done,
            has_pretty,
            is_markdown,
            sse_done,
            is_llm_sse,
            sse_text_mode,
            is_llm_json,
            llm_has_warning,
            banner,
            is_json,
            has_image,
            is_svg_image,
            media_mode,
            has_json_table,
            json_mode,
        ) = match &self.response {
            ResponseState::Done { view, .. } => {
                let cert = view.meta.certificate.as_deref();
                let sse_text = view
                    .sse
                    .as_ref()
                    .is_some_and(|sse| self.effective_sse_mode(sse) == SseBodyMode::Text);
                let llm_sse = view
                    .sse
                    .as_ref()
                    .is_some_and(|sse| sse.report.has_any_llm_data());
                let llm_json = view.llm_json.is_some();
                let llm_warn = view
                    .sse
                    .as_ref()
                    .map(|sse| sse.report.has_warning())
                    .or_else(|| view.llm_json.as_ref().map(|j| j.report.has_warning()))
                    .unwrap_or(false);
                let is_svg = view.image.as_ref().is_some_and(|img| img.format.is_svg());
                (
                    true,
                    view.has_pretty(),
                    view.sse.is_none()
                        && !view.has_pretty()
                        && view.image.is_none()
                        && is_markdown_content_type(view.meta.content_type.as_deref()),
                    view.sse.is_some(),
                    llm_sse,
                    sse_text,
                    llm_json,
                    llm_warn,
                    // 证书没问题时不打扰，只有体检出结果才挂横幅
                    cert.filter(|info| !info.is_trustworthy())
                        .and_then(|info| info.warnings.first().copied()),
                    view.kind == getcat_core::detect::ContentKind::Json && view.sse.is_none(),
                    view.image.is_some(),
                    is_svg,
                    view.media_mode,
                    view.has_json_table(),
                    view.json_mode,
                )
            }
            _ => (
                false,
                false,
                false,
                false,
                false,
                false,
                false,
                false,
                None,
                false,
                false,
                false,
                MediaViewMode::Preview,
                false,
                JsonBodyMode::Text,
            ),
        };
        let section = self.response_section;
        let compact = self.is_response_compact();
        let narrow = self.is_response_narrow();
        let has_filter_expr = !self.filter.expression(cx).is_empty();
        let filter_eligible =
            is_json && (!is_llm_json || self.llm_json_mode == LlmJsonMode::Source);
        let show_filter_bar = filter_eligible
            && section == ResponseSection::Body
            && (!compact || self.filter_bar_expanded || has_filter_expr);
        let show_compact_filter_toggle =
            compact && filter_eligible && section == ResponseSection::Body;
        let filter_bar = show_filter_bar.then(|| self.render_filter_bar(window, cx));
        let filter_output = (matches!(self.response, ResponseState::Done { .. })
            && filter_eligible
            && section == ResponseSection::Body
            && matches!(
                self.filter.status,
                crate::state::response_filter::FilterStatus::Matches(_)
            ))
        .then(|| self.render_filter_output(window, cx));
        let llm_alert_banner = if section == ResponseSection::Body {
            match &self.response {
                ResponseState::Done { view, .. } => {
                    if let Some(sse) = &view.sse
                        && sse.report.has_any_llm_data()
                    {
                        let report = sse.report.clone();
                        let in_adv = self.effective_sse_mode(sse) == SseBodyMode::Advanced;
                        llm_inspector::render_llm_alert_banner(&report, true, in_adv, cx)
                    } else if let Some(llm_json) = &view.llm_json {
                        let report = llm_json.report.clone();
                        let in_adv = self.llm_json_mode == LlmJsonMode::Advanced;
                        llm_inspector::render_llm_alert_banner(&report, false, in_adv, cx)
                    } else {
                        None
                    }
                }
                _ => None,
            }
        } else {
            None
        };
        let ops_report = self.ops_report();
        // 页签随响应变：没有完成的响应就没有「高级信息」，没有启用操作时没有「操作」
        let sections = ResponseSection::visible(is_done, ops_report.is_some());
        let selected_section = sections.iter().position(|s| *s == section).unwrap_or(0);
        let clicked_sections = sections.clone();
        // Idle 下没东西可清；InFlight 归 URL 栏的取消按钮管，这里不掺和
        let can_clear = matches!(
            self.response,
            ResponseState::Done { .. } | ResponseState::Failed { .. }
        );
        let wrap_response = settings::current(cx).wrap_response_body;
        let wrap_available = self.response_wrap_available();
        let copy_target = self.copy_target();
        let tab = cx.entity();

        v_flex()
            .relative()
            .size_full()
            .min_h_0()
            .child(self.measure_response_pane_size(cx))
            // 顶栏拆成两行：状态元数据与操作一行、页签与 Pretty/Raw 一行。全挤在一行时，
            // 右侧按钮组 flex_none 不收缩、左侧又没裁剪，窄面板下状态文字会直接画到按钮上。
            // 请求侧的 Body 工具条早就是这么拆的（见 request_pane::render_body_section）。
            .child(
                h_flex()
                    .map(|h| if compact { h.h_8() } else { h.h_9() })
                    .px_3()
                    .gap_2()
                    .items_center()
                    .justify_between()
                    // 可压缩 + 裁剪：再窄也只是把 HTTP 版本这类次要信息切掉，不会溢出压到按钮上
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .child(self.render_status_line(window, cx)),
                    )
                    .child(
                        h_flex()
                            .flex_none()
                            .gap_1()
                            .items_center()
                            // Button 没有 aria_label（只实现 InteractiveElement），
                            // tooltip 就是这几个图标按钮对外的可读名字，一个都不能省
                            // 复制当前页：Body 页整份正文、Headers 页全部响应头。文本在点击时才拼，
                            // 渲染期只看有没有目标（响应体可能几十 MB）。
                            .when_some(copy_target, |h, target| {
                                let tab = tab.clone();
                                let tooltip = match copy_shortcut_label(cx) {
                                    Some(key) => format!("{} ({key})", target.tooltip()),
                                    None => target.tooltip().to_string(),
                                };
                                h.child(
                                    Clipboard::new("copy-response")
                                        .value_fn(move |_, cx| {
                                            tab.read(cx)
                                                .copy_target_text()
                                                .unwrap_or_default()
                                                .into()
                                        })
                                        .tooltip(tooltip),
                                )
                            })
                            .when(is_done, |h| {
                                h.child(
                                    Button::new("find-in-response")
                                        .ghost()
                                        .xsmall()
                                        .icon(IconName::Search)
                                        .accessibility_label(tr!("response.find"))
                                        .tooltip_with_action(
                                            tr!("response.find"),
                                            &FindInResponse,
                                            None,
                                        )
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.find_in_response(window, cx)
                                        })),
                                )
                                // 换行只对 A 档的只读 Editor 有意义：B/C 档走 uniform_list，
                                // 等高行是它的硬前提，换行会直接把虚拟化算法弄乱。那两档
                                // 下按钮置灰并在 tooltip 里说明去处（横向滚动条现在常驻）。
                                .child({
                                    let btn = Button::new("wrap-response-body")
                                        .ghost()
                                        .xsmall()
                                        .icon(Icon::empty().path(ICON_WRAP_TEXT))
                                        .accessibility_label(tr!("response.wrap_lines"))
                                        .selected(wrap_response && wrap_available)
                                        .disabled(!wrap_available)
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.toggle_response_wrap(cx)
                                        }));
                                    if wrap_available {
                                        btn.tooltip_with_action(
                                            tr!("response.wrap_lines"),
                                            &ToggleResponseWrap,
                                            None,
                                        )
                                    } else {
                                        btn.tooltip(tr!("response.wrap_unavailable"))
                                    }
                                })
                                .child(
                                    Button::new("save-body")
                                        .ghost()
                                        .xsmall()
                                        .icon(IconName::HardDrive)
                                        .accessibility_label(tr!("response.save_to_file"))
                                        .tooltip(tr!("response.save_to_file"))
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.save_body(window, cx)
                                        })),
                                )
                                .when(
                                    self.saved_id.is_some(),
                                    |h| {
                                        let mut btn = Button::new("save-as-example")
                                            .ghost()
                                            .xsmall()
                                            .icon(Icon::new(gpui_kit::assets::IconName::Bookmark))
                                            .accessibility_label(tr!(
                                                "docs_auth_ui.save_as_example"
                                            ))
                                            .tooltip(tr!("docs_auth_ui.save_as_example"))
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.prompt_save_example(window, cx);
                                            }));
                                        if !compact && !narrow {
                                            btn = btn.label(tr!("docs_auth_ui.save_as_example"));
                                        }
                                        h.child(btn)
                                    },
                                )
                            })
                            .when(
                                self.saved_id.is_some() && !self.saved_examples.is_empty(),
                                |h| h.child(self.render_examples_popover(is_done, cx)),
                            )
                            .child({
                                let maximized = self.response_maximized;
                                let label = if maximized {
                                    tr!("response.restore_pane")
                                } else {
                                    tr!("response.maximize_pane")
                                };
                                let icon = if maximized {
                                    gpui_kit::assets::IconName::Minimize
                                } else {
                                    gpui_kit::assets::IconName::Maximize
                                };
                                let mut btn = Button::new("response-maximize")
                                    .ghost()
                                    .xsmall()
                                    .icon(Icon::new(icon))
                                    .accessibility_label(label.clone())
                                    .tooltip(label.clone())
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.toggle_response_maximized(cx)
                                    }));
                                if maximized {
                                    btn = btn.label(label);
                                }
                                btn
                            })
                            .when(can_clear, |h| {
                                h.child(
                                    Button::new("clear-response")
                                        .ghost()
                                        .xsmall()
                                        .icon(IconName::Delete)
                                        .accessibility_label(tr!("response.clear"))
                                        .tooltip(tr!("response.clear"))
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.clear_response(window, cx)
                                        })),
                                )
                            }),
                    ),
            )
            // 时间轴：状态行之下、页签之上，DNS → 下载一眼看全；紧凑模式下收进状态行耗时 Popover
            .when(!compact, |v| {
                v.when_some(self.render_timeline_strip(window, cx), |v, strip| {
                    v.child(strip)
                })
            })
            .child(
                h_flex()
                    .map(|h| if compact { h.h_8() } else { h.h_9() })
                    .px_3()
                    .gap_2()
                    .items_center()
                    .justify_between()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .child(
                        TabBar::new("response-sections")
                            .underline()
                            .xsmall()
                            .selected_index(selected_section)
                            .on_click(cx.listener(move |this, ix: &usize, _, cx| {
                                if let Some(next) = clicked_sections.get(*ix) {
                                    this.response_section = *next;
                                    cx.notify();
                                }
                            }))
                            .children(sections.iter().map(|s| match s {
                                ResponseSection::Body => Tab::new().label("Body"),
                                ResponseSection::Headers => Tab::new().label("Headers"),
                                ResponseSection::Advanced => {
                                    Tab::new().label(tr!("response.section_advanced"))
                                }
                                ResponseSection::Ops => Tab::new().label(match ops_report {
                                    Some(r) => tr!(
                                        "ops.section_title",
                                        passed = r.passed(),
                                        total = r.total()
                                    ),
                                    None => tr!("ops.section_title", passed = 0, total = 0),
                                }),
                            })),
                    )
                    .child(
                        h_flex()
                            .flex_none()
                            .gap_1p5()
                            .items_center()
                            .when(show_compact_filter_toggle, |h| {
                                h.child(
                                    Button::new("toggle-response-filter")
                                        .ghost()
                                        .xsmall()
                                        .selected(show_filter_bar)
                                        .label(tr!("response.filter_toggle"))
                                        .accessibility_label(tr!("response.filter_toggle_tooltip"))
                                        .tooltip(tr!("response.filter_toggle_tooltip"))
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            if !this.filter.expression(cx).is_empty() {
                                                let input = this.ensure_filter_input(window, cx);
                                                input.update(cx, |s, cx| s.focus(window, cx));
                                            } else {
                                                this.filter_bar_expanded =
                                                    !this.filter_bar_expanded;
                                                if this.filter_bar_expanded {
                                                    let input =
                                                        this.ensure_filter_input(window, cx);
                                                    input.update(cx, |s, cx| s.focus(window, cx));
                                                }
                                                cx.notify();
                                            }
                                        })),
                                )
                            })
                            // Image / SVG responses: Preview | Hex (raster) or Preview | Pretty | Raw (SVG)
                            .when(has_image && !sse_done, |h| {
                                if is_svg_image {
                                    let selected = if media_mode == MediaViewMode::Preview {
                                        0
                                    } else if self.pretty {
                                        1
                                    } else {
                                        2
                                    };
                                    h.child(
                                        TabBar::new("svg-media-mode")
                                            .segmented()
                                            .xsmall()
                                            .selected_index(selected)
                                            .on_click(cx.listener(
                                                |this, ix: &usize, window, cx| {
                                                    if let ResponseState::Done { view, .. } =
                                                        &mut this.response
                                                    {
                                                        if *ix == 0 {
                                                            view.media_mode =
                                                                MediaViewMode::Preview;
                                                            this.md_scroll
                                                                .set_offset(point(px(0.), px(0.)));
                                                            cx.notify();
                                                        } else {
                                                            view.media_mode = MediaViewMode::Source;
                                                            this.set_pretty(*ix == 1, window, cx);
                                                            cx.notify();
                                                        }
                                                    }
                                                },
                                            ))
                                            .child(tr!("media_view.preview_mode"))
                                            .child(tr!("media_view.pretty_mode"))
                                            .child(tr!("media_view.raw_mode")),
                                    )
                                } else {
                                    let selected = if media_mode == MediaViewMode::Preview {
                                        0
                                    } else {
                                        1
                                    };
                                    h.child(
                                        TabBar::new("image-media-mode")
                                            .segmented()
                                            .xsmall()
                                            .selected_index(selected)
                                            .on_click(cx.listener(|this, ix: &usize, _, cx| {
                                                if let ResponseState::Done { view, .. } =
                                                    &mut this.response
                                                {
                                                    view.media_mode = if *ix == 0 {
                                                        MediaViewMode::Preview
                                                    } else {
                                                        MediaViewMode::Source
                                                    };
                                                    this.body_scroll
                                                        .scroll_to_item(0, ScrollStrategy::Top);
                                                    this.md_scroll
                                                        .set_offset(point(px(0.), px(0.)));
                                                    cx.notify();
                                                }
                                            }))
                                            .child(tr!("media_view.preview_mode"))
                                            .child(tr!("media_view.hex_mode")),
                                    )
                                }
                            })
                            // Non-streaming LLM JSON: [Rendered | Plain Text] (in Concise) +
                            // [Concise | Advanced | Pretty | Raw (| Table)]
                            .when(is_llm_json && !sse_done, |h| {
                                let selected = match self.llm_json_mode {
                                    LlmJsonMode::Concise => 0,
                                    LlmJsonMode::Advanced => 1,
                                    LlmJsonMode::Source => {
                                        if has_json_table && json_mode == JsonBodyMode::Table {
                                            4
                                        } else if self.pretty {
                                            2
                                        } else {
                                            3
                                        }
                                    }
                                };
                                let adv_label: SharedString = if llm_has_warning {
                                    format!("{} •", tr!("llm_view.mode_advanced")).into()
                                } else {
                                    tr!("llm_view.mode_advanced")
                                };
                                let mut bar = TabBar::new("llm-json-mode")
                                    .segmented()
                                    .xsmall()
                                    .selected_index(selected)
                                    .on_click(cx.listener(
                                        |this, ix: &usize, window, cx| match *ix {
                                            0 => this.set_llm_json_mode(
                                                LlmJsonMode::Concise,
                                                window,
                                                cx,
                                            ),
                                            1 => this.set_llm_json_mode(
                                                LlmJsonMode::Advanced,
                                                window,
                                                cx,
                                            ),
                                            4 => {
                                                this.set_llm_json_mode(
                                                    LlmJsonMode::Source,
                                                    window,
                                                    cx,
                                                );
                                                this.set_json_mode(JsonBodyMode::Table, window, cx);
                                            }
                                            other => {
                                                this.set_llm_json_mode(
                                                    LlmJsonMode::Source,
                                                    window,
                                                    cx,
                                                );
                                                this.set_json_mode(JsonBodyMode::Text, window, cx);
                                                this.set_pretty(other == 2, window, cx);
                                            }
                                        },
                                    ))
                                    .child(tr!("llm_view.mode_concise"))
                                    .child(adv_label)
                                    .child(tr!("llm_view.source_pretty"))
                                    .child(tr!("llm_view.source_raw"));
                                if has_json_table {
                                    bar = bar.child(tr!("llm_view.source_table"));
                                }
                                h.child(
                                    h_flex()
                                        .gap_1p5()
                                        .items_center()
                                        .when(self.llm_json_mode == LlmJsonMode::Concise, |inner| {
                                            inner.child(
                                                TabBar::new("llm-json-markdown-toggle")
                                                    .segmented()
                                                    .xsmall()
                                                    .selected_index(if self.sse_markdown {
                                                        0
                                                    } else {
                                                        1
                                                    })
                                                    .on_click(cx.listener(
                                                        |this, ix: &usize, window, cx| {
                                                            this.set_done_sse_markdown(
                                                                *ix == 0,
                                                                window,
                                                                cx,
                                                            );
                                                        },
                                                    ))
                                                    .child(tr!("llm_view.render_mode"))
                                                    .child(tr!("llm_view.plain_mode")),
                                            )
                                        })
                                        .child(bar),
                                )
                            })
                            // 只有存在美化文本时才提供 Pretty/Raw(/Table) 切换（SSE、SVG 与 LLM JSON 有独立段控）
                            .when(has_pretty && !has_image && !sse_done && !is_llm_json, |h| {
                                let formatting =
                                    self.is_pretty_formatting() || self.is_json_table_loading();
                                let selected = if has_json_table && json_mode == JsonBodyMode::Table
                                {
                                    2
                                } else if self.pretty {
                                    0
                                } else {
                                    1
                                };
                                let mut bar = TabBar::new("pretty-raw")
                                    .segmented()
                                    .xsmall()
                                    .selected_index(selected)
                                    .on_click(cx.listener(|this, ix: &usize, window, cx| {
                                        if *ix == 2 {
                                            this.set_json_mode(JsonBodyMode::Table, window, cx);
                                        } else {
                                            this.set_json_mode(JsonBodyMode::Text, window, cx);
                                            this.set_pretty(*ix == 0, window, cx);
                                        }
                                    }))
                                    .child(tr!("media_view.pretty_mode"))
                                    .child(tr!("media_view.raw_mode"));
                                if has_json_table {
                                    bar = bar.child(tr!("media_view.table_mode"));
                                }
                                h.child(
                                    h_flex()
                                        .gap_1p5()
                                        .items_center()
                                        .when(formatting, |inner| {
                                            inner.child(
                                                h_flex()
                                                    .gap_1()
                                                    .items_center()
                                                    .text_xs()
                                                    .text_color(cx.theme().muted_foreground)
                                                    .child(crate::ui::animated_spinner(cx))
                                                    .child(tr!("response.formatting_pretty")),
                                            )
                                        })
                                        .child(bar),
                                )
                            })
                            .when(is_markdown, |h| {
                                h.child(
                                    TabBar::new("md-raw")
                                        .segmented()
                                        .xsmall()
                                        .selected_index(if self.pretty { 0 } else { 1 })
                                        .on_click(cx.listener(|this, ix: &usize, window, cx| {
                                            this.set_pretty(*ix == 0, window, cx)
                                        }))
                                        .child(tr!("response.markdown_mode"))
                                        .child(tr!("response.raw_mode")),
                                )
                            })
                            .when(sse_done, |h| {
                                let sse_bar = if is_llm_sse {
                                    let adv_label: SharedString = if llm_has_warning {
                                        format!("{} •", tr!("llm_view.mode_advanced")).into()
                                    } else {
                                        tr!("llm_view.mode_advanced")
                                    };
                                    TabBar::new("sse-mode")
                                        .segmented()
                                        .xsmall()
                                        .selected_index(self.sse_mode.index())
                                        .on_click(cx.listener(|this, ix: &usize, window, cx| {
                                            this.set_sse_mode(
                                                SseBodyMode::from_index(*ix),
                                                window,
                                                cx,
                                            )
                                        }))
                                        .child(SseBodyMode::Text.label())
                                        .child(adv_label)
                                        .child(SseBodyMode::Events.label())
                                        .child(SseBodyMode::Raw.label())
                                } else {
                                    let non_llm_ix = if self.sse_mode == SseBodyMode::Raw {
                                        1
                                    } else {
                                        0
                                    };
                                    TabBar::new("sse-mode")
                                        .segmented()
                                        .xsmall()
                                        .selected_index(non_llm_ix)
                                        .on_click(cx.listener(|this, ix: &usize, window, cx| {
                                            let next = if *ix == 1 {
                                                SseBodyMode::Raw
                                            } else {
                                                SseBodyMode::Events
                                            };
                                            this.set_sse_mode(next, window, cx)
                                        }))
                                        .child(tr!("response.sse_mode_events"))
                                        .child(tr!("response.sse_mode_raw"))
                                };
                                h.child(
                                    h_flex()
                                        .gap_1p5()
                                        .items_center()
                                        .when(sse_text_mode, |inner| {
                                            inner.child(
                                                TabBar::new("sse-markdown-toggle")
                                                    .segmented()
                                                    .xsmall()
                                                    .selected_index(if self.sse_markdown {
                                                        0
                                                    } else {
                                                        1
                                                    })
                                                    .on_click(cx.listener(
                                                        |this, ix: &usize, window, cx| {
                                                            this.set_done_sse_markdown(
                                                                *ix == 0,
                                                                window,
                                                                cx,
                                                            );
                                                        },
                                                    ))
                                                    .child(tr!("llm_view.render_mode"))
                                                    .child(tr!("llm_view.plain_mode")),
                                            )
                                        })
                                        .child(sse_bar),
                                )
                            }),
                    ),
            )
            // 搜索提示原本挤在顶栏右侧（max_w_96），是把那一行撑爆的主因之一。
            // 挪成横幅后既不再抢顶栏的宽度，文字也不用截断了。
            .when_some(self.notice.clone(), |v, notice| {
                v.child(
                    Alert::info("search-notice", notice.text())
                        .banner()
                        .xsmall(),
                )
            })
            .when_some(banner, |v, warning| {
                v.child(self.render_certificate_banner(warning, cx))
            })
            .when_some(llm_alert_banner, |v, alert| v.child(alert))
            // JSON 响应的 Body 页才有过滤条；表达式为空时它只是一行输入框
            .when_some(filter_bar, |v, bar| v.child(bar))
            .child(div().flex_1().min_h_0().child(self.render_response_body(
                section,
                filter_output,
                window,
                cx,
            )))
            .into_any_element()
    }

    /// 证书体检出问题时挂在响应上方的常驻横幅。
    ///
    /// 这条只在请求**成功**时出现——校验关着，自签名 / 过期证书照样能连上，
    /// 用户需要知道「连是连上了，但这张证书不可信」。
    fn render_certificate_banner(
        &self,
        warning: getcat_core::tls::CertWarning,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        h_flex()
            .items_center()
            .gap_2()
            .px_3()
            .py_1()
            .border_b_1()
            .border_color(cx.theme().warning.opacity(0.3))
            .bg(cx.theme().warning.opacity(0.08))
            .text_xs()
            .child(div().flex_1().min_w_0().child(tr!(
                "response.cert_banner",
                issue = cert_warning_label(warning)
            )))
            .child(
                Button::new("view-certificate")
                    .ghost()
                    .xsmall()
                    .label(tr!("response.cert_view"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.response_section = ResponseSection::Advanced;
                        cx.notify();
                    })),
            )
    }

    fn render_response_body(
        &self,
        section: ResponseSection,
        filter_output: Option<AnyElement>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        match &self.response {
            ResponseState::Idle => {
                let send_key = Kbd::binding_for_action(&SendRequest, None, window);
                if let Some(origin_badge) = self.history_origin_badge() {
                    return v_flex()
                        .size_full()
                        .items_center()
                        .justify_center()
                        .gap_1p5()
                        .px_4()
                        .text_center()
                        .child(
                            div().text_sm().text_color(cx.theme().foreground).child(tr!(
                                "response.history_snapshot_idle",
                                origin = origin_badge
                            )),
                        )
                        .child(
                            h_flex()
                                .gap_1()
                                .items_center()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(tr!("response.idle_prefix"))
                                .children(send_key),
                        )
                        .into_any_element();
                }
                let curl_focus = self.focus_handle(cx);
                let tpl_focus = self.focus_handle(cx);
                v_flex()
                    .size_full()
                    .items_center()
                    .justify_center()
                    .gap_2p5()
                    .px_4()
                    .text_center()
                    .child(
                        h_flex()
                            .gap_1()
                            .items_center()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .child(tr!("response.idle_prefix"))
                            .children(send_key),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(
                                Button::new("idle-import-curl")
                                    .outline()
                                    .xsmall()
                                    .label(tr!("tools.import_curl.title"))
                                    .accessibility_label(tr!("tools.import_curl.title"))
                                    .on_click(move |_, window, cx| {
                                        curl_focus.dispatch_action(&OpenImportCurl, window, cx);
                                    }),
                            )
                            .child(
                                Button::new("idle-open-templates")
                                    .outline()
                                    .xsmall()
                                    .label(tr!("response.idle_pick_template"))
                                    .accessibility_label(tr!("response.idle_pick_template"))
                                    .on_click(move |_, window, cx| {
                                        tpl_focus.dispatch_action(&OpenTemplates, window, cx);
                                    }),
                            ),
                    )
                    .into_any_element()
            }
            ResponseState::InFlight {
                received,
                total,
                live_view,
                ..
            } => {
                // SSE: rendered by an isolated child view receiving incremental delta pushes.
                if let Some(view) = live_view {
                    return view.clone().into_any_element();
                }
                // 首字节之前：几行骨架占住正文的位置，一有字节就撤掉换成进度文字
                if *received == 0 {
                    return render_waiting_skeleton(cx);
                }
                let text = match total {
                    Some(t) => tr!(
                        "response.in_flight",
                        received = format_bytes(*received),
                        total = format_bytes(*t)
                    ),
                    None => tr!(
                        "response.in_flight_unknown",
                        received = format_bytes(*received)
                    ),
                };
                empty_state(text, cx)
            }
            ResponseState::Failed {
                error: RequestError::Cancelled,
                ..
            } => empty_state(tr!("response.cancelled"), cx),
            ResponseState::Failed { error, ops, .. } => {
                // 「操作」页签且这次失败挂了报告：前置结果 + 后置「请求失败，未执行」照常可看
                if section == ResponseSection::Ops
                    && let Some(report) = ops
                {
                    return render_ops_report(
                        report,
                        self.saved_folder,
                        self.effective_environment(cx),
                        cx.entity().downgrade(),
                        self.focus_handle(cx),
                        cx,
                    );
                }
                v_flex()
                    .size_full()
                    .items_center()
                    .justify_center()
                    .gap_2()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(cx.theme().danger)
                            .child(error_kind(error)),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(error_detail(error)),
                    )
                    // 显式挑了版本又失败，多半是服务端不支持这一版——reqwest 的原话
                    // （"frame with invalid size" 之类）指不到这一点，补一句去处
                    .when(self.options.http_version != HttpVersionPref::Auto, |v| {
                        v.child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(tr!(
                                    "response.forced_version_hint",
                                    version = self.options.http_version.label()
                                )),
                        )
                    })
                    .child(
                        div().pt_1().child(
                            Button::new("open-diagnostics")
                                .outline()
                                .small()
                                .icon(IconName::Globe)
                                .label(tr!("response.open_diagnostics"))
                                .accessibility_label(tr!("response.open_diagnostics"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    // Dispatch from RequestTab's rendered focus handle so the
                                    // action always bubbles to Workspace::open_diagnostics_for_active.
                                    this.focus_handle(cx).dispatch_action(
                                        &DiagnoseActiveTab,
                                        window,
                                        cx,
                                    );
                                })),
                        ),
                    )
                    .into_any_element()
            }
            ResponseState::Done { body, view, ops } => match section {
                ResponseSection::Body => self.render_body_view(body, view, filter_output, cx),
                ResponseSection::Headers => self.render_headers(view, cx),
                ResponseSection::Advanced => self.render_advanced_info(view, window, cx),
                ResponseSection::Ops => match ops {
                    Some(report) => render_ops_report(
                        report,
                        self.saved_folder,
                        self.effective_environment(cx),
                        cx.entity().downgrade(),
                        self.focus_handle(cx),
                        cx,
                    ),
                    // 没有报告时页签本就不出现，防御性地回落到 Body
                    None => self.render_body_view(body, view, filter_output, cx),
                },
            },
        }
    }

    /// Renders a prepared text document by tier (Markdown preview, read-only Editor, or virtualized
    /// lines), returning the empty-body placeholder when the document has no lines.
    fn render_prepared_doc(
        &self,
        doc: &PreparedDoc,
        md_prefix: &'static str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if doc.doc.line_count() == 0 {
            return empty_state(tr!("response.empty_body"), cx);
        }
        if self.is_http_markdown_active() {
            let md_id = SharedString::from(format!("{md_prefix}-{}", self.id));
            return render_markdown_scroll(
                md_id,
                doc.shared_text(),
                &self.md_scroll,
                tr!("response.body_aria"),
            );
        }
        match doc.tier {
            ViewTier::Editor => match self.response_editor() {
                Some(editor) => Editor::new(editor)
                    .aria_label(tr!("response.body_aria"))
                    .font_family(cx.theme().mono_font_family.clone())
                    .text_size(cx.theme().mono_font_size)
                    .readonly(true)
                    .size_full()
                    .into_any_element(),
                None => empty_state(tr!("response.empty_body"), cx),
            },
            ViewTier::Virtual | ViewTier::Preview => render_text_lines(
                "response-lines",
                doc.doc.clone(),
                &self.body_scroll,
                &self.lines_selection,
                cx.listener(|this, _: &SelectAll, window, cx| {
                    this.select_all_response_lines(window, cx)
                }),
                cx,
            )
            .into_any_element(),
        }
    }

    /// Completed SSE Body view: Concise (answer only), Advanced (left directory + split blocks),
    /// Events (with optional LLM category filter chips), or Raw wire payload.
    fn render_sse_body(
        &self,
        view: &ResponseView,
        sse: &SseView,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        match self.effective_sse_mode(sse) {
            SseBodyMode::Text if sse.report.has_any_llm_data() => {
                let top_bar = llm_inspector::render_llm_concise_bar(
                    &sse.report,
                    view.meta.ttfb,
                    self.llm_parse_think_tags_cached,
                    true,
                    cx,
                );
                let content = match self.current_doc(view) {
                    Some(doc) if doc.doc.line_count() > 0 => {
                        self.render_prepared_doc(doc, "sse-md", cx)
                    }
                    _ => llm_inspector::render_llm_empty_answer_card(
                        &sse.report,
                        self.llm_parse_think_tags_cached,
                        true,
                        cx,
                    ),
                };
                v_flex()
                    .size_full()
                    .min_h_0()
                    .child(top_bar)
                    .child(div().flex_1().min_h_0().child(content))
                    .into_any_element()
            }
            SseBodyMode::Advanced => {
                llm_inspector::render_llm_advanced_view(self, &sse.report, view.meta.ttfb, cx)
            }
            SseBodyMode::Events => {
                let filtered =
                    llm_inspector::prepare_filtered_sse_events(sse, self.llm_adv.event_filter, cx);
                v_flex()
                    .size_full()
                    .min_h_0()
                    .child(self.render_sse_stats(view, sse, cx))
                    .when_some(filtered.filter_bar, |v, bar| v.child(bar))
                    .child(div().flex_1().min_h_0().child(render_sse_events(
                        filtered.rows,
                        filtered.longest,
                        &self.body_scroll,
                        cx,
                    )))
                    .into_any_element()
            }
            _ => {
                let content = match self.current_doc(view) {
                    Some(doc) => self.render_prepared_doc(doc, "sse-md", cx),
                    None => empty_state(tr!("response.empty_body"), cx),
                };
                v_flex()
                    .size_full()
                    .min_h_0()
                    .child(self.render_sse_stats(view, sse, cx))
                    .child(div().flex_1().min_h_0().child(content))
                    .into_any_element()
            }
        }
    }

    /// SSE 统计条：TTFT、事件数、token 用量与生成速率。
    ///
    /// TTFT 优先取首个内容 delta 的时刻（在途解析记录），拼不出 delta 的流退回
    /// 首字节时刻（TTFB）。tok/s 按 output_tokens / (总耗时 − TTFT) 计。
    fn render_sse_stats(
        &self,
        view: &ResponseView,
        sse: &SseView,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let ttft = sse.first_delta.or(view.meta.ttfb);
        let rate = match (sse.usage.output_tokens, ttft) {
            (Some(tokens), Some(t)) if view.meta.duration > t => {
                let secs = (view.meta.duration - t).as_secs_f64();
                (secs > 0.).then(|| format!("{:.1}", tokens as f64 / secs))
            }
            _ => None,
        };
        h_flex()
            .flex_wrap()
            .items_center()
            .gap_x_3()
            .px_3()
            .py_1()
            .border_b_1()
            .border_color(cx.theme().border)
            .text_xs()
            .text_color(cx.theme().muted_foreground)
            .when_some(ttft, |h, t| {
                h.child(tr!("response.sse_stats_ttft", value = format_duration(t)))
            })
            .child(tr!("response.sse_stats_events", count = sse.events.len()))
            .when_some(sse.usage.input_tokens, |h, n| {
                h.child(tr!("response.sse_stats_input_tokens", count = n))
            })
            .when_some(sse.usage.output_tokens, |h, n| {
                h.child(tr!("response.sse_stats_output_tokens", count = n))
            })
            .when_some(rate, |h, r| {
                h.child(tr!("response.sse_stats_rate", rate = r))
            })
            .into_any_element()
    }

    /// 按档位分派：图片/SVG 原生 GPU 预览、JSON 表格视图、A 档只读 Editor、B 档 uniform_list 行视图、
    /// C 档摘要 + 前 1 MiB 行视图、二进制摘要 + 虚拟化 Hex 视图。
    fn render_body_view(
        &self,
        body: &BodyStore,
        view: &ResponseView,
        filter_output: Option<AnyElement>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        // SSE 响应整块换成 统计条 + 视图
        if let Some(sse) = &view.sse {
            return self.render_sse_body(view, sse, cx);
        }
        // Recognized non-streaming LLM JSON: Concise or Advanced structured views
        if let Some(llm_json) = &view.llm_json {
            match self.llm_json_mode {
                LlmJsonMode::Concise => {
                    let top_bar = llm_inspector::render_llm_concise_bar(
                        &llm_json.report,
                        view.meta.ttfb,
                        self.llm_parse_think_tags_cached,
                        false,
                        cx,
                    );
                    let content = match self.current_doc(view) {
                        Some(doc) if doc.doc.line_count() > 0 => {
                            self.render_prepared_doc(doc, "llm-json-md", cx)
                        }
                        _ => llm_inspector::render_llm_empty_answer_card(
                            &llm_json.report,
                            self.llm_parse_think_tags_cached,
                            false,
                            cx,
                        ),
                    };
                    return v_flex()
                        .size_full()
                        .min_h_0()
                        .child(top_bar)
                        .child(div().flex_1().min_h_0().child(content))
                        .into_any_element();
                }
                LlmJsonMode::Advanced => {
                    return llm_inspector::render_llm_advanced_view(
                        self,
                        &llm_json.report,
                        view.meta.ttfb,
                        cx,
                    );
                }
                LlmJsonMode::Source => {}
            }
        }
        if let Some(output) = filter_output {
            return output;
        }
        // Native GPU Image / SVG preview
        if let Some(img_view) = &view.image {
            if view.media_mode == MediaViewMode::Preview {
                return self.render_image_preview(img_view, cx);
            }
            if !img_view.format.is_svg() {
                let (hex_data, truncated) = HexData::from_body_store(body);
                let hex_shown = hex_data.len() as u64;
                return v_flex()
                    .size_full()
                    .min_h_0()
                    .child(self.render_image_metadata_bar(img_view, true, cx))
                    .when(truncated, |v| {
                        v.child(notice_bar(tr!(
                            "media_view.hex_truncated_notice",
                            shown = format_bytes(hex_shown),
                            total = format_bytes(view.meta.body_len)
                        )))
                    })
                    .child(div().flex_1().min_h_0().child(render_hex_lines(
                        "response-image-hex",
                        hex_data,
                        &self.body_scroll,
                        cx,
                    )))
                    .into_any_element();
            }
        }
        // Virtualized JSON array-of-objects Table view
        if view.json_mode == JsonBodyMode::Table
            && let Some(table) = &view.json_table
        {
            return render_json_table(table, &self.body_scroll, &self.md_scroll, cx)
                .into_any_element();
        }
        let Some(doc) = view.doc(self.pretty) else {
            let (hex_data, truncated) = HexData::from_body_store(body);
            let hex_shown = hex_data.len() as u64;
            let content = if hex_data.is_empty() {
                empty_state(tr!("response.empty_body"), cx)
            } else {
                render_hex_lines("response-binary-hex", hex_data, &self.body_scroll, cx)
                    .into_any_element()
            };
            return v_flex()
                .size_full()
                .min_h_0()
                .child(self.render_preview_summary(body, view, cx))
                .when(truncated, |v| {
                    v.child(notice_bar(tr!(
                        "media_view.hex_truncated_notice",
                        shown = format_bytes(hex_shown),
                        total = format_bytes(view.meta.body_len)
                    )))
                })
                .child(div().flex_1().min_h_0().child(content))
                .into_any_element();
        };
        let lines = self.render_prepared_doc(doc, "http-md", cx);
        v_flex()
            .size_full()
            .when_some(tier_notice(doc.tier), |v, text| v.child(notice_bar(text)))
            .when(view.is_preview(), |v| {
                v.child(self.render_preview_summary(body, view, cx))
            })
            .child(div().flex_1().min_h_0().child(lines))
            .into_any_element()
    }

    /// Metadata header bar for image and SVG previews: format badge, pixel dimensions, byte size,
    /// and a quick toggle between Preview and Hex / Raw.
    fn render_image_metadata_bar(
        &self,
        img_view: &ImageView,
        showing_hex: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let accent = crate::theme::accent_foreground(cx);
        let is_svg = img_view.format.is_svg();
        let (toggle_id, toggle_label): (&'static str, SharedString) = if showing_hex {
            ("image-toggle-preview", tr!("media_view.switch_to_preview"))
        } else if is_svg {
            ("image-toggle-raw", tr!("media_view.switch_to_raw"))
        } else {
            ("image-toggle-hex", tr!("media_view.switch_to_hex"))
        };
        h_flex()
            .flex_none()
            .px_3()
            .py_1p5()
            .gap_3()
            .items_center()
            .justify_between()
            .border_b_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().secondary.opacity(0.25))
            .text_xs()
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(
                        Tag::custom(accent, accent, accent)
                            .outline()
                            .xsmall()
                            .child(img_view.format.label()),
                    )
                    .when_some(img_view.dimensions, |h, (w, h_px)| {
                        h.child(div().text_color(muted).child(tr!(
                            "media_view.dimensions",
                            width = w,
                            height = h_px
                        )))
                    })
                    .child(
                        div()
                            .text_color(muted)
                            .child(format_bytes(img_view.byte_len as u64)),
                    ),
            )
            .child(
                Button::new(toggle_id)
                    .outline()
                    .xsmall()
                    .label(toggle_label.clone())
                    .accessibility_label(toggle_label)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if let ResponseState::Done { view, .. } = &mut this.response {
                            if showing_hex {
                                view.media_mode = MediaViewMode::Preview;
                                this.md_scroll.set_offset(point(px(0.), px(0.)));
                                cx.notify();
                            } else if is_svg {
                                view.media_mode = MediaViewMode::Source;
                                this.set_pretty(false, window, cx);
                                cx.notify();
                            } else {
                                view.media_mode = MediaViewMode::Source;
                                this.body_scroll.scroll_to_item(0, ScrollStrategy::Top);
                                cx.notify();
                            }
                        }
                    })),
            )
            .into_any_element()
    }

    /// Native GPU image / SVG preview centered inside a responsive scrollable container with a
    /// subtle theme-aware frame.
    fn render_image_preview(&self, img_view: &ImageView, cx: &mut Context<Self>) -> AnyElement {
        let fallback_text = tr!("media_view.image_load_failed");
        let fallback_color = cx.theme().muted_foreground;
        let radius = cx.theme().radius;
        let border = cx.theme().border;
        let frame_bg = cx.theme().secondary.opacity(0.35);

        let image_el = img(img_view.image.clone())
            .object_fit(ObjectFit::Contain)
            .max_w_full()
            .with_fallback(move || {
                div()
                    .p_4()
                    .text_sm()
                    .text_color(fallback_color)
                    .child(fallback_text.clone())
                    .into_any_element()
            });

        v_flex()
            .size_full()
            .min_h_0()
            .child(self.render_image_metadata_bar(img_view, false, cx))
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_hidden()
                    .child(
                        div()
                            .id("response-image-preview")
                            .role(Role::Group)
                            .aria_label(tr!("media_view.image_preview_aria"))
                            .size_full()
                            .overflow_scroll()
                            .track_scroll(&self.md_scroll)
                            .child(
                                div()
                                    .min_w_full()
                                    .min_h_full()
                                    .p_4()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .child(
                                        div()
                                            .p_3()
                                            .max_w_full()
                                            .rounded(radius)
                                            .border_1()
                                            .border_color(border)
                                            .bg(frame_bg)
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .child(image_el),
                                    ),
                            ),
                    )
                    .child(Scrollbar::new(&self.md_scroll).axis(ScrollbarAxis::Both)),
            )
            .into_any_element()
    }

    /// C 档 / 二进制的摘要块：大小、类型、耗时、临时文件路径与"用系统程序打开"。
    fn render_preview_summary(
        &self,
        body: &BodyStore,
        view: &ResponseView,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let label_w: DefiniteLength = rems(5.).into();
        let mut order = SelectableOrder::new();
        let type_label = view
            .meta
            .content_type
            .clone()
            .map(SharedString::from)
            .unwrap_or_else(|| content_kind_label(view.kind));
        let list = v_flex()
            .gap_1()
            .child(kv_row(
                "preview-size",
                label_w,
                tr!("response.summary.size"),
                format_bytes(view.meta.body_len),
                false,
                &mut order,
                cx,
            ))
            .child(kv_row(
                "preview-type",
                label_w,
                tr!("response.summary.type"),
                type_label,
                true,
                &mut order,
                cx,
            ))
            .child(kv_row(
                "preview-duration",
                label_w,
                tr!("response.summary.duration"),
                format_duration(view.meta.duration),
                false,
                &mut order,
                cx,
            ))
            .when_some(body.path(), |v, path| {
                v.child(kv_row(
                    "preview-temp-file",
                    label_w,
                    tr!("response.summary.temp_file"),
                    path.display().to_string(),
                    true,
                    &mut order,
                    cx,
                ))
            });
        v_flex()
            .gap_2()
            .px_3()
            .py_2()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(list)
            .when(body.path().is_some(), |v| {
                v.child(
                    h_flex().child(
                        Button::new("open-with-system")
                            .outline()
                            .xsmall()
                            .label(tr!("response.open_with_system"))
                            .on_click(cx.listener(|this, _, _, cx| this.open_body_with_system(cx))),
                    ),
                )
            })
            .into_any_element()
    }

    fn prompt_save_example(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(default_name) = self.build_response_example(None).map(|e| e.name) else {
            return;
        };
        let input = cx.new(|cx| {
            let mut state = InputState::new(window, cx)
                .placeholder(tr!("docs_auth_ui.save_example_name_placeholder"));
            state.set_value(default_name, window, cx);
            state
        });
        let tab = cx.entity().downgrade();
        window.open_dialog(cx, move |dialog, _, _| {
            let input_submit = input.clone();
            let tab_submit = tab.clone();
            dialog
                .title(tr!("docs_auth_ui.save_example_title"))
                .child(
                    v_flex()
                        .gap_2()
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .child(tr!("docs_auth_ui.save_example_name_label")),
                        )
                        .child(
                            Input::new(&input)
                                .small()
                                .aria_label(tr!("docs_auth_ui.save_example_name_label")),
                        ),
                )
                .footer(
                    DialogFooter::new()
                        .w_full()
                        .justify_end()
                        .gap_2()
                        .child(
                            Button::new("save-example-cancel")
                                .ghost()
                                .small()
                                .label(tr!("common.cancel"))
                                .accessibility_label(tr!("common.cancel"))
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        )
                        .child(
                            Button::new("save-example-confirm")
                                .primary()
                                .small()
                                .label(tr!("docs_auth_ui.save_example_confirm"))
                                .accessibility_label(tr!("docs_auth_ui.save_example_confirm"))
                                .on_click(move |_, window, cx| {
                                    let name = input_submit.read(cx).value().to_string();
                                    if let Some(tab) = tab_submit.upgrade() {
                                        tab.update(cx, |this, cx| {
                                            this.save_current_as_example(Some(name), cx);
                                        });
                                    }
                                    window.close_dialog(cx);
                                }),
                        ),
                )
        });
    }

    fn open_example_viewer(
        tab: WeakEntity<RequestTab>,
        example: ResponseExample,
        can_compare: bool,
        window: &mut Window,
        cx: &mut App,
    ) {
        let title = tr!(
            "docs_auth_ui.example_viewer_title",
            name = example.name.clone()
        );
        let status_label = if example.status_text.is_empty() {
            example.status.to_string()
        } else {
            format!("{} {}", example.status, example.status_text)
        };
        window.open_dialog(cx, move |dialog, _, cx| {
            let color = status_color(example.status, cx);
            let muted = cx.theme().muted_foreground;
            let border = cx.theme().border;
            let radius = cx.theme().radius;
            let mono = cx.theme().mono_font_family.clone();
            let mono_size = cx.theme().mono_font_size;
            let body_empty = example.body.is_empty();
            let body_copy = example.body.clone();
            let compare_example = example.clone();
            let compare_tab = tab.clone();
            let headers = example.headers.clone();
            let body_text = example.body.clone();
            let status_text = status_label.clone();

            dialog
                .w(px(640.))
                .title(title.clone())
                .child(
                    v_flex()
                        .gap_3()
                        .child(
                            h_flex()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .child(
                                    h_flex()
                                        .gap_2()
                                        .items_center()
                                        .child(
                                            Tag::custom(color, color, color)
                                                .outline()
                                                .xsmall()
                                                .child(status_text),
                                        )
                                        .child(
                                            div()
                                                .text_xs()
                                                .text_color(muted)
                                                .child(format_bytes(example.body.len() as u64)),
                                        ),
                                )
                                .child(
                                    h_flex()
                                        .gap_1()
                                        .items_center()
                                        .child(
                                            Clipboard::new("copy-example-body")
                                                .value(body_copy)
                                                .tooltip(tr!("common.copy")),
                                        )
                                        .when(can_compare, |h| {
                                            h.child(
                                                Button::new("viewer-compare-example")
                                                    .outline()
                                                    .xsmall()
                                                    .label(tr!("docs_auth_ui.example_compare"))
                                                    .accessibility_label(tr!(
                                                        "docs_auth_ui.example_compare"
                                                    ))
                                                    .on_click(move |_, window, cx| {
                                                        if let Some(t) = compare_tab.upgrade() {
                                                            let ex = compare_example.clone();
                                                            t.update(cx, |this, cx| {
                                                                this.compare_example_with_current(
                                                                    ex, cx,
                                                                );
                                                            });
                                                        }
                                                        window.close_dialog(cx);
                                                    }),
                                            )
                                        }),
                                ),
                        )
                        .when(!headers.is_empty(), |v| {
                            v.child(
                                v_flex()
                                    .gap_1()
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(muted)
                                            .child(tr!(
                                                "docs_auth_ui.example_headers",
                                                count = headers.len()
                                            )),
                                    )
                                    .child(
                                        v_flex()
                                            .id("example-viewer-headers")
                                            .max_h(px(120.))
                                            .overflow_y_scroll()
                                            .p_2()
                                            .gap_0p5()
                                            .rounded(radius)
                                            .border_1()
                                            .border_color(border)
                                            .font_family(mono.clone())
                                            .text_size(mono_size)
                                            .children(headers.iter().map(|(k, v)| {
                                                h_flex()
                                                    .gap_2()
                                                    .child(
                                                        div()
                                                            .font_weight(FontWeight::SEMIBOLD)
                                                            .child(format!("{k}:")),
                                                    )
                                                    .child(
                                                        div()
                                                            .flex_1()
                                                            .min_w_0()
                                                            .text_color(muted)
                                                            .child(v.clone()),
                                                    )
                                            })),
                                    ),
                            )
                        })
                        .child(
                            v_flex()
                                .gap_1()
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(muted)
                                        .child(tr!("docs_auth_ui.example_body")),
                                )
                                .child(
                                    div()
                                        .id("example-viewer-body")
                                        .max_h(px(300.))
                                        .overflow_y_scroll()
                                        .p_2p5()
                                        .rounded(radius)
                                        .border_1()
                                        .border_color(border)
                                        .bg(cx.theme().background)
                                        .font_family(mono)
                                        .text_size(mono_size)
                                        .when(body_empty, |d| {
                                            d.text_color(muted)
                                                .child(tr!("docs_auth_ui.example_body_empty"))
                                        })
                                        .when(!body_empty, |d| d.child(body_text)),
                                ),
                        ),
                )
                .footer(
                    DialogFooter::new().w_full().justify_end().child(
                        Button::new("example-viewer-close")
                            .outline()
                            .small()
                            .label(tr!("common.close"))
                            .accessibility_label(tr!("common.close"))
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    ),
                )
        });
    }

    fn render_examples_popover(
        &self,
        can_compare: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let count = self.saved_examples.len();
        let tab = cx.entity().downgrade();
        Popover::new("response-examples")
            .anchor(Anchor::TopRight)
            .trigger(
                Button::new("response-examples-trigger")
                    .outline()
                    .xsmall()
                    .label(tr!("docs_auth_ui.examples_button", count = count))
                    .dropdown_caret(true)
                    .accessibility_label(tr!("docs_auth_ui.examples_aria"))
                    .tooltip(tr!("docs_auth_ui.examples_aria")),
            )
            .content(move |_, _, cx| {
                let Some(entity) = tab.upgrade() else {
                    return div().into_any_element();
                };
                let examples = entity.read(cx).saved_examples.clone();
                let muted = cx.theme().muted_foreground;
                let border = cx.theme().border;

                v_flex()
                    .w(rems(24.))
                    .gap_2()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(muted)
                            .child(tr!("docs_auth_ui.examples_title")),
                    )
                    .when(examples.is_empty(), |v| {
                        v.child(
                            div()
                                .text_xs()
                                .text_color(muted)
                                .child(tr!("docs_auth_ui.examples_empty")),
                        )
                    })
                    .child(
                        v_flex()
                            .id("response-examples-list")
                            .max_h(px(280.))
                            .overflow_y_scroll()
                            .gap_1p5()
                            .children(examples.into_iter().enumerate().map(|(ix, ex)| {
                                let color = status_color(ex.status, cx);
                                let status_str = ex.status.to_string();
                                let size_str = format_bytes(ex.body.len() as u64);
                                let view_tab = tab.clone();
                                let view_ex = ex.clone();
                                let cmp_tab = tab.clone();
                                let cmp_ex = ex.clone();
                                let del_tab = tab.clone();
                                let del_id = ex.id;
                                v_flex()
                                    .id(("response-example-row", ix))
                                    .gap_1()
                                    .p_2()
                                    .rounded(cx.theme().radius)
                                    .border_1()
                                    .border_color(border.opacity(0.7))
                                    .child(
                                        h_flex()
                                            .gap_2()
                                            .items_center()
                                            .child(
                                                Tag::custom(color, color, color)
                                                    .outline()
                                                    .xsmall()
                                                    .child(status_str),
                                            )
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .truncate()
                                                    .text_xs()
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .child(ex.name.clone()),
                                            )
                                            .child(
                                                div()
                                                    .flex_none()
                                                    .text_xs()
                                                    .text_color(muted)
                                                    .child(size_str),
                                            ),
                                    )
                                    .child(
                                        h_flex()
                                            .gap_1()
                                            .justify_end()
                                            .child(
                                                Button::new(("example-view", ix))
                                                    .ghost()
                                                    .xsmall()
                                                    .label(tr!("docs_auth_ui.example_view"))
                                                    .accessibility_label(tr!(
                                                        "docs_auth_ui.example_view"
                                                    ))
                                                    .on_click(move |_, window, cx| {
                                                        RequestTab::open_example_viewer(
                                                            view_tab.clone(),
                                                            view_ex.clone(),
                                                            can_compare,
                                                            window,
                                                            cx,
                                                        );
                                                    }),
                                            )
                                            .child(
                                                Button::new(("example-compare", ix))
                                                    .ghost()
                                                    .xsmall()
                                                    .disabled(!can_compare)
                                                    .label(tr!("docs_auth_ui.example_compare"))
                                                    .accessibility_label(tr!(
                                                        "docs_auth_ui.example_compare"
                                                    ))
                                                    .on_click(move |_, _, cx| {
                                                        if let Some(t) = cmp_tab.upgrade() {
                                                            let ex = cmp_ex.clone();
                                                            t.update(cx, |this, cx| {
                                                                this.compare_example_with_current(
                                                                    ex, cx,
                                                                );
                                                            });
                                                        }
                                                    }),
                                            )
                                            .child(
                                                Button::new(("example-delete", ix))
                                                    .ghost()
                                                    .xsmall()
                                                    .label(tr!("docs_auth_ui.example_delete"))
                                                    .accessibility_label(tr!(
                                                        "docs_auth_ui.example_delete"
                                                    ))
                                                    .on_click(move |_, _, cx| {
                                                        if let Some(t) = del_tab.upgrade() {
                                                            t.update(cx, |this, cx| {
                                                                this.delete_saved_example(
                                                                    del_id, cx,
                                                                );
                                                            });
                                                        }
                                                    }),
                                            ),
                                    )
                            })),
                    )
                    .into_any_element()
            })
    }

    pub fn render_status_line(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        match &self.response {
            ResponseState::Idle => h_flex()
                .text_sm()
                .text_color(muted)
                .child(tr!("response.status_idle"))
                .into_any_element(),
            ResponseState::InFlight {
                started, received, ..
            } => h_flex()
                .gap_3()
                .text_sm()
                .text_color(muted)
                .child(tr!(
                    "response.status_in_flight",
                    elapsed = format_live_elapsed_for(
                        started.elapsed(),
                        settings::current(cx).render_mode
                    )
                ))
                .child(format_bytes(*received))
                .into_any_element(),
            ResponseState::Failed { error, .. } => {
                let cancelled = matches!(error, RequestError::Cancelled);
                h_flex()
                    .text_sm()
                    .text_color(if cancelled { muted } else { cx.theme().danger })
                    .child(if cancelled {
                        tr!("response.status_cancelled")
                    } else {
                        tr!("response.status_failed")
                    })
                    .into_any_element()
            }
            ResponseState::Done { view, ops, .. } => {
                let ops_failed = ops.as_deref().map_or(0, OpsReport::failed);
                let ops_skipped = ops.as_deref().map_or(0, OpsReport::skipped_scope);
                let color = status_color(view.meta.status, cx);
                // Response arrival: fade in and slide up by theme `distance_short` using `motion.duration_normal`.
                // Keying on `generation` replays for each new response; `Presence` handles `reduce_motion`.
                let motion = cx.theme().motion_tokens().clone();
                let travel = motion.distance_short.to_pixels(window.rem_size());
                let arrival = Presence::new(
                    ElementId::from(("response-status", self.generation as usize)),
                    true,
                )
                .transition(
                    Transition::new(motion.duration_normal).easing(motion.easing_enter.clone()),
                )
                .sample(window, cx);
                // 耗时只写总数；紧凑模式下隐藏了下方两行时间轴，点耗时弹出阶段瀑布 Popover。
                let duration_view: AnyElement =
                    if self.is_response_compact() && view.meta.timeline.is_some() {
                        let tab = cx.entity().downgrade();
                        let label = format_duration(view.meta.duration);
                        Popover::new("compact-timeline-popover")
                            .anchor(Anchor::TopLeft)
                            .trigger(
                                Button::new("compact-timeline-trigger")
                                    .ghost()
                                    .xsmall()
                                    .label(label)
                                    .dropdown_caret(true)
                                    .accessibility_label(tr!("response.timeline_popover_aria"))
                                    .tooltip(tr!("response.timeline_popover_aria")),
                            )
                            .content(move |_, _, cx| {
                                let Some(tab) = tab.upgrade() else {
                                    return div().into_any_element();
                                };
                                let t = tab.read(cx);
                                let Some(timeline) = t.response.timeline() else {
                                    return div().into_any_element();
                                };
                                let remote = match &t.response {
                                    ResponseState::Done { view, .. } => view
                                        .meta
                                        .connection
                                        .as_ref()
                                        .and_then(|c| c.remote_addr.clone())
                                        .map(SharedString::from),
                                    _ => None,
                                };
                                crate::ui::timeline_view::render_timeline_popover_card(
                                    timeline, None, remote, cx,
                                )
                            })
                            .into_any_element()
                    } else {
                        div()
                            .text_color(muted)
                            .child(format_duration(view.meta.duration))
                            .into_any_element()
                    };
                let tls = view.meta.connection.as_ref().and_then(|c| c.tls.clone());
                h_flex()
                    .relative()
                    .top(travel * (1. - arrival.progress))
                    .opacity(arrival.progress)
                    .gap_3()
                    .items_center()
                    .text_sm()
                    .child(
                        // 状态码用官方 Tag 的描边形态：圆角与内边距跟主题走，不再手调透明度
                        Tag::custom(color, color, color)
                            .outline()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(
                                h_flex()
                                    .gap_1p5()
                                    .items_center()
                                    .when(
                                        crate::accessibility::state(cx).differentiate_without_color,
                                        |h| {
                                            h.child(crate::ui::status_indicator(
                                                crate::ui::status_tone(view.meta.status),
                                                color,
                                                cx,
                                            ))
                                        },
                                    )
                                    .child(format!(
                                        "{} {}",
                                        view.meta.status, view.meta.status_text
                                    )),
                            ),
                    )
                    .child(duration_view)
                    .child(
                        div()
                            .text_color(muted)
                            .child(format_bytes(view.meta.body_len)),
                    )
                    .when(ops_failed > 0, |h| {
                        let danger = cx.theme().danger;
                        let label = tr!("ops.status_failed_badge", count = ops_failed);
                        h.child(
                            Button::new("ops-failed-badge")
                                .ghost()
                                .xsmall()
                                .text_color(danger)
                                .label(label.clone())
                                .accessibility_label(label)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.response_section = ResponseSection::Ops;
                                    cx.notify();
                                })),
                        )
                    })
                    .when(ops_skipped > 0, |h| {
                        let warning = cx.theme().warning;
                        let label = tr!("ops.status_skipped_badge", count = ops_skipped);
                        h.child(
                            Button::new("ops-skipped-badge")
                                .ghost()
                                .xsmall()
                                .text_color(warning)
                                .label(label.clone())
                                .accessibility_label(label)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.response_section = ResponseSection::Ops;
                                    cx.notify();
                                })),
                        )
                    })
                    .child(div().text_color(muted).child(content_kind_label(view.kind)))
                    // 选了 Auto 时，这是唯一能看出到底走了 h1 还是 h2 的地方
                    .when_some(view.meta.http_version.clone(), |h, version| {
                        h.child(div().text_color(muted).child(version))
                    })
                    // TLS 版本 + 后量子标记：连接安不安全，一眼就能看到
                    .when_some(tls, |h, tls| {
                        let pq = tls.post_quantum;
                        let tip = tr!(
                            "response.tls_badge_tooltip",
                            version = tls.version.clone(),
                            suite = tls.cipher_suite.clone(),
                            group = tls.key_exchange.clone()
                        );
                        h.child(
                            h_flex()
                                .id("response-tls")
                                .gap_1()
                                .items_center()
                                .text_color(muted)
                                .tooltip(move |window, cx| {
                                    Tooltip::new(tip.clone()).build(window, cx)
                                })
                                .child(Icon::new(gpui_kit::assets::IconName::Lock).xsmall())
                                .child(tls.version.clone())
                                .when(pq, |h| {
                                    let success = cx.theme().success;
                                    h.child(
                                        Tag::custom(success, success, success)
                                            .outline()
                                            .xsmall()
                                            .child(tr!("security.pq_short")),
                                    )
                                }),
                        )
                    })
                    .into_any_element()
            }
        }
    }

    fn render_gql_subscription_pane(&self, cx: &mut Context<Self>) -> AnyElement {
        use crate::state::graphql::{GqlSubItemKind, GqlSubPhase};
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let (status, status_color): (SharedString, gpui_kit::Hsla) = match &self.gql_sub.phase {
            GqlSubPhase::Idle => (tr!("ws.status_idle"), muted),
            GqlSubPhase::Connecting => (tr!("ws.status_connecting"), muted),
            GqlSubPhase::Active => (tr!("request.graphql_sub_active"), theme.success),
            GqlSubPhase::Completed => (tr!("request.graphql_sub_completed"), muted),
            GqlSubPhase::Failed(err) => {
                (tr!("ws.status_failed", error = err.clone()), theme.danger)
            }
        };
        let rows = self
            .gql_sub
            .items
            .iter()
            .enumerate()
            .map(|(ix, item)| {
                let (tag, color) = match item.kind {
                    GqlSubItemKind::Data => ("next", theme.success),
                    GqlSubItemKind::Error => ("error", theme.danger),
                    GqlSubItemKind::System => ("info", muted),
                };
                v_flex()
                    .id(("gql-sub-row", ix))
                    .px_3()
                    .py_2()
                    .gap_1()
                    .border_b_1()
                    .border_color(theme.border)
                    .child(
                        h_flex()
                            .gap_2()
                            .text_xs()
                            .child(
                                div()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(color)
                                    .child(tag),
                            )
                            .child(div().text_color(muted).child(format!(
                                "{}.{:03}s",
                                item.at_ms / 1000,
                                item.at_ms % 1000
                            ))),
                    )
                    .child(
                        div()
                            .font_family(theme.mono_font_family.clone())
                            .text_xs()
                            .child(item.text.clone()),
                    )
                    .into_any_element()
            })
            .collect::<Vec<_>>();

        v_flex()
            .size_full()
            .min_h_0()
            .child(
                h_flex()
                    .h_9()
                    .px_3()
                    .gap_3()
                    .items_center()
                    .justify_between()
                    .border_b_1()
                    .border_color(theme.border)
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(status_color)
                            .child(status),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(muted)
                                    .child(self.gql_sub.items.len().to_string()),
                            )
                            .child(
                                Button::new("gql-sub-clear")
                                    .ghost()
                                    .xsmall()
                                    .label(tr!("common.clear"))
                                    .on_click(cx.listener(|this, _, _, cx| this.gql_sub_clear(cx))),
                            ),
                    ),
            )
            .child(if rows.is_empty() {
                div()
                    .flex_1()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_xs()
                    .text_color(muted)
                    .child(tr!("ws.timeline_empty"))
                    .into_any_element()
            } else {
                div()
                    .id("gql-sub-scroll")
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&self.gql_sub.scroll)
                    .children(rows)
                    .child(Scrollbar::vertical(&self.gql_sub.scroll))
                    .into_any_element()
            })
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use getcat_core::model::{Environment, Variable};

    fn secret(key: &str, value: &str) -> Variable {
        let mut v = Variable::new(key, value);
        v.secret = true;
        v
    }

    /// 短 secret 是长 secret 的前缀时，必须先换长的，否则长值被切掉一角、
    /// 残留的后半截（这里是 "XYZ"）会露在外面。
    #[test]
    fn secret_values_sort_longer_first_so_substrings_dont_leak() {
        let mut sets = VariableSets::default();
        sets.globals.push(secret("short", "abc"));
        let mut env = Environment::new("dev");
        env.variables.push(secret("long", "abcXYZ"));
        sets.active_environment = Some(env.id);
        sets.environments.push(env);

        let values = secret_values(&sets);
        assert_eq!(values, vec!["abcXYZ".to_string(), "abc".to_string()]);
        assert_eq!(
            mask_with("got abcXYZ and abc", &values),
            "got •••••• and ••••••"
        );
    }

    /// 环境作用域与分类作用域的 secret 都要认得到、都能掩码。
    #[test]
    fn secret_values_cover_environment_and_group_scopes() {
        let mut sets = VariableSets::default();
        let mut env = Environment::new("dev");
        env.variables.push(secret("env_token", "ENVSECRET"));
        sets.active_environment = Some(env.id);
        sets.environments.push(env);
        sets.folders
            .insert(Ulid::generate(), vec![secret("grp_token", "GRPSECRET")]);

        let values = secret_values(&sets);
        assert!(values.contains(&"ENVSECRET".to_string()));
        assert!(values.contains(&"GRPSECRET".to_string()));
        assert_eq!(
            mask_with("env=ENVSECRET grp=GRPSECRET", &values),
            "env=•••••• grp=••••••"
        );
    }

    /// 既有场景：全局 secret 被掩码，非 secret 值原样保留。
    #[test]
    fn mask_with_redacts_secret_variable_values() {
        let mut sets = VariableSets::default();
        sets.globals.push(secret("token", "T0K"));
        sets.globals.push(Variable::new("plain", "P"));
        let values = secret_values(&sets);

        assert_eq!(
            mask_with("Expected 200, got T0K", &values),
            "Expected 200, got ••••••"
        );
        // 非 secret 的值原样保留
        assert_eq!(mask_with("value is P", &values), "value is P");
    }
}
