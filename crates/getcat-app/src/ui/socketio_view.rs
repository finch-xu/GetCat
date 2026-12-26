//! Socket.IO session UI: URL bar Connect/Disconnect button, connection & listener sidebar,
//! event timeline with filter/detail viewer, and Event Emit composer.

use getcat_core::model::{SocketIoTransport, SocketIoVersion};
use gpui_kit::component::{
    ActiveTheme, Disableable, IconName, Sizable,
    button::{Button, ButtonVariants},
    checkbox::Checkbox,
    h_flex,
    input::{Editor, Input},
    menu::{DropdownMenu as _, PopupMenuItem},
    resizable::{h_resizable, resizable_panel, v_resizable},
    scroll::Scrollbar,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::i18n::tr;
use crate::state::request_tab::{RequestTab, use_detail_replace_mode};
use crate::state::settings;
use crate::state::socketio::{SocketIoDir, SocketIoPhase};
use crate::ui::result_viewer::{ResultViewerState, render_result_toolbar};
use crate::ui::section_label;

const SIDEBAR_WIDTH: f32 = 300.;

impl RequestTab {
    pub fn render_socketio_action(&self, cx: &mut Context<Self>) -> AnyElement {
        let active = self.socketio_state.phase.is_active();
        let connecting = matches!(self.socketio_state.phase, SocketIoPhase::Connecting);
        let label = if active {
            tr!("ws.disconnect")
        } else {
            tr!("ws.connect")
        };
        let btn = Button::new("sio-toggle")
            .large()
            .label(label.clone())
            .accessibility_label(label)
            .loading(connecting)
            .on_click(cx.listener(|this, _, _, cx| this.socketio_toggle(cx)));
        if active {
            btn.outline().into_any_element()
        } else {
            btn.primary().into_any_element()
        }
    }

    pub fn render_socketio_session(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        self.ensure_socketio_inputs(window, cx);
        let status = self.render_socketio_status(cx);
        let sidebar = self.render_socketio_sidebar(cx);
        let main = self.render_socketio_main(window, cx);

        v_flex()
            .size_full()
            .min_h_0()
            .child(status)
            .child(
                div().flex_1().min_h_0().child(
                    h_resizable(SharedString::from(format!("sio-session-h-{}", self.id)))
                        .child(
                            resizable_panel()
                                .size(px(SIDEBAR_WIDTH))
                                .size_range(px(220.)..px(460.))
                                .child(sidebar),
                        )
                        .child(
                            resizable_panel()
                                .flex_basis(px(0.))
                                .size_range(px(320.)..px(4000.))
                                .child(main),
                        ),
                ),
            )
            .into_any_element()
    }

    fn render_socketio_status(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let (label, color): (SharedString, Hsla) = match &self.socketio_state.phase {
            SocketIoPhase::Idle => (tr!("ws.status_idle"), muted),
            SocketIoPhase::Connecting => (tr!("ws.status_connecting"), muted),
            SocketIoPhase::Connected {
                sid,
                namespace,
                transport,
            } => (
                tr!(
                    "socketio.status_connected",
                    sid = sid.clone(),
                    ns = namespace.clone(),
                    transport = transport.clone()
                ),
                theme.success,
            ),
            SocketIoPhase::Disconnected(reason) => (
                tr!("socketio.status_disconnected", reason = reason.clone()),
                theme.warning,
            ),
            SocketIoPhase::Failed(err) => {
                (tr!("ws.status_failed", error = err.clone()), theme.danger)
            }
        };
        h_flex()
            .px_3()
            .py_2()
            .gap_3()
            .items_center()
            .border_b_1()
            .border_color(theme.border)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(color)
                    .child(label),
            )
            .child(div().text_xs().text_color(muted).child(tr!(
                "socketio.events_count",
                count = self.socketio_state.items.len().to_string()
            )))
            .into_any_element()
    }

    fn render_socketio_sidebar(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let tab = cx.entity().downgrade();
        let cur_ver = self.socketio_settings.version;
        let cur_tr = self.socketio_settings.transport;

        let listener_chips = self
            .socketio_settings
            .listeners
            .iter()
            .enumerate()
            .map(|(ix, name)| {
                let n = name.clone();
                h_flex()
                    .id(("sio-listener", ix))
                    .gap_1()
                    .items_center()
                    .px_2()
                    .py_0p5()
                    .rounded(px(6.))
                    .bg(theme.secondary)
                    .text_xs()
                    .child(n)
                    .child(
                        Button::new(("sio-listener-rm", ix))
                            .ghost()
                            .xsmall()
                            .icon(IconName::Close)
                            .accessibility_label(tr!("common.delete"))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.socketio_remove_listener(ix, cx)
                            })),
                    )
                    .into_any_element()
            })
            .collect::<Vec<_>>();

        let template_rows = self
            .socketio_settings
            .templates
            .iter()
            .enumerate()
            .map(|(ix, t)| {
                let name: SharedString = t.name.clone().into();
                h_flex()
                    .id(("sio-tpl", ix))
                    .gap_1()
                    .items_center()
                    .child(
                        Button::new(("sio-tpl-use", ix))
                            .ghost()
                            .small()
                            .flex_1()
                            .justify_start()
                            .label(name)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.socketio_apply_template(ix, window, cx)
                            })),
                    )
                    .child(
                        Button::new(("sio-tpl-del", ix))
                            .ghost()
                            .xsmall()
                            .icon(IconName::Close)
                            .accessibility_label(tr!("common.delete"))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.socketio_delete_template(ix, cx)
                            })),
                    )
                    .into_any_element()
            })
            .collect::<Vec<_>>();

        let ver_tab = tab.clone();
        let tr_tab = tab;

        v_flex()
            .id("sio-sidebar")
            .size_full()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(&self.socketio_state.sidebar_scroll)
            .p_3()
            .gap_3()
            .child(section_label(tr!("socketio.settings_title"), cx))
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        Button::new("sio-version")
                            .outline()
                            .small()
                            .flex_1()
                            .dropdown_caret(true)
                            .label(cur_ver.label())
                            .accessibility_label(tr!("socketio.version_aria"))
                            .dropdown_menu(move |mut menu, _, _| {
                                for v in SocketIoVersion::ALL {
                                    let weak = ver_tab.clone();
                                    menu = menu.item(
                                        PopupMenuItem::new(v.label())
                                            .checked(cur_ver == v)
                                            .on_click(move |_, _, cx| {
                                                if let Some(t) = weak.upgrade() {
                                                    t.update(cx, |tab, cx| {
                                                        tab.socketio_set_version(v, cx)
                                                    });
                                                }
                                            }),
                                    );
                                }
                                menu
                            }),
                    )
                    .child(
                        Button::new("sio-transport")
                            .outline()
                            .small()
                            .flex_1()
                            .dropdown_caret(true)
                            .label(cur_tr.label())
                            .accessibility_label(tr!("socketio.transport_aria"))
                            .dropdown_menu(move |mut menu, _, _| {
                                for tr_opt in SocketIoTransport::ALL {
                                    let weak = tr_tab.clone();
                                    menu = menu.item(
                                        PopupMenuItem::new(tr_opt.label())
                                            .checked(cur_tr == tr_opt)
                                            .on_click(move |_, _, cx| {
                                                if let Some(t) = weak.upgrade() {
                                                    t.update(cx, |tab, cx| {
                                                        tab.socketio_set_transport(tr_opt, cx)
                                                    });
                                                }
                                            }),
                                    );
                                }
                                menu
                            }),
                    ),
            )
            .when_some(self.socketio_state.path_input.as_ref(), |v, inp| {
                v.child(
                    v_flex()
                        .gap_1()
                        .child(
                            div()
                                .text_xs()
                                .text_color(muted)
                                .child(tr!("socketio.path")),
                        )
                        .child(Input::new(inp).small().aria_label(tr!("socketio.path"))),
                )
            })
            .when_some(self.socketio_state.namespace_input.as_ref(), |v, inp| {
                v.child(
                    v_flex()
                        .gap_1()
                        .child(
                            div()
                                .text_xs()
                                .text_color(muted)
                                .child(tr!("socketio.namespace")),
                        )
                        .child(
                            Input::new(inp)
                                .small()
                                .aria_label(tr!("socketio.namespace")),
                        ),
                )
            })
            .when_some(self.socketio_state.auth_editor.as_ref(), |v, ed| {
                v.child(
                    v_flex()
                        .gap_1()
                        .child(
                            div()
                                .text_xs()
                                .text_color(muted)
                                .child(tr!("socketio.handshake_auth")),
                        )
                        .child(
                            div()
                                .h(px(76.))
                                .rounded(theme.radius)
                                .border_1()
                                .border_color(theme.border)
                                .overflow_hidden()
                                .child(
                                    Editor::new(ed)
                                        .aria_label(tr!("socketio.handshake_auth"))
                                        .font_family(theme.mono_font_family.clone())
                                        .text_size(theme.mono_font_size)
                                        .size_full(),
                                ),
                        ),
                )
            })
            .child(div().h(px(1.)).bg(theme.border))
            .child(section_label(tr!("socketio.listeners_title"), cx))
            .when_some(self.socketio_state.listener_input.as_ref(), |v, inp| {
                v.child(
                    h_flex()
                        .gap_1()
                        .child(
                            div().flex_1().child(
                                Input::new(inp)
                                    .small()
                                    .aria_label(tr!("socketio.listener_aria")),
                            ),
                        )
                        .child(
                            Button::new("sio-add-listener")
                                .outline()
                                .small()
                                .label(tr!("common.add"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.socketio_add_listener(window, cx)
                                })),
                        ),
                )
            })
            .when(!listener_chips.is_empty(), |v| {
                v.child(h_flex().gap_1().flex_wrap().children(listener_chips))
            })
            .child(div().h(px(1.)).bg(theme.border))
            .child(section_label(tr!("ws.templates"), cx))
            .children(template_rows)
            .into_any_element()
    }

    fn render_socketio_main(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        if self.socketio_state.detail_viewer.is_none() {
            self.socketio_state.detail_viewer = Some(ResultViewerState::new(window, cx));
        }
        if !self.socketio_state.detail_synced
            && let (Some(viewer), Some(prep)) = (
                &mut self.socketio_state.detail_viewer,
                &self.socketio_state.detail_prepared,
            )
        {
            let wrap = settings::current(cx).wrap_response_body;
            viewer.sync(Some(prep), wrap, window, cx);
            self.socketio_state.detail_synced = true;
        }
        let needle = self
            .socketio_state
            .filter_input
            .as_ref()
            .map(|i| i.read(cx).value().to_string())
            .unwrap_or_default();
        let visible = self
            .socketio_state
            .visible_indices(&needle, &self.socketio_settings.listeners);
        let selected = self.socketio_state.selected;
        let can_emit = self.socketio_state.can_emit();
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let selection = theme.list_active;

        let toolbar = h_flex()
            .px_3()
            .py_2()
            .gap_2()
            .items_center()
            .border_b_1()
            .border_color(theme.border)
            .when_some(self.socketio_state.filter_input.as_ref(), |h, inp| {
                h.child(
                    div().flex_1().child(
                        Input::new(inp)
                            .small()
                            .cleanable(true)
                            .aria_label(tr!("socketio.filter_aria")),
                    ),
                )
            })
            .children(super::omitted_history(self.socketio_state.omitted(), cx))
            .child(
                Button::new("sio-clear")
                    .ghost()
                    .small()
                    .label(tr!("common.clear"))
                    .disabled(
                        self.socketio_state.items.is_empty() && self.socketio_state.omitted() == 0,
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.socketio_state.clear_messages();
                        cx.notify();
                    })),
            );

        let entity = cx.entity();
        let rows = visible
            .iter()
            .filter_map(|&ix| {
                let item = self.socketio_state.items.get(ix)?;
                let (arrow, color) = match item.dir {
                    SocketIoDir::Sent => ("↑", theme.link),
                    SocketIoDir::Received => ("↓", theme.success),
                    SocketIoDir::Ack => ("✓", theme.info),
                    SocketIoDir::System => ("•", muted),
                };
                let ent = entity.clone();
                let preview_line: String = item
                    .args_json
                    .chars()
                    .map(|c| if c.is_control() { ' ' } else { c })
                    .take(240)
                    .collect();
                Some(
                    h_flex()
                        .id(("sio-row", ix))
                        .px_3()
                        .py_1()
                        .gap_2()
                        .items_center()
                        .cursor_pointer()
                        .when(selected == Some(ix), |h| h.bg(selection))
                        .on_click(move |_, _, cx| {
                            ent.update(cx, |tab, cx| tab.socketio_select(ix, cx));
                        })
                        .child(div().w(px(14.)).text_color(color).child(arrow))
                        .child(div().w(px(58.)).text_xs().text_color(muted).child(format!(
                            "{}.{:03}s",
                            item.at_ms / 1000,
                            item.at_ms % 1000
                        )))
                        .child(
                            div()
                                .px_1p5()
                                .py_0p5()
                                .rounded(px(4.))
                                .bg(theme.secondary)
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .child(item.event.clone()),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .font_family(theme.mono_font_family.clone())
                                .text_xs()
                                .child(preview_line),
                        )
                        .into_any_element(),
                )
            })
            .collect::<Vec<_>>();

        let timeline_body = if rows.is_empty() {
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
                .id("sio-timeline-scroll")
                .relative()
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .track_scroll(&self.socketio_state.timeline_scroll)
                .children(rows)
                .child(Scrollbar::vertical(&self.socketio_state.timeline_scroll))
                .into_any_element()
        };

        let replace_list_mode = use_detail_replace_mode(self.socketio_state.timeline_height.get());
        let height_cell = self.socketio_state.timeline_height.clone();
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

        let timeline_section = if let (true, Some(viewer), Some(prep)) = (
            self.socketio_state.detail_open,
            &self.socketio_state.detail_viewer,
            &self.socketio_state.detail_prepared,
        ) {
            let wrap = settings::current(cx).wrap_response_body;
            let tab_mode = cx.entity().downgrade();
            let tab_find = cx.entity().downgrade();
            let tab_wrap = cx.entity().downgrade();
            let leading = replace_list_mode.then(|| {
                Button::new("sio-detail-back")
                    .outline()
                    .xsmall()
                    .icon(IconName::ArrowLeft)
                    .label(tr!("ws.back_to_messages"))
                    .accessibility_label(tr!("ws.back_to_messages"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.socketio_state.detail_open = false;
                        cx.notify();
                    }))
                    .into_any_element()
            });
            let close_btn = Button::new("sio-detail-close")
                .ghost()
                .xsmall()
                .icon(IconName::Close)
                .accessibility_label(tr!("common.close"))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.socketio_state.selected = None;
                    this.socketio_state.detail_prepared = None;
                    this.socketio_state.detail_open = false;
                    cx.notify();
                }))
                .into_any_element();
            let detail_panel = v_flex()
                .debug_selector(|| "sio-detail-panel".into())
                .size_full()
                .min_h_0()
                .child(render_result_toolbar(
                    "sio-detail",
                    Some(prep),
                    self.socketio_state.detail_mode,
                    wrap,
                    leading,
                    Some(close_btn),
                    move |mode, _, cx| {
                        if let Some(t) = tab_mode.upgrade() {
                            t.update(cx, |tab, cx| {
                                tab.socketio_state.detail_mode = mode;
                                tab.socketio_state.detail_synced = false;
                                cx.notify();
                            });
                        }
                    },
                    move |window, cx| {
                        if let Some(t) = tab_find.upgrade() {
                            t.update(cx, |tab, cx| {
                                let is_json = tab
                                    .socketio_state
                                    .detail_prepared
                                    .as_ref()
                                    .is_some_and(|p| {
                                        p.format == crate::ui::result_viewer::ResultFormat::Json
                                    });
                                if let Some(v) = &tab.socketio_state.detail_viewer {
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
                .child(div().flex_1().min_h_0().child(viewer.render_body(
                    "sio-detail",
                    prep,
                    tr!("ws.detail_aria"),
                    cx,
                )));
            if replace_list_mode {
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .overflow_hidden()
                    .child(height_probe)
                    .child(detail_panel)
                    .into_any_element()
            } else {
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .overflow_hidden()
                    .child(height_probe)
                    .child(
                        v_resizable(SharedString::from(format!("sio-v-{}", self.id)))
                            .child(
                                resizable_panel()
                                    .flex_basis(px(0.))
                                    .size_range(px(120.)..px(4000.))
                                    .child(timeline_body),
                            )
                            .child(
                                resizable_panel()
                                    .size(px(170.))
                                    .size_range(px(100.)..px(500.))
                                    .child(detail_panel),
                            ),
                    )
                    .into_any_element()
            }
        } else {
            v_flex()
                .relative()
                .flex_1()
                .min_h_0()
                .overflow_hidden()
                .child(height_probe)
                .child(timeline_body)
                .into_any_element()
        };

        let composer_collapsed = self.socketio_state.composer_collapsed;
        let composer_toggle_label = if composer_collapsed {
            tr!("ws.expand_composer")
        } else {
            tr!("ws.collapse_composer")
        };
        let composer = v_flex()
            .flex_none()
            .when(composer_collapsed, |v| v.px_3().py_1p5())
            .when(!composer_collapsed, |v| v.p_3().gap_2())
            .border_t_1()
            .border_color(theme.border)
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(
                        Button::new("sio-composer-toggle")
                            .ghost()
                            .xsmall()
                            .icon(if composer_collapsed {
                                IconName::ChevronUp
                            } else {
                                IconName::ChevronDown
                            })
                            .accessibility_label(composer_toggle_label.clone())
                            .tooltip(composer_toggle_label)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.socketio_state.composer_collapsed =
                                    !this.socketio_state.composer_collapsed;
                                cx.notify();
                            })),
                    )
                    .when_some(self.socketio_state.event_input.as_ref(), |h, inp| {
                        h.child(
                            div().flex_1().child(
                                Input::new(inp)
                                    .small()
                                    .aria_label(tr!("socketio.event_aria")),
                            ),
                        )
                    })
                    .child(
                        Checkbox::new("sio-ack")
                            .checked(self.socketio_state.expect_ack)
                            .label(tr!("socketio.expect_ack"))
                            .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                this.socketio_state.expect_ack = *checked;
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("sio-save-tpl")
                            .outline()
                            .small()
                            .label(tr!("ws.save_template"))
                            .on_click(
                                cx.listener(|this, _, _, cx| this.socketio_save_template(cx)),
                            ),
                    )
                    .child(
                        Button::new("sio-emit")
                            .primary()
                            .small()
                            .label(tr!("socketio.emit"))
                            .disabled(!can_emit)
                            .on_click(
                                cx.listener(|this, _, window, cx| this.socketio_emit(window, cx)),
                            ),
                    ),
            )
            .when(!composer_collapsed, |v| {
                v.when_some(self.socketio_state.payload_editor.as_ref(), |v, ed| {
                    v.child(
                        div()
                            .h(px(84.))
                            .rounded(theme.radius)
                            .border_1()
                            .border_color(theme.border)
                            .overflow_hidden()
                            .child(
                                Editor::new(ed)
                                    .aria_label(tr!("socketio.payload_aria"))
                                    .font_family(theme.mono_font_family.clone())
                                    .text_size(theme.mono_font_size)
                                    .size_full(),
                            ),
                    )
                })
            });

        v_flex()
            .size_full()
            .min_h_0()
            .overflow_hidden()
            .child(toolbar)
            .child(timeline_section)
            .child(composer)
            .into_any_element()
    }
}
