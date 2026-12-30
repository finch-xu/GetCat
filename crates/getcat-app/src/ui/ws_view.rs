//! WebSocket session UI: the URL bar connect button and the single session area (handshake
//! settings, saved messages, filtered timeline and composer) that replaces the request/response
//! split.

use getcat_core::ws::{WsDir, WsKind, WsMessage};
use std::rc::Rc;

use gpui_kit::component::{
    ActiveTheme, Disableable, IconName, Sizable,
    button::{Button, ButtonVariants},
    h_flex,
    input::{Editor, Input},
    resizable::{h_resizable, resizable_panel, v_resizable},
    scroll::{Scrollbar, ScrollbarAxis},
    tab::{Tab, TabBar},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::i18n::tr;
use crate::state::request_tab::{RequestSection, RequestTab, use_detail_replace_mode};
use crate::state::settings;
use crate::state::websocket::{WsDirFilter, WsPhase};
use crate::ui::format_bytes;
use crate::ui::result_viewer::render_result_toolbar;

#[cfg_attr(not(test), allow(dead_code))]
pub(crate) const ROW_HEIGHT: f32 = 26.;

pub(crate) fn row_height(cx: &App) -> Pixels {
    px((ROW_HEIGHT * crate::theme::ui_scale(cx)).round())
}
/// Default width of the handshake / saved-messages column.
const SIDEBAR_WIDTH: f32 = 300.;
/// Max characters shown per timeline row before clipping; wide rows scroll horizontally.
const PREVIEW_CHARS: usize = 4096;
/// 详情区最多展示的字节（二进制按十六进制展示，再大就截断）
const DETAIL_MAX_BYTES: usize = 64 * 1024;

fn preview(msg: &WsMessage<bytes::Bytes>) -> SharedString {
    match msg.kind {
        WsKind::Text => {
            let mut end = msg.data.len().min(PREVIEW_CHARS * 4);
            if end < msg.data.len() {
                let min_end = end.saturating_sub(3);
                while end > min_end && (msg.data[end] & 0xC0) == 0x80 {
                    end -= 1;
                }
            }
            let text = String::from_utf8_lossy(&msg.data[..end]);
            let line: String = text
                .chars()
                .map(|c| if c.is_control() { ' ' } else { c })
                .take(PREVIEW_CHARS)
                .collect();
            line.into()
        }
        WsKind::Binary => tr!(
            "ws.binary_preview",
            size = format_bytes(msg.data.len() as u64)
        ),
    }
}

pub(crate) fn detail(msg: &WsMessage<bytes::Bytes>) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let shown = &msg.data[..msg.data.len().min(DETAIL_MAX_BYTES)];
    let mut out = match msg.kind {
        WsKind::Text => String::from_utf8_lossy(shown).into_owned(),
        WsKind::Binary => {
            let mut buf = String::with_capacity(shown.len() * 3 + 4);
            for (i, &b) in shown.iter().enumerate() {
                if i > 0 {
                    buf.push(if i % 16 == 0 { '\n' } else { ' ' });
                }
                buf.push(HEX[(b >> 4) as usize] as char);
                buf.push(HEX[(b & 0x0f) as usize] as char);
            }
            buf
        }
    };
    if msg.data.len() > DETAIL_MAX_BYTES {
        out.push_str("\n…");
    }
    out
}

fn format_at(ms: u64) -> String {
    format!("{}.{:03}s", ms / 1000, ms % 1000)
}

impl RequestTab {
    /// URL 栏右侧：连接 / 断开
    pub fn render_ws_action(&self, cx: &mut Context<Self>) -> AnyElement {
        let active = self.ws.is_active();
        let connecting = matches!(self.ws.phase, WsPhase::Connecting | WsPhase::Closing);
        let label = if active {
            tr!("ws.disconnect")
        } else {
            tr!("ws.connect")
        };
        let button = Button::new("ws-toggle")
            .large()
            .label(label.clone())
            .accessibility_label(label)
            .loading(connecting)
            .on_click(cx.listener(|this, _, _, cx| this.ws_toggle(cx)));
        if active {
            button.outline().into_any_element()
        } else {
            button.primary().into_any_element()
        }
    }

