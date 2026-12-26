//! MQTT session UI: URL bar Connect/Disconnect button, broker & subscriptions sidebar,
//! message timeline with filter/detail viewer, and Publish composer.

use getcat_core::model::{MqttQos, MqttVersion};
use getcat_core::mqtt::MqttDir;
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
use crate::state::mqtt::MqttPhase;
use crate::state::request_tab::{RequestTab, use_detail_replace_mode};
use crate::state::settings;
use crate::ui::result_viewer::{ResultViewerState, render_result_toolbar};
use crate::ui::section_label;

const SIDEBAR_WIDTH: f32 = 310.;

impl RequestTab {
    pub fn render_mqtt_action(&self, cx: &mut Context<Self>) -> AnyElement {
        let active = self.mqtt_state.phase.is_active();
        let connecting = matches!(self.mqtt_state.phase, MqttPhase::Connecting);
        let label = if active {
            tr!("ws.disconnect")
        } else {
            tr!("ws.connect")
        };
        let btn = Button::new("mqtt-toggle")
            .large()
            .label(label.clone())
            .accessibility_label(label)
            .loading(connecting)
            .on_click(cx.listener(|this, _, _, cx| this.mqtt_toggle(cx)));
        if active {
            btn.outline().into_any_element()
        } else {
            btn.primary().into_any_element()
        }
    }

