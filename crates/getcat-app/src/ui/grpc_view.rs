//! gRPC session UI: URL bar Invoke/Cancel button, schema toolbar (Reflection & .proto files),
//! Service/Method selectors, Request Message/Metadata/Auth tabs, and Unary/Streaming Response pane.

use getcat_core::grpc::GrpcStatus;
use gpui_kit::component::{
    ActiveTheme, Disableable, Icon, IconName, Sizable,
    button::{Button, ButtonVariants},
    checkbox::Checkbox,
    h_flex,
    input::Editor,
    menu::{DropdownMenu as _, PopupMenuItem},
    resizable::resizable_panel,
    scroll::Scrollbar,
    tab::{Tab, TabBar},
    tag::Tag,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::i18n::tr;
use crate::state::grpc::{GrpcPhase, GrpcReqTab, GrpcRespTab, GrpcSchemaStatus, GrpcStreamDir};
use crate::state::request_tab::{RequestSection, RequestTab};
use crate::state::settings;
use crate::ui::result_viewer::{ResultViewerState, render_result_toolbar};
use crate::ui::{animated_spinner, card, card_gap_resizable, send_shortcut_label};
use getcat_core::model::SplitDirection;

impl RequestTab {
    /// URL bar action button for gRPC tabs: Invoke / Send or Cancel.
    pub fn render_grpc_action(&self, cx: &mut Context<Self>) -> AnyElement {
        if self.grpc_state.phase.is_active() {
            let indicator = if cx.reduce_motion() {
                Icon::new(IconName::Close).xsmall().into_any_element()
            } else {
                animated_spinner(cx).into_any_element()
            };
            Button::new("grpc-cancel")
                .outline()
                .large()
                .accessibility_label(tr!("url_bar.cancel"))
                .child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .child(indicator)
                        .child(div().text_sm().child(tr!("url_bar.cancel"))),
                )
                .on_click(cx.listener(|this, _, _, cx| this.grpc_cancel(cx)))
                .into_any_element()
        } else {
            let kind = self
                .grpc_state
                .active_method_kind(&self.grpc_settings.service, &self.grpc_settings.method);
            let label = if kind.is_client_streaming() || kind.is_server_streaming() {
                tr!("grpc.start_stream")
            } else {
                tr!("grpc.invoke")
            };
            Button::new("grpc-invoke")
                .primary()
                .large()
                .label(label.clone())
                .accessibility_label(label)
                .icon(IconName::Play)
                .when_some(send_shortcut_label(cx), |btn, label| {
                    btn.child(div().text_xs().opacity(0.75).child(label))
                })
                .on_click(cx.listener(|this, _, window, cx| this.grpc_primary(window, cx)))
                .into_any_element()
        }
    }

    /// Full gRPC workspace area below the URL bar: request pane + response pane.
    pub fn render_grpc_session(
        &mut self,
        split: SplitDirection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let req_pane = self.render_grpc_request_pane(window, cx);
        let resp_pane = self.render_grpc_response_pane(window, cx);
        let horizontal = split == SplitDirection::Horizontal;
        let group = match split {
            SplitDirection::Vertical => card_gap_resizable(
                SharedString::from(format!("grpc-split-v-{}", self.id)),
                Axis::Vertical,
            ),
            SplitDirection::Horizontal => card_gap_resizable(
                SharedString::from(format!("grpc-split-h-{}", self.id)),
                Axis::Horizontal,
            ),
        };
        let half = || {
            resizable_panel()
                .flex_basis(px(0.))
                .size_range(px(180.)..px(4000.))
        };
        let first_gap = |d: Div| if horizontal { d.pr_1p5() } else { d.pb_1p5() };
        let second_gap = |d: Div| if horizontal { d.pl_1p5() } else { d.pt_1p5() };

        div()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .child(
                group
                    .child(
                        half().child(first_gap(div().size_full()).child(card(cx).child(req_pane))),
                    )
                    .child(
                        half()
                            .child(second_gap(div().size_full()).child(card(cx).child(resp_pane))),
                    ),
            )
            .into_any_element()
    }

    fn render_grpc_request_pane(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let msg_editor = self.ensure_grpc_message_editor(window, cx);
        let tab_weak = cx.entity().downgrade();
        let services = self.grpc_state.services.clone();
        let cur_service = self.grpc_settings.service.clone();
        let cur_method = self.grpc_settings.method.clone();
        let method_kind = self
            .grpc_state
            .active_method_kind(&cur_service, &cur_method);
        let can_stream_send = matches!(self.grpc_state.phase, GrpcPhase::Streaming)
            && self.grpc_state.outgoing.is_some()
            && method_kind.is_client_streaming();

        let schema_label: (SharedString, bool) = match &self.grpc_state.schema_status {
            GrpcSchemaStatus::Idle => (tr!("grpc.schema_idle"), false),
            GrpcSchemaStatus::Loading => (tr!("grpc.schema_loading"), false),
            GrpcSchemaStatus::Ready { services } => (
                tr!("grpc.schema_ready", count = services.to_string()),
                false,
            ),
            GrpcSchemaStatus::Failed(e) => (e.clone(), true),
        };

        let svc_label: SharedString = if cur_service.is_empty() {
            tr!("grpc.select_service")
        } else {
            cur_service.clone().into()
        };
        let meth_label: SharedString = if cur_method.is_empty() {
            tr!("grpc.select_method")
        } else {
            cur_method.clone().into()
        };

        let methods_for_svc: Vec<String> = services
            .iter()
            .find(|s| s.full_name == cur_service)
            .map(|s| s.methods.iter().map(|m| m.name.clone()).collect())
            .unwrap_or_default();

        let svc_weak = tab_weak.clone();
        let meth_weak = tab_weak.clone();

        let secondary_bg = cx.theme().secondary;
        let proto_chips = self
            .grpc_settings
            .proto_files
            .iter()
            .enumerate()
            .map(|(ix, path)| {
                let name = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("proto")
                    .to_string();
                h_flex()
                    .id(("grpc-proto-chip", ix))
                    .gap_1()
                    .items_center()
                    .px_2()
                    .py_0p5()
                    .rounded(px(6.))
                    .bg(secondary_bg)
                    .text_xs()
                    .child(name)
                    .child(
                        Button::new(("grpc-proto-rm", ix))
                            .ghost()
                            .xsmall()
                            .icon(IconName::Close)
                            .accessibility_label(tr!("common.delete"))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.grpc_remove_proto_file(ix, cx)
                            })),
                    )
                    .into_any_element()
            })
            .collect::<Vec<_>>();

        let body = match self.grpc_state.req_tab {
            GrpcReqTab::Message => {
                let theme = cx.theme();
                v_flex()
                    .flex_1()
                    .min_h_0()
                    .gap_2()
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(
                                Button::new("grpc-sample-json")
                                    .outline()
                                    .small()
                                    .label(tr!("grpc.generate_sample"))
                                    .disabled(self.grpc_state.schema.is_none())
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.grpc_generate_sample(window, cx)
                                    })),
                            )
                            .when(can_stream_send, |h| {
                                h.child(
                                    Button::new("grpc-stream-send")
                                        .primary()
                                        .small()
                                        .label(tr!("grpc.send_message"))
                                        .on_click(
                                            cx.listener(|this, _, _, cx| this.grpc_stream_send(cx)),
                                        ),
                                )
                                .child(
                                    Button::new("grpc-half-close")
                                        .outline()
                                        .small()
                                        .label(tr!("grpc.half_close"))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.grpc_stream_half_close(cx)
                                        })),
                                )
                            }),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_h_0()
                            .rounded(theme.radius)
                            .border_1()
                            .border_color(theme.border)
                            .overflow_hidden()
                            .child(
                                Editor::new(&msg_editor)
                                    .aria_label(tr!("grpc.message_aria"))
                                    .font_family(theme.mono_font_family.clone())
                                    .text_size(theme.mono_font_size)
                                    .size_full(),
                            ),
                    )
                    .into_any_element()
            }
            GrpcReqTab::Metadata => div()
                .id("grpc-meta-scroll")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .child(self.render_basic_section(RequestSection::Headers, cx))
                .into_any_element(),
            GrpcReqTab::Auth => div()
                .id("grpc-auth-scroll")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .child(self.render_basic_section(RequestSection::Auth, cx))
                .into_any_element(),
        };
        let theme = cx.theme();
        let muted = theme.muted_foreground;

        v_flex()
            .size_full()
            .min_h_0()
            .p_3()
            .gap_2p5()
            // Schema toolbar
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .flex_wrap()
                    .child(
                        Button::new("grpc-reflect")
                            .outline()
                            .small()
                            .label(tr!("grpc.reflect"))
                            .loading(matches!(
                                self.grpc_state.schema_status,
                                GrpcSchemaStatus::Loading
                            ))
                            .on_click(cx.listener(|this, _, _, cx| this.grpc_fetch_reflection(cx))),
                    )
                    .child(
                        Button::new("grpc-add-proto")
                            .outline()
                            .small()
                            .label(tr!("grpc.add_proto"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.grpc_add_proto_files(window, cx)
                            })),
                    )
                    .child(
                        Checkbox::new("grpc-tls")
                            .checked(self.grpc_settings.use_tls)
                            .label("TLS")
                            .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                this.grpc_settings.use_tls = *checked;
                                this.mark_dirty(cx);
                            })),
                    )
                    .child(
                        Checkbox::new("grpc-gzip")
                            .checked(self.grpc_settings.compression_gzip)
                            .label("gzip")
                            .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                this.grpc_settings.compression_gzip = *checked;
                                this.mark_dirty(cx);
                            })),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .text_color(if schema_label.1 { theme.danger } else { muted })
                            .child(schema_label.0),
                    ),
            )
            .when(!proto_chips.is_empty(), |v| {
                v.child(h_flex().gap_1().flex_wrap().children(proto_chips))
            })
            // Service & Method row
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(
                        Button::new("grpc-service-picker")
                            .outline()
                            .small()
                            .flex_1()
                            .justify_between()
                            .dropdown_caret(true)
                            .label(svc_label)
                            .accessibility_label(tr!("grpc.service_aria"))
                            .disabled(services.is_empty())
                            .dropdown_menu(move |mut menu, _, _| {
                                for svc in &services {
                                    let name = svc.full_name.clone();
                                    let checked = name == cur_service;
                                    let weak = svc_weak.clone();
                                    menu = menu.item(
                                        PopupMenuItem::new(name.clone()).checked(checked).on_click(
                                            move |_, _, cx| {
                                                if let Some(t) = weak.upgrade() {
                                                    t.update(cx, |tab, cx| {
                                                        tab.grpc_select_service(name.clone(), cx)
                                                    });
                                                }
                                            },
                                        ),
                                    );
                                }
                                menu
                            }),
                    )
                    .child(
                        Button::new("grpc-method-picker")
                            .outline()
                            .small()
                            .flex_1()
                            .justify_between()
                            .dropdown_caret(true)
                            .label(meth_label)
                            .accessibility_label(tr!("grpc.method_aria"))
                            .disabled(methods_for_svc.is_empty())
                            .dropdown_menu(move |mut menu, _, _| {
                                for m in &methods_for_svc {
                                    let name = m.clone();
                                    let checked = name == cur_method;
                                    let weak = meth_weak.clone();
                                    menu = menu.item(
                                        PopupMenuItem::new(name.clone()).checked(checked).on_click(
                                            move |_, _, cx| {
                                                if let Some(t) = weak.upgrade() {
                                                    t.update(cx, |tab, cx| {
                                                        tab.grpc_select_method(name.clone(), cx)
                                                    });
                                                }
                                            },
                                        ),
                                    );
                                }
                                menu
                            }),
                    )
                    .child(Tag::secondary().small().child(method_kind.label())),
            )
            // Request sub-tabs
            .child(
                TabBar::new("grpc-req-tabs")
                    .underline()
                    .small()
                    .selected_index(
                        GrpcReqTab::ALL
                            .iter()
                            .position(|t| *t == self.grpc_state.req_tab)
                            .unwrap_or(0),
                    )
                    .on_click(cx.listener(|this, ix: &usize, _, cx| {
                        this.grpc_state.req_tab = GrpcReqTab::ALL
                            .get(*ix)
                            .copied()
                            .unwrap_or(GrpcReqTab::Message);
                        cx.notify();
                    }))
                    .child(Tab::new().label(tr!("grpc.tab_message")))
                    .child(Tab::new().label(tr!("grpc.tab_metadata")))
                    .child(Tab::new().label(tr!("request.section_auth"))),
            )
            .child(body)
            .into_any_element()
    }

    fn render_grpc_response_pane(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if !self.grpc_state.stream_items.is_empty()
            || self.grpc_state.omitted() > 0
            || matches!(self.grpc_state.phase, GrpcPhase::Streaming)
        {
            return self.render_grpc_stream_response(cx);
        }

        if let GrpcPhase::Failed(err) = &self.grpc_state.phase {
            let theme = cx.theme();
            let muted = theme.muted_foreground;
            return v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .p_6()
                .gap_2()
                .child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.danger)
                        .child(tr!("grpc.call_failed")),
                )
                .child(
                    div()
                        .max_w(px(460.))
                        .text_center()
                        .text_xs()
                        .text_color(muted)
                        .child(err.clone()),
                )
                .into_any_element();
        }

        let Some(resp) = self.grpc_state.unary.clone() else {
            let muted = cx.theme().muted_foreground;
            return v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .p_6()
                .gap_1p5()
                .child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(tr!("grpc.empty_title")),
                )
                .child(
                    div()
                        .max_w(px(360.))
                        .text_center()
                        .text_xs()
                        .text_color(muted)
                        .child(tr!("grpc.empty_body")),
                )
                .into_any_element();
        };

        // Sync lazy ResultViewerState when a new unary response is prepared.
        if self.grpc_state.response_viewer.is_none() {
            self.grpc_state.response_viewer = Some(ResultViewerState::new(window, cx));
        }
        if !self.grpc_state.response_synced
            && let (Some(viewer), Some(prep)) = (
                &mut self.grpc_state.response_viewer,
                &self.grpc_state.response_prepared,
            )
        {
            let wrap = settings::current(cx).wrap_response_body;
            viewer.sync(Some(prep), wrap, window, cx);
            self.grpc_state.response_synced = true;
        }
        let theme = cx.theme();
        let muted = theme.muted_foreground;

        let status_color = if resp.status == GrpcStatus::OK {
            theme.success
        } else {
            theme.danger
        };
        let status_label = format!("{} ({})", resp.status.name(), resp.status.0);
        let dur_label = format!("{} ms", resp.duration_ms);

        let content = match self.grpc_state.resp_tab {
            GrpcRespTab::Body => {
                let wrap = settings::current(cx).wrap_response_body;
                let tab_mode = cx.entity().downgrade();
                let tab_find = cx.entity().downgrade();
                let tab_wrap = cx.entity().downgrade();
                let prep = self.grpc_state.response_prepared.as_ref();
                let viewer_el = match (&self.grpc_state.response_viewer, prep) {
                    (Some(viewer), Some(p)) => {
                        viewer.render_body("grpc-unary-body", p, tr!("grpc.response_aria"), cx)
                    }
                    _ => div().into_any_element(),
                };
                v_flex()
                    .flex_1()
                    .min_h_0()
                    .child(render_result_toolbar(
                        "grpc-unary",
                        prep,
                        self.grpc_state.response_mode,
                        wrap,
                        None,
                        None,
                        move |mode, _, cx| {
                            if let Some(t) = tab_mode.upgrade() {
                                t.update(cx, |tab, cx| {
                                    tab.grpc_state.response_mode = mode;
                                    tab.grpc_state.response_synced = false;
                                    cx.notify();
                                });
                            }
                        },
                        move |window, cx| {
                            if let Some(t) = tab_find.upgrade() {
                                t.update(cx, |tab, cx| {
                                    let is_json = tab
                                        .grpc_state
                                        .response_prepared
                                        .as_ref()
                                        .is_some_and(|p| {
                                            p.format == crate::ui::result_viewer::ResultFormat::Json
                                        });
                                    if let Some(v) = &tab.grpc_state.response_viewer {
                                        v.open_search(is_json, false, window, cx);
                                    }
                                });
                            }
                        },
                        move |_, cx| {
                            if let Some(t) = tab_wrap.upgrade() {
                                t.update(cx, |tab, cx| tab.toggle_response_wrap(cx));
                            }
                        },
                        cx,
                    ))
                    .child(div().flex_1().min_h_0().child(viewer_el))
                    .into_any_element()
            }
            GrpcRespTab::Headers => render_kv_list(&resp.headers, cx),
            GrpcRespTab::Trailers => render_kv_list(&resp.trailers, cx),
        };

        v_flex()
            .size_full()
            .min_h_0()
            .child(
                h_flex()
                    .px_3()
                    .py_2()
                    .gap_3()
                    .items_center()
                    .border_b_1()
                    .border_color(theme.border)
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(status_color)
                            .child(status_label),
                    )
                    .child(div().text_xs().text_color(muted).child(dur_label))
                    .when(!resp.grpc_message.is_empty(), |h| {
                        h.child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_xs()
                                .text_color(muted)
                                .child(resp.grpc_message.clone()),
                        )
                    }),
            )
            .child(
                TabBar::new("grpc-resp-tabs")
                    .underline()
                    .small()
                    .px_3()
                    .selected_index(
                        GrpcRespTab::ALL
                            .iter()
                            .position(|t| *t == self.grpc_state.resp_tab)
                            .unwrap_or(0),
                    )
                    .on_click(cx.listener(|this, ix: &usize, _, cx| {
                        this.grpc_state.resp_tab = GrpcRespTab::ALL
                            .get(*ix)
                            .copied()
                            .unwrap_or(GrpcRespTab::Body);
                        cx.notify();
                    }))
                    .child(Tab::new().label(tr!("grpc.resp_body")))
                    .child(Tab::new().label(format!("Headers ({})", resp.headers.len())))
                    .child(Tab::new().label(format!("Trailers ({})", resp.trailers.len()))),
            )
            .child(content)
            .into_any_element()
    }

    fn render_grpc_stream_response(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let rows = self
            .grpc_state
            .stream_items
            .iter()
            .enumerate()
            .map(|(ix, item)| {
                let (arrow, color) = match item.dir {
                    GrpcStreamDir::Sent => ("↑", theme.link),
                    GrpcStreamDir::Received => ("↓", theme.success),
                    GrpcStreamDir::System => ("•", muted),
                };
                v_flex()
                    .id(("grpc-stream-row", ix))
                    .px_3()
                    .py_1p5()
                    .gap_0p5()
                    .border_b_1()
                    .border_color(theme.border)
                    .child(
                        h_flex()
                            .gap_2()
                            .text_xs()
                            .child(
                                div()
                                    .text_color(color)
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(arrow),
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
                            .child(item.text.to_string()),
                    )
                    .into_any_element()
            })
            .collect::<Vec<_>>();

        v_flex()
            .size_full()
            .min_h_0()
            .child(
                h_flex()
                    .px_3()
                    .py_2()
                    .justify_between()
                    .border_b_1()
                    .border_color(theme.border)
                    .child(div().text_xs().font_weight(FontWeight::SEMIBOLD).child(tr!(
                        "grpc.stream_count",
                        count = self.grpc_state.stream_items.len().to_string()
                    )))
                    .children(super::omitted_history(self.grpc_state.omitted(), cx))
                    .child(
                        Button::new("grpc-stream-clear")
                            .ghost()
                            .xsmall()
                            .label(tr!("common.clear"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.grpc_state.clear_messages();
                                cx.notify();
                            })),
                    ),
            )
            .child(
                div()
                    .id("grpc-stream-scroll")
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&self.grpc_state.stream_scroll)
                    .children(rows)
                    .child(Scrollbar::vertical(&self.grpc_state.stream_scroll)),
            )
            .into_any_element()
    }
}

fn render_kv_list(items: &[(String, String)], cx: &App) -> AnyElement {
    let theme = cx.theme();
    let muted = theme.muted_foreground;
    if items.is_empty() {
        return div()
            .p_4()
            .text_xs()
            .text_color(muted)
            .child(tr!("common.none"))
            .into_any_element();
    }
    v_flex()
        .id("grpc-kv-list")
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .p_3()
        .gap_1p5()
        .children(items.iter().enumerate().map(|(ix, (k, v))| {
            h_flex()
                .id(("grpc-kv", ix))
                .gap_3()
                .text_xs()
                .child(
                    div()
                        .w(px(180.))
                        .flex_none()
                        .font_family(theme.mono_font_family.clone())
                        .text_color(muted)
                        .child(k.clone()),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .font_family(theme.mono_font_family.clone())
                        .child(v.clone()),
                )
        }))
        .into_any_element()
}