    /// The whole WebSocket session area below the URL bar: status line, handshake settings
    /// and saved messages on the left, timeline and composer on the right.
    pub fn render_ws_session(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let filter_input = self.ensure_ws_filter_input(window, cx);
        let composer = self.ensure_ws_composer(window, cx);
        let visible: Rc<[usize]> = Rc::from(self.ws_visible(cx));
        let status = self.render_ws_status(cx);
        let sidebar = self.render_ws_sidebar(cx);
        let toolbar = self.render_ws_toolbar(&filter_input, visible.is_empty(), cx);
        let timeline = self.render_ws_timeline(visible, cx);
        let composer_el = self.render_ws_composer(&composer, cx);
        let header_presets_motion = crate::ui::drawer_presence(
            ElementId::from(("header-presets", cx.entity_id().as_u64())),
            self.header_presets_open && self.request_section == RequestSection::Headers,
            window,
            cx,
        );
        let header_presets = header_presets_motion
            .should_render
            .then(|| self.render_header_presets_panel(true, header_presets_motion, window, cx));
        v_flex()
            .size_full()
            .min_h_0()
            .child(status)
            .child(
                div().flex_1().min_h_0().child(
                    h_resizable(SharedString::from(format!("ws-session-h-{}", self.id)))
                        .child(
                            resizable_panel()
                                .size(px(SIDEBAR_WIDTH))
                                .size_range(px(180.)..px(460.))
                                .child(
                                    div().size_full().min_w_0().overflow_hidden().child(sidebar),
                                ),
                        )
                        .child(
                            resizable_panel()
                                .flex_basis(px(0.))
                                .size_range(px(260.)..px(4000.))
                                .child(
                                    div()
                                        .relative()
                                        .size_full()
                                        .min_w_0()
                                        .min_h_0()
                                        .overflow_hidden()
                                        .child(
                                            v_flex()
                                                .size_full()
                                                .min_w_0()
                                                .min_h_0()
                                                .overflow_hidden()
                                                .child(toolbar)
                                                .child(timeline)
                                                .child(composer_el),
                                        )
                                        // Slide the common-headers picker out to the right of the
                                        // handshake sidebar so the Headers table stays visible.
                                        .when_some(header_presets, |d, panel| d.child(panel)),
                                ),
                        ),
                ),
            )
            .into_any_element()
    }