    pub fn render_mqtt_session(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        self.ensure_mqtt_inputs(window, cx);
        let status = self.render_mqtt_status(cx);
        let sidebar = self.render_mqtt_sidebar(cx);
        let main = self.render_mqtt_main(window, cx);

        v_flex()
            .size_full()
            .min_h_0()
            .child(status)
            .child(
                div().flex_1().min_h_0().child(
                    h_resizable(SharedString::from(format!("mqtt-session-h-{}", self.id)))
                        .child(
                            resizable_panel()
                                .size(px(SIDEBAR_WIDTH))
                                .size_range(px(230.)..px(480.))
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

    fn render_mqtt_status(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let (label, color): (SharedString, Hsla) = match &self.mqtt_state.phase {
            MqttPhase::Idle => (tr!("ws.status_idle"), muted),
            MqttPhase::Connecting => (tr!("ws.status_connecting"), muted),
            MqttPhase::Connected { session_present } => (
                tr!(
                    "mqtt.status_connected",
                    version = self.mqtt_settings.version.label(),
                    session = if *session_present { "resumed" } else { "clean" }
                ),
                theme.success,
            ),
            MqttPhase::Disconnected(reason) => (
                tr!("socketio.status_disconnected", reason = reason.clone()),
                theme.warning,
            ),
            MqttPhase::Failed(err) => (tr!("ws.status_failed", error = err.clone()), theme.danger),
        };
        let (pub_count, recv_count) = self.mqtt_stats();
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
                "mqtt.stats_line",
                published = pub_count.to_string(),
                received = recv_count.to_string()
            )))
            .into_any_element()
    }

    fn render_mqtt_sidebar(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let tab = cx.entity().downgrade();
        let cur_ver = self.mqtt_settings.version;
        let cur_sub_qos = self.mqtt_state.sub_qos;

        let sub_rows = self
            .mqtt_settings
            .subscriptions
            .iter()
            .enumerate()
            .map(|(ix, sub)| {
                let label = format!("{} ({})", sub.topic, sub.qos.label());
                h_flex()
                    .id(("mqtt-sub", ix))
                    .gap_1()
                    .items_center()
                    .px_2()
                    .py_0p5()
                    .rounded(px(6.))
                    .bg(theme.secondary)
                    .text_xs()
                    .child(div().flex_1().min_w_0().truncate().child(label))
                    .child(
                        Button::new(("mqtt-sub-rm", ix))
                            .ghost()
                            .xsmall()
                            .icon(IconName::Close)
                            .accessibility_label(tr!("common.delete"))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.mqtt_remove_subscription(ix, cx)
                            })),
                    )
                    .into_any_element()
            })
            .collect::<Vec<_>>();

        let template_rows =
            self.mqtt_settings
                .templates
                .iter()
                .enumerate()
                .map(|(ix, t)| {
                    let name: SharedString = t.name.clone().into();
                    h_flex()
                        .id(("mqtt-tpl", ix))
                        .gap_1()
                        .items_center()
                        .child(
                            Button::new(("mqtt-tpl-use", ix))
                                .ghost()
                                .small()
                                .flex_1()
                                .justify_start()
                                .label(name)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.mqtt_apply_template(ix, window, cx)
                                })),
                        )
                        .child(
                            Button::new(("mqtt-tpl-del", ix))
                                .ghost()
                                .xsmall()
                                .icon(IconName::Close)
                                .accessibility_label(tr!("common.delete"))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.mqtt_delete_template(ix, cx)
                                })),
                        )
                        .into_any_element()
                })
                .collect::<Vec<_>>();

        let ver_tab = tab.clone();
        let qos_tab = tab;

        v_flex()
            .id("mqtt-sidebar")
            .size_full()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(&self.mqtt_state.sidebar_scroll)
            .p_3()
            .gap_3()
            .child(section_label(tr!("mqtt.broker_settings"), cx))
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(
                        Button::new("mqtt-version")
                            .outline()
                            .small()
                            .dropdown_caret(true)
                            .label(format!("MQTT {}", cur_ver.label()))
                            .accessibility_label(tr!("mqtt.version_aria"))
                            .dropdown_menu(move |mut menu, _, _| {
                                for v in MqttVersion::ALL {
                                    let weak = ver_tab.clone();
                                    menu = menu.item(
                                        PopupMenuItem::new(format!("MQTT {}", v.label()))
                                            .checked(cur_ver == v)
                                            .on_click(move |_, _, cx| {
                                                if let Some(t) = weak.upgrade() {
                                                    t.update(cx, |tab, cx| {
                                                        tab.mqtt_set_version(v, cx)
                                                    });
                                                }
                                            }),
                                    );
                                }
                                menu
                            }),
                    )
                    .child(
                        Checkbox::new("mqtt-clean")
                            .checked(self.mqtt_settings.clean_session)
                            .label(tr!("mqtt.clean_session"))
                            .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                this.mqtt_settings.clean_session = *checked;
                                this.mark_dirty(cx);
                            })),
                    ),
            )
            .when_some(self.mqtt_state.client_id_input.as_ref(), |v, inp| {
                v.child(
                    v_flex()
                        .gap_1()
                        .child(div().text_xs().text_color(muted).child("Client ID"))
                        .child(Input::new(inp).small().aria_label("Client ID")),
                )
            })
            .child(
                h_flex()
                    .gap_2()
                    .when_some(self.mqtt_state.username_input.as_ref(), |h, inp| {
                        h.child(
                            div()
                                .flex_1()
                                .child(Input::new(inp).small().aria_label(tr!("mqtt.username"))),
                        )
                    })
                    .when_some(self.mqtt_state.password_input.as_ref(), |h, inp| {
                        h.child(
                            div()
                                .flex_1()
                                .child(Input::new(inp).small().aria_label(tr!("mqtt.password"))),
                        )
                    }),
            )
            .when_some(self.mqtt_state.will_topic_input.as_ref(), |v, inp| {
                v.child(
                    v_flex()
                        .gap_1()
                        .child(
                            div()
                                .text_xs()
                                .text_color(muted)
                                .child(tr!("mqtt.last_will")),
                        )
                        .child(Input::new(inp).small().aria_label(tr!("mqtt.will_topic")))
                        .when_some(self.mqtt_state.will_payload_input.as_ref(), |vv, p| {
                            vv.child(Input::new(p).small().aria_label(tr!("mqtt.will_payload")))
                        }),
                )
            })
            .child(div().h(px(1.)).bg(theme.border))
            .child(section_label(tr!("mqtt.subscriptions_title"), cx))
            .when_some(self.mqtt_state.sub_topic_input.as_ref(), |v, inp| {
                v.child(
                    h_flex()
                        .gap_1()
                        .child(
                            div().flex_1().child(
                                Input::new(inp)
                                    .small()
                                    .aria_label(tr!("mqtt.sub_topic_aria")),
                            ),
                        )
                        .child(
                            Button::new("mqtt-sub-qos")
                                .outline()
                                .small()
                                .dropdown_caret(true)
                                .label(cur_sub_qos.label())
                                .dropdown_menu(move |mut menu, _, _| {
                                    for q in MqttQos::ALL {
                                        let weak = qos_tab.clone();
                                        menu = menu.item(
                                            PopupMenuItem::new(q.label())
                                                .checked(cur_sub_qos == q)
                                                .on_click(move |_, _, cx| {
                                                    if let Some(t) = weak.upgrade() {
                                                        t.update(cx, |tab, cx| {
                                                            tab.mqtt_state.sub_qos = q;
                                                            cx.notify();
                                                        });
                                                    }
                                                }),
                                        );
                                    }
                                    menu
                                }),
                        )
                        .child(
                            Button::new("mqtt-add-sub")
                                .outline()
                                .small()
                                .label(tr!("mqtt.subscribe"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.mqtt_add_subscription(window, cx)
                                })),
                        ),
                )
            })
            .when(!sub_rows.is_empty(), |v| {
                v.child(v_flex().gap_1().children(sub_rows))
            })
            .child(div().h(px(1.)).bg(theme.border))
            .child(section_label(tr!("ws.templates"), cx))
            .children(template_rows)
            .into_any_element()
    }

    fn render_mqtt_main(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        if self.mqtt_state.detail_viewer.is_none() {
            self.mqtt_state.detail_viewer = Some(ResultViewerState::new(window, cx));
        }
        if !self.mqtt_state.detail_synced
            && let (Some(viewer), Some(prep)) = (
                &mut self.mqtt_state.detail_viewer,
                &self.mqtt_state.detail_prepared,
            )
        {
            let wrap = settings::current(cx).wrap_response_body;
            viewer.sync(Some(prep), wrap, window, cx);
            self.mqtt_state.detail_synced = true;
        }
        let needle = self
            .mqtt_state
            .filter_input
            .as_ref()
            .map(|i| i.read(cx).value().to_string())
            .unwrap_or_default();
        let visible = self.mqtt_state.visible_indices(&needle);
        let selected = self.mqtt_state.selected;
        let can_pub = self.mqtt_state.can_publish();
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
            .when_some(self.mqtt_state.filter_input.as_ref(), |h, inp| {
                h.child(
                    div().flex_1().child(
                        Input::new(inp)
                            .small()
                            .cleanable(true)
                            .aria_label(tr!("mqtt.filter_aria")),
                    ),
                )
            })
            .children(super::omitted_history(self.mqtt_state.omitted(), cx))
            .child(
                Button::new("mqtt-clear")
                    .ghost()
                    .small()
                    .label(tr!("common.clear"))
                    .disabled(self.mqtt_state.messages.is_empty() && self.mqtt_state.omitted() == 0)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.mqtt_state.clear_messages();
                        cx.notify();
                    })),
            );

        let entity = cx.entity();
        let rows = visible
            .iter()
            .filter_map(|&ix| {
                let msg = self.mqtt_state.messages.get(ix)?;
                let (arrow, color) = match msg.dir {
                    MqttDir::Published => ("↑", theme.link),
                    MqttDir::Received => ("↓", theme.success),
                };
                let ent = entity.clone();
                let preview_line: String = String::from_utf8_lossy(&msg.payload)
                    .chars()
                    .map(|c| if c.is_control() { ' ' } else { c })
                    .take(240)
                    .collect();
                Some(
                    h_flex()
                        .id(("mqtt-row", ix))
                        .px_3()
                        .py_1()
                        .gap_2()
                        .items_center()
                        .cursor_pointer()
                        .when(selected == Some(ix), |h| h.bg(selection))
                        .on_click(move |_, _, cx| {
                            ent.update(cx, |tab, cx| tab.mqtt_select(ix, cx));
                        })
                        .child(div().w(px(14.)).text_color(color).child(arrow))
                        .child(div().w(px(58.)).text_xs().text_color(muted).child(format!(
                            "{}.{:03}s",
                            msg.at_ms / 1000,
                            msg.at_ms % 1000
                        )))
                        .child(
                            div()
                                .px_1p5()
                                .py_0p5()
                                .rounded(px(4.))
                                .bg(theme.secondary)
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .child(msg.topic.clone()),
                        )
                        .child(div().text_xs().text_color(muted).child(msg.qos.label()))
                        .when(msg.retain, |h| {
                            h.child(div().text_xs().text_color(theme.warning).child("retain"))
                        })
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
                .id("mqtt-timeline-scroll")
                .relative()
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .track_scroll(&self.mqtt_state.timeline_scroll)
                .children(rows)
                .child(Scrollbar::vertical(&self.mqtt_state.timeline_scroll))
                .into_any_element()
        };

        let replace_list_mode = use_detail_replace_mode(self.mqtt_state.timeline_height.get());
        let height_cell = self.mqtt_state.timeline_height.clone();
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
            self.mqtt_state.detail_open,
            &self.mqtt_state.detail_viewer,
            &self.mqtt_state.detail_prepared,
        ) {
            let wrap = settings::current(cx).wrap_response_body;
            let tab_mode = cx.entity().downgrade();
            let tab_find = cx.entity().downgrade();
            let tab_wrap = cx.entity().downgrade();
            let leading = replace_list_mode.then(|| {
                Button::new("mqtt-detail-back")
                    .outline()
                    .xsmall()
                    .icon(IconName::ArrowLeft)
                    .label(tr!("ws.back_to_messages"))
                    .accessibility_label(tr!("ws.back_to_messages"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.mqtt_state.detail_open = false;
                        cx.notify();
                    }))
                    .into_any_element()
            });
            let close_btn = Button::new("mqtt-detail-close")
                .ghost()
                .xsmall()
                .icon(IconName::Close)
                .accessibility_label(tr!("common.close"))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.mqtt_state.selected = None;
                    this.mqtt_state.detail_prepared = None;
                    this.mqtt_state.detail_open = false;
                    cx.notify();
                }))
                .into_any_element();
            let detail_panel = v_flex()
                .debug_selector(|| "mqtt-detail-panel".into())
                .size_full()
                .min_h_0()
                .child(render_result_toolbar(
                    "mqtt-detail",
                    Some(prep),
                    self.mqtt_state.detail_mode,
                    wrap,
                    leading,
                    Some(close_btn),
                    move |mode, _, cx| {
                        if let Some(t) = tab_mode.upgrade() {
                            t.update(cx, |tab, cx| {
                                tab.mqtt_state.detail_mode = mode;
                                tab.mqtt_state.detail_synced = false;
                                cx.notify();
                            });
                        }
                    },
                    move |window, cx| {
                        if let Some(t) = tab_find.upgrade() {
                            t.update(cx, |tab, cx| {
                                let is_json =
                                    tab.mqtt_state.detail_prepared.as_ref().is_some_and(|p| {
                                        p.format == crate::ui::result_viewer::ResultFormat::Json
                                    });
                                if let Some(v) = &tab.mqtt_state.detail_viewer {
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
                    "mqtt-detail",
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
                        v_resizable(SharedString::from(format!("mqtt-v-{}", self.id)))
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

        let cur_pub_qos = self.mqtt_state.pub_qos;
        let pub_qos_tab = cx.entity().downgrade();
        let composer_collapsed = self.mqtt_state.composer_collapsed;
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
                        Button::new("mqtt-composer-toggle")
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
                                this.mqtt_state.composer_collapsed =
                                    !this.mqtt_state.composer_collapsed;
                                cx.notify();
                            })),
                    )
                    .when_some(self.mqtt_state.pub_topic_input.as_ref(), |h, inp| {
                        h.child(
                            div()
                                .flex_1()
                                .child(Input::new(inp).small().aria_label(tr!("mqtt.topic_aria"))),
                        )
                    })
                    .child(
                        Button::new("mqtt-pub-qos")
                            .outline()
                            .small()
                            .dropdown_caret(true)
                            .label(cur_pub_qos.label())
                            .dropdown_menu(move |mut menu, _, _| {
                                for q in MqttQos::ALL {
                                    let weak = pub_qos_tab.clone();
                                    menu = menu.item(
                                        PopupMenuItem::new(q.label())
                                            .checked(cur_pub_qos == q)
                                            .on_click(move |_, _, cx| {
                                                if let Some(t) = weak.upgrade() {
                                                    t.update(cx, |tab, cx| {
                                                        tab.mqtt_state.pub_qos = q;
                                                        cx.notify();
                                                    });
                                                }
                                            }),
                                    );
                                }
                                menu
                            }),
                    )
                    .child(
                        Checkbox::new("mqtt-retain")
                            .checked(self.mqtt_state.pub_retain)
                            .label(tr!("mqtt.retain"))
                            .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                this.mqtt_state.pub_retain = *checked;
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("mqtt-save-tpl")
                            .outline()
                            .small()
                            .label(tr!("ws.save_template"))
                            .on_click(cx.listener(|this, _, _, cx| this.mqtt_save_template(cx))),
                    )
                    .child(
                        Button::new("mqtt-publish")
                            .primary()
                            .small()
                            .label(tr!("mqtt.publish"))
                            .disabled(!can_pub)
                            .on_click(
                                cx.listener(|this, _, window, cx| this.mqtt_publish(window, cx)),
                            ),
                    ),
            )
            .when(!composer_collapsed, |v| {
                v.when_some(self.mqtt_state.pub_payload_editor.as_ref(), |v, ed| {
                    v.child(
                        div()
                            .h(px(84.))
                            .rounded(theme.radius)
                            .border_1()
                            .border_color(theme.border)
                            .overflow_hidden()
                            .child(
                                Editor::new(ed)
                                    .aria_label(tr!("mqtt.payload_aria"))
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