    fn render_ws_status(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let (status, status_color): (SharedString, Hsla) = match &self.ws.phase {
            WsPhase::Idle => (tr!("ws.status_idle"), muted),
            WsPhase::Connecting => (tr!("ws.status_connecting"), muted),
            WsPhase::Open { status } => (
                tr!("ws.status_open", status = status.to_string()),
                theme.success,
            ),
            WsPhase::Closing => (tr!("ws.status_closing"), muted),
            WsPhase::Closed { code, reason } => {
                let code = code.map(|c| c.to_string()).unwrap_or_else(|| "—".into());
                (
                    tr!("ws.status_closed", code = code, reason = reason.clone()),
                    theme.warning,
                )
            }
            WsPhase::Failed(e) => (tr!("ws.status_failed", error = e.clone()), theme.danger),
        };
        let stats = self.ws.stats();
        h_flex()
            .px_3()
            .py_2()
            .gap_4()
            .items_center()
            .border_b_1()
            .border_color(theme.border)
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(status_color)
                    .child(status),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_xs()
                    .text_color(muted)
                    .child(tr!(
                        "ws.stats_line",
                        sent = stats.sent.to_string(),
                        sent_bytes = format_bytes(stats.sent_bytes),
                        received = stats.received.to_string(),
                        received_bytes = format_bytes(stats.received_bytes)
                    )),
            )
            .into_any_element()
    }

    /// Left column: handshake headers / params / auth, then the saved messages.
    fn render_ws_sidebar(&self, cx: &mut Context<Self>) -> AnyElement {
        const SECTIONS: [RequestSection; 3] = [
            RequestSection::Headers,
            RequestSection::Params,
            RequestSection::Auth,
        ];
        let section = if SECTIONS.contains(&self.request_section) {
            self.request_section
        } else {
            RequestSection::Headers
        };
        let selected = SECTIONS.iter().position(|s| *s == section).unwrap_or(0);
        let muted = cx.theme().muted_foreground;
        let templates = self
            .ws_templates
            .iter()
            .enumerate()
            .map(|(ix, t)| {
                let name: SharedString = t.name.clone().into();
                h_flex()
                    .id(("ws-template", ix))
                    .gap_1()
                    .items_center()
                    .child(
                        Button::new(("ws-template-use", ix))
                            .ghost()
                            .small()
                            .flex_1()
                            .justify_start()
                            .label(name.clone())
                            .accessibility_label(tr!("ws.template_use_aria", name = name.clone()))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.ws_apply_template(ix, window, cx)
                            })),
                    )
                    .child(
                        Button::new(("ws-template-delete", ix))
                            .ghost()
                            .xsmall()
                            .icon(IconName::Close)
                            .accessibility_label(tr!("ws.template_delete_aria", name = name))
                            .on_click(
                                cx.listener(move |this, _, _, cx| this.ws_delete_template(ix, cx)),
                            ),
                    )
            })
            .collect::<Vec<_>>();
        let basic = self.render_basic_section(section, cx);
        v_flex()
            .size_full()
            .min_h_0()
            .child(
                TabBar::new("ws-handshake-sections")
                    .underline()
                    .small()
                    .px_3()
                    .selected_index(selected)
                    .on_click(cx.listener(|this, ix: &usize, _, cx| {
                        this.request_section = SECTIONS[*ix];
                        if this.request_section != RequestSection::Headers {
                            this.header_presets_open = false;
                        }
                        cx.notify();
                    }))
                    .child(Tab::new().label(tr!("ws.handshake_headers")))
                    .child(Tab::new().label(tr!("ws.handshake_params")))
                    .child(Tab::new().label(tr!("request.section_auth"))),
            )
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .child(
                        v_flex()
                            .id("ws-handshake")
                            .size_full()
                            .p_3()
                            .gap_3()
                            .overflow_y_scroll()
                            .track_scroll(&self.ws_handshake_scroll)
                            .child(basic)
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(muted)
                                    .child(tr!("ws.handshake_hint")),
                            )
                            .child(
                                v_flex()
                                    .gap_1()
                                    .pt_2()
                                    .border_t_1()
                                    .border_color(cx.theme().border)
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(muted)
                                            .child(tr!("ws.templates")),
                                    )
                                    .when(self.ws_templates.is_empty(), |v| {
                                        v.child(
                                            div()
                                                .text_xs()
                                                .text_color(muted)
                                                .child(tr!("ws.templates_empty")),
                                        )
                                    })
                                    .children(templates),
                            ),
                    )
                    .child(Scrollbar::vertical(&self.ws_handshake_scroll)),
            )
            .into_any_element()
    }

    /// Direction filter, search box and clear button above the timeline.
    fn render_ws_toolbar(
        &self,
        filter_input: &Entity<gpui_kit::component::input::InputState>,
        visible_empty: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let filter = self.ws.dir_filter;
        let count = self.ws.messages.len();
        h_flex()
            .px_3()
            .py_2()
            .gap_2()
            .items_center()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                TabBar::new("ws-dir-filter")
                    .segmented()
                    .xsmall()
                    .selected_index(
                        WsDirFilter::ALL
                            .iter()
                            .position(|f| *f == filter)
                            .unwrap_or(0),
                    )
                    .on_click(cx.listener(|this, ix: &usize, _, cx| {
                        this.set_ws_dir_filter(WsDirFilter::ALL[*ix], cx)
                    }))
                    .child(tr!("ws.filter_all"))
                    .child(tr!("ws.filter_sent"))
                    .child(tr!("ws.filter_received")),
            )
            .child(
                div().flex_1().min_w_0().child(
                    Input::new(filter_input)
                        .small()
                        .cleanable(true)
                        .aria_label(tr!("ws.filter_aria")),
                ),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(tr!(
                        "ws.message_count",
                        count = (count.saturating_add(self.ws.omitted())).to_string()
                    )),
            )
            .children(super::omitted_history(self.ws.omitted(), cx))
            .child(
                Button::new("ws-scroll-bottom")
                    .ghost()
                    .xsmall()
                    .icon(IconName::ArrowDown)
                    .accessibility_label(tr!("ws.scroll_to_bottom"))
                    .tooltip(tr!("ws.scroll_to_bottom"))
                    .disabled(visible_empty)
                    .on_click(cx.listener(|this, _, _, cx| this.ws_scroll_to_bottom(cx))),
            )
            .child(
                Button::new("ws-clear")
                    .ghost()
                    .xsmall()
                    .label(tr!("ws.clear"))
                    .accessibility_label(tr!("ws.clear"))
                    .disabled(count == 0 && self.ws.omitted() == 0)
                    .on_click(cx.listener(|this, _, _, cx| this.ws_clear_messages(cx))),
            )
            .into_any_element()
    }

    /// Composer docked under the timeline; collapsible while preserving any unsent draft.
    fn render_ws_composer(
        &self,
        composer: &Entity<gpui_kit::component::input::EditorState>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let can_send = self.ws.can_send();
        let collapsed = self.ws_composer_collapsed;
        let toggle_label = if collapsed {
            tr!("ws.expand_composer")
        } else {
            tr!("ws.collapse_composer")
        };
        v_flex()
            .flex_none()
            .when(collapsed, |v| v.px_3().py_1p5())
            .when(!collapsed, |v| v.p_3().gap_2())
            .border_t_1()
            .border_color(cx.theme().border)
            .when(!collapsed, |v| {
                v.child(
                    div()
                        .h(px(110.))
                        .min_w_0()
                        .rounded(cx.theme().radius)
                        .border_1()
                        .border_color(cx.theme().border)
                        .overflow_hidden()
                        .child(
                            Editor::new(composer)
                                .bordered(false)
                                .aria_label(tr!("ws.composer_aria"))
                                .font_family(cx.theme().mono_font_family.clone())
                                .text_size(cx.theme().mono_font_size)
                                .size_full(),
                        ),
                )
                .when(self.ws_composer_invalid_json, |v| {
                    v.child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().warning)
                            .child(tr!("request.hint_invalid_json")),
                    )
                })
            })
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(
                        Button::new("ws-composer-toggle")
                            .ghost()
                            .xsmall()
                            .icon(if collapsed {
                                IconName::ChevronUp
                            } else {
                                IconName::ChevronDown
                            })
                            .accessibility_label(toggle_label.clone())
                            .tooltip(toggle_label)
                            .on_click(
                                cx.listener(|this, _, _, cx| this.ws_toggle_composer_collapsed(cx)),
                            ),
                    )
                    .when(!collapsed, |h| {
                        h.child(
                            Button::new("ws-save-template")
                                .outline()
                                .small()
                                .label(tr!("ws.save_template"))
                                .accessibility_label(tr!("ws.save_template"))
                                .on_click(cx.listener(|this, _, _, cx| this.ws_save_template(cx))),
                        )
                        .child(
                            Button::new("ws-format-json")
                                .outline()
                                .small()
                                .label(tr!("request.format_json"))
                                .accessibility_label(tr!("request.format_json"))
                                .tooltip(tr!("ws.format_json_tooltip"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.ws_format_composer(window, cx)
                                })),
                        )
                    })
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .text_color(muted)
                            .child(if collapsed {
                                tr!("ws.composer_collapsed_hint")
                            } else {
                                tr!("ws.hint")
                            }),
                    )
                    .child(
                        Button::new("ws-send")
                            .primary()
                            .small()
                            .label(tr!("ws.send"))
                            .accessibility_label(tr!("ws.send"))
                            .disabled(!can_send)
                            .on_click(cx.listener(|this, _, window, cx| this.ws_send(window, cx))),
                    ),
            )
            .into_any_element()
    }

    /// Message timeline (after filters) plus the full text of the selected message.
    fn render_ws_timeline(&self, visible: Rc<[usize]>, cx: &mut Context<Self>) -> AnyElement {
        let empty_state =
            (self.ws.messages.is_empty() && !self.ws.is_active()).then(|| self.render_ws_empty(cx));
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let selected = self.ws.selected;
        let entity = cx.entity();
        let sent_color = theme.link;
        let recv_color = theme.success;
        let selection = theme.selection;
        let longest = visible
            .iter()
            .enumerate()
            .max_by_key(|(_, ix)| {
                self.ws
                    .messages
                    .get(**ix)
                    .map_or(0, |m| m.data.len().min(PREVIEW_CHARS * 4))
            })
            .map(|(row, _)| row);
        let rows = visible.clone();
        let row_h = row_height(cx);
        let list = uniform_list("ws-timeline", visible.len(), move |range, _window, cx| {
            let tab = entity.read(cx);
            range
                .filter_map(|row| {
                    let ix = *rows.get(row)?;
                    let msg = tab.ws.messages.get(ix)?;
                    let (arrow, color, dir_label) = match msg.dir {
                        WsDir::Sent => ("↑", sent_color, tr!("ws.dir_sent")),
                        WsDir::Received => ("↓", recv_color, tr!("ws.dir_received")),
                    };
                    let row_entity = entity.clone();
                    Some(
                        h_flex()
                            .id(("ws-row", ix))
                            .h(row_h)
                            .pl_3()
                            .pr_5()
                            .gap_3()
                            .items_center()
                            .whitespace_nowrap()
                            .cursor_pointer()
                            .when(selected == Some(ix), |h| h.bg(selection))
                            .aria_label(dir_label)
                            .on_click(move |_, _, cx| {
                                row_entity.update(cx, |t, cx| t.ws_select(ix, cx));
                            })
                            .child(div().w(px(14.)).flex_none().text_color(color).child(arrow))
                            .child(
                                div()
                                    .w(px(64.))
                                    .flex_none()
                                    .text_color(muted)
                                    .child(format_at(msg.at_ms)),
                            )
                            .child(
                                div()
                                    .w(px(64.))
                                    .flex_none()
                                    .text_right()
                                    .text_color(muted)
                                    .child(format_bytes(msg.data.len() as u64)),
                            )
                            .child(div().flex_none().child(preview(msg))),
                    )
                })
                .collect()
        })
        // Measure horizontal width from the longest visible message so wide frames scroll smoothly,
        // and reserve room above the 16px horizontal scrollbar overlay so the latest row stays
        // fully visible.
        .with_width_from_item(longest)
        .with_horizontal_sizing_behavior(ListHorizontalSizingBehavior::Unconstrained)
        .pb_5()
        .track_scroll(&self.ws_timeline_scroll)
        .size_full();

        let selected_detail = self
            .ws_detail_open
            .then_some(selected)
            .flatten()
            .and_then(|ix| self.ws.messages.get(ix))
            .and_then(|msg| self.ws_selected_prepared().map(|prep| (msg, prep)));
        let replace_list_mode = use_detail_replace_mode(self.ws_timeline_height.get());
        let height_cell = self.ws_timeline_height.clone();
        let tab_weak = cx.entity().downgrade();
        let height_probe = canvas(
            move |bounds, window, cx| {
                let next: f32 = bounds.size.height.into();
                let prev = height_cell.get();
                height_cell.set(next);
                if use_detail_replace_mode(prev) != use_detail_replace_mode(next) {
                    let tab_weak = tab_weak.clone();
                    window.defer(cx, move |_, cx| {
                        let _ = tab_weak.update(cx, |_, cx| cx.notify());
                    });
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full();
        let body = if let Some(empty) = empty_state {
            empty
        } else if visible.is_empty() {
            div()
                .flex_1()
                .flex()
                .items_center()
                .justify_center()
                .text_sm()
                .text_color(muted)
                .child(if self.ws.messages.is_empty() {
                    tr!("ws.timeline_empty")
                } else {
                    tr!("ws.filter_no_match")
                })
                .into_any_element()
        } else {
            div()
                .id("ws-timeline-region")
                .debug_selector(|| "ws-timeline-region".into())
                .relative()
                .flex_1()
                .min_h_0()
                .min_w_0()
                .overflow_hidden()
                .font_family(theme.mono_font_family.clone())
                .text_xs()
                .child(list)
                .child(Scrollbar::new(&self.ws_timeline_scroll).axis(ScrollbarAxis::Both))
                .into_any_element()
        };
        if let Some((msg, prepared)) = selected_detail {
            let (arrow, dir_color, dir_label) = match msg.dir {
                WsDir::Sent => ("↑", sent_color, tr!("ws.dir_sent")),
                WsDir::Received => ("↓", recv_color, tr!("ws.dir_received")),
            };
            let kind_label = match msg.kind {
                WsKind::Text => tr!("ws.kind_text"),
                WsKind::Binary => tr!("ws.kind_binary"),
            };
            let leading = h_flex()
                .gap_2()
                .items_center()
                .text_xs()
                .when(replace_list_mode, |h| {
                    h.child(
                        Button::new("ws-detail-back")
                            .outline()
                            .xsmall()
                            .icon(IconName::ArrowLeft)
                            .label(tr!("ws.back_to_messages"))
                            .accessibility_label(tr!("ws.back_to_messages"))
                            .on_click(cx.listener(|this, _, _, cx| this.ws_back_to_list(cx))),
                    )
                })
                .child(
                    div()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(dir_color)
                        .child(format!("{arrow} {dir_label}")),
                )
                .child(div().text_color(muted).child(format_at(msg.at_ms)))
                .child(
                    div()
                        .text_color(muted)
                        .child(format_bytes(msg.data.len() as u64)),
                )
                .child(div().text_color(muted).child(kind_label))
                .into_any_element();
            let wrap = settings::current(cx).wrap_response_body;
            let tab_mode = cx.entity().downgrade();
            let tab_find = cx.entity().downgrade();
            let tab_wrap = cx.entity().downgrade();
            let close_btn = Button::new("ws-detail-close")
                .ghost()
                .xsmall()
                .icon(IconName::Close)
                .accessibility_label(tr!("common.close"))
                .tooltip(tr!("common.close"))
                .on_click(cx.listener(|this, _, _, cx| this.ws_clear_selection(cx)))
                .into_any_element();
            let detail_panel = v_flex()
                .debug_selector(|| "ws-detail-panel".into())
                .size_full()
                .min_h_0()
                .min_w_0()
                .child(render_result_toolbar(
                    "ws-detail",
                    Some(&prepared),
                    self.ws_detail_mode,
                    wrap,
                    Some(leading),
                    Some(close_btn),
                    move |mode, _, cx| {
                        if let Some(t) = tab_mode.upgrade() {
                            t.update(cx, |tab, cx| {
                                tab.ws_detail_mode = mode;
                                cx.notify();
                            });
                        }
                    },
                    move |window, cx| {
                        if let Some(t) = tab_find.upgrade() {
                            t.update(cx, |tab, cx| tab.ws_open_find(window, cx));
                        }
                    },
                    move |_, cx| {
                        if let Some(t) = tab_wrap.upgrade() {
                            t.update(cx, |tab, cx| tab.toggle_response_wrap(cx));
                        }
                    },
                    cx,
                ))
                .child(div().flex_1().min_h_0().min_w_0().child(
                    self.ws_detail_viewer.render_body(
                        "ws-detail",
                        &prepared,
                        tr!("ws.detail_aria"),
                        cx,
                    ),
                ));
            if replace_list_mode {
                return div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .overflow_hidden()
                    .child(height_probe)
                    .child(detail_panel)
                    .into_any_element();
            }
            return div()
                .relative()
                .flex_1()
                .min_h_0()
                .overflow_hidden()
                .child(height_probe)
                .child(
                    v_resizable(SharedString::from(format!("ws-timeline-v-{}", self.id)))
                        .child(
                            resizable_panel()
                                .flex_basis(px(0.))
                                .size_range(px(120.)..px(4000.))
                                .child(div().size_full().min_h_0().flex().flex_col().child(body)),
                        )
                        .child(
                            resizable_panel()
                                .size(px(180.))
                                .size_range(px(110.)..px(600.))
                                .child(detail_panel),
                        ),
                )
                .into_any_element();
        }
        v_flex()
            .relative()
            .flex_1()
            .min_h_0()
            .overflow_hidden()
            .child(height_probe)
            .child(body)
            .into_any_element()
    }

    /// Not connected and nothing to show yet: explain what this area is and offer to connect.
    fn render_ws_empty(&self, cx: &mut Context<Self>) -> AnyElement {
        v_flex()
            .flex_1()
            .items_center()
            .justify_center()
            .gap_2()
            .p_6()
            .child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(tr!("ws.empty_title")),
            )
            .child(
                div()
                    .max_w(px(360.))
                    .text_center()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(tr!("ws.empty_body")),
            )
            .child(
                Button::new("ws-empty-connect")
                    .primary()
                    .small()
                    .label(tr!("ws.connect"))
                    .accessibility_label(tr!("ws.connect"))
                    .on_click(cx.listener(|this, _, _, cx| this.ws_connect(cx))),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::{DETAIL_MAX_BYTES, WsDir, WsKind, WsMessage, detail, format_at, preview};

    #[test]
    fn binary_detail_is_hex_and_truncated() {
        let msg = WsMessage {
            dir: WsDir::Received,
            kind: WsKind::Binary,
            data: (0u8..20).collect(),
            at_ms: 1234,
        };
        let d = detail(&msg);
        assert!(d.starts_with("00 01 02"));
        assert_eq!(d.lines().count(), 2);
        assert_eq!(format_at(1234), "1.234s");
        let big = WsMessage {
            kind: WsKind::Text,
            data: vec![b'a'; DETAIL_MAX_BYTES + 10].into(),
            ..msg
        };
        assert!(detail(&big).ends_with('…'));
    }

    #[test]
    fn preview_flattens_control_characters() {
        let msg = WsMessage {
            dir: WsDir::Sent,
            kind: WsKind::Text,
            data: bytes::Bytes::from_static(b"a\nb\tc"),
            at_ms: 0,
        };
        assert_eq!(preview(&msg).as_ref(), "a b c");
    }
}
