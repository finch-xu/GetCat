//! WebRTC session UI: URL bar Connect/Disconnect action, left configuration + ICE/DTLS sidebar,
//! and right tabbed workspace (DataChannel messages, SDP & ICE inspector, RTP/RTCP stats, Events).

use getcat_core::model::{WebRtcManualRole, WebRtcMode};
use gpui_kit::base::SelectableText;
use gpui_kit::component::{
    ActiveTheme, Disableable, IconName, Sizable as _,
    button::{Button, ButtonVariants},
    checkbox::Checkbox,
    clipboard::Clipboard,
    h_flex,
    input::{Editor, Input},
    resizable::{h_resizable, resizable_panel},
    scroll::Scrollbar,
    tab::{Tab, TabBar},
    tag::Tag,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::i18n::tr;
use crate::state::request_tab::RequestTab;
use crate::state::webrtc::{DataDir, WebRtcPhase, WebRtcSubTab};
use crate::ui::section_label;

const SIDEBAR_WIDTH: f32 = 320.;

impl RequestTab {
    pub fn render_webrtc_action(&self, cx: &mut Context<Self>) -> AnyElement {
        let active = self.webrtc_state.phase.is_active();
        let connecting = matches!(
            self.webrtc_state.phase,
            WebRtcPhase::Gathering | WebRtcPhase::Signaling | WebRtcPhase::Connecting
        );
        let label = if active {
            tr!("ws.disconnect")
        } else if self.webrtc_settings.mode == WebRtcMode::ManualSdp {
            match self.webrtc_settings.manual_role {
                WebRtcManualRole::Offerer => tr!("webrtc.create_offer"),
                WebRtcManualRole::Answerer => tr!("webrtc.start_answerer"),
            }
        } else {
            tr!("ws.connect")
        };

        let btn = Button::new("webrtc-toggle")
            .large()
            .label(label.clone())
            .accessibility_label(label)
            .loading(connecting)
            .on_click(cx.listener(|this, _, _, cx| this.webrtc_toggle(cx)));
        if active {
            btn.outline().into_any_element()
        } else {
            btn.primary().into_any_element()
        }
    }

    pub fn render_webrtc_session(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        self.ensure_webrtc_inputs(window, cx);
        let status = self.render_webrtc_status(cx);
        let sidebar = self.render_webrtc_sidebar(cx);
        let main = self.render_webrtc_main(cx);

        v_flex()
            .size_full()
            .min_h_0()
            .child(status)
            .child(
                div().flex_1().min_h_0().child(
                    h_resizable(SharedString::from(format!("webrtc-session-h-{}", self.id)))
                        .child(
                            resizable_panel()
                                .size(px(SIDEBAR_WIDTH))
                                .size_range(px(250.)..px(480.))
                                .child(sidebar),
                        )
                        .child(
                            resizable_panel()
                                .flex_basis(px(0.))
                                .size_range(px(340.)..px(4000.))
                                .child(main),
                        ),
                ),
            )
            .into_any_element()
    }

    fn render_webrtc_status(&self, cx: &App) -> AnyElement {
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let (label, color): (SharedString, Hsla) = match &self.webrtc_state.phase {
            WebRtcPhase::Idle => (tr!("ws.status_idle"), muted),
            WebRtcPhase::Gathering => (tr!("webrtc.status_gathering"), muted),
            WebRtcPhase::Signaling => (tr!("webrtc.status_signaling"), muted),
            WebRtcPhase::WaitingRemoteSdp => (tr!("webrtc.status_waiting_sdp"), theme.warning),
            WebRtcPhase::Connecting => (tr!("ws.status_connecting"), muted),
            WebRtcPhase::Connected => (tr!("webrtc.status_connected"), theme.success),
            WebRtcPhase::Disconnected(reason) => (
                tr!(
                    "socketio.status_disconnected",
                    reason = reason.clone().unwrap_or_else(|| "closed".into())
                ),
                theme.warning,
            ),
            WebRtcPhase::Failed(err) => {
                (tr!("ws.status_failed", error = err.clone()), theme.danger)
            }
        };

        let rtt_text = self
            .webrtc_state
            .stats
            .rtt_ms
            .map(|ms| format!("RTT {ms:.1} ms"))
            .unwrap_or_else(|| "RTT —".to_string());
        let ice_text = self
            .webrtc_state
            .ice_state
            .as_deref()
            .unwrap_or("ICE Idle")
            .to_string();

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
            .child(Tag::secondary().small().outline().child(ice_text))
            .child(div().text_xs().text_color(muted).child(rtt_text))
            .into_any_element()
    }

    fn render_webrtc_sidebar(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let scroll = self.webrtc_state.sidebar_scroll.clone();
        let cur_mode = self.webrtc_settings.mode;
        let cur_role = self.webrtc_settings.manual_role;

        let mode_bar = h_flex()
            .gap_1()
            .children(WebRtcMode::ALL.into_iter().map(|mode| {
                let active = cur_mode == mode;
                let btn = Button::new(("rtc-mode", mode as usize))
                    .xsmall()
                    .label(mode.label())
                    .accessibility_label(mode.label())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.set_webrtc_mode(mode, cx);
                    }));
                if active { btn.primary() } else { btn.ghost() }
            }));

        let role_bar = (cur_mode == WebRtcMode::ManualSdp).then(|| {
            h_flex()
                .gap_1()
                .children(WebRtcManualRole::ALL.into_iter().map(|role| {
                    let active = cur_role == role;
                    let btn = Button::new(("rtc-role", role as usize))
                        .xsmall()
                        .label(role.label())
                        .accessibility_label(role.label())
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.set_webrtc_manual_role(role, cx);
                        }));
                    if active { btn.primary() } else { btn.ghost() }
                }))
        });

        let ice_rows =
            v_flex()
                .gap_1()
                .children(
                    self.webrtc_settings
                        .ice_servers
                        .iter()
                        .enumerate()
                        .map(|(ix, srv)| {
                            h_flex()
                                .id(("rtc-ice", ix))
                                .gap_1()
                                .items_center()
                                .px_2()
                                .py_0p5()
                                .rounded(px(6.))
                                .bg(theme.secondary)
                                .text_xs()
                                .child(div().flex_1().min_w_0().truncate().child(srv.urls.clone()))
                                .child(
                                    Button::new(("rtc-ice-rm", ix))
                                        .ghost()
                                        .xsmall()
                                        .icon(IconName::Close)
                                        .accessibility_label(tr!("common.delete"))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.webrtc_remove_ice_server(ix, cx);
                                        })),
                                )
                        }),
                );

        div()
            .relative()
            .size_full()
            .min_h_0()
            .border_r_1()
            .border_color(theme.border)
            .child(
                v_flex()
                    .id("webrtc-sidebar-scroll")
                    .size_full()
                    .overflow_y_scroll()
                    .track_scroll(&scroll)
                    .p_3()
                    .gap_3()
                    .child(
                        v_flex()
                            .gap_1p5()
                            .child(section_label(tr!("webrtc.mode_section"), cx))
                            .child(mode_bar)
                            .children(role_bar)
                            .when(cur_mode != WebRtcMode::ManualSdp, |v| {
                                v.when_some(self.webrtc_state.bearer_input.as_ref(), |v, inp| {
                                    v.child(
                                        Input::new(inp)
                                            .small()
                                            .mask_toggle()
                                            .aria_label(tr!("webrtc.bearer_aria")),
                                    )
                                })
                            }),
                    )
                    .child(
                        v_flex()
                            .gap_1p5()
                            .child(section_label(tr!("webrtc.tracks_section"), cx))
                            .child(
                                Checkbox::new("rtc-dc-toggle")
                                    .checked(self.webrtc_settings.enable_data_channel)
                                    .label(tr!("webrtc.enable_datachannel"))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.toggle_webrtc_data_channel(cx);
                                    })),
                            )
                            .when(self.webrtc_settings.enable_data_channel, |v| {
                                v.when_some(
                                    self.webrtc_state.channel_label_input.as_ref(),
                                    |v, inp| {
                                        v.child(
                                            Input::new(inp)
                                                .small()
                                                .aria_label(tr!("webrtc.channel_label_aria")),
                                        )
                                    },
                                )
                            })
                            .when(cur_mode != WebRtcMode::Whep, |v| {
                                v.child(
                                    Checkbox::new("rtc-synth-audio")
                                        .checked(self.webrtc_settings.synthetic_audio)
                                        .label(tr!("webrtc.synthetic_audio"))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.toggle_webrtc_synthetic_audio(cx);
                                        })),
                                )
                                .child(
                                    Checkbox::new("rtc-synth-video")
                                        .checked(self.webrtc_settings.synthetic_video)
                                        .label(tr!("webrtc.synthetic_video"))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.toggle_webrtc_synthetic_video(cx);
                                        })),
                                )
                            }),
                    )
                    .child(
                        v_flex()
                            .gap_1p5()
                            .child(section_label(tr!("webrtc.ice_servers_section"), cx))
                            .when_some(self.webrtc_state.ice_server_input.as_ref(), |v, inp| {
                                v.child(
                                    h_flex()
                                        .gap_1()
                                        .child(
                                            div().flex_1().min_w_0().child(
                                                Input::new(inp)
                                                    .small()
                                                    .aria_label(tr!("webrtc.ice_server_aria")),
                                            ),
                                        )
                                        .child(
                                            Button::new("rtc-add-ice")
                                                .outline()
                                                .small()
                                                .icon(IconName::Plus)
                                                .accessibility_label(tr!("stun_turn.add_server"))
                                                .on_click(cx.listener(|this, _, window, cx| {
                                                    this.webrtc_add_ice_server(window, cx);
                                                })),
                                        ),
                                )
                            })
                            .child(ice_rows),
                    )
                    .when_some(self.webrtc_state.dtls_fingerprint.as_ref(), |v, fp| {
                        v.child(
                            v_flex()
                                .gap_1()
                                .p_2()
                                .rounded(px(8.))
                                .border_1()
                                .border_color(theme.border)
                                .child(div().text_xs().text_color(muted).child("DTLS Fingerprint"))
                                .child(
                                    div()
                                        .text_xs()
                                        .child(SelectableText::new("rtc-dtls-fp", fp.clone())),
                                ),
                        )
                    }),
            )
            .child(Scrollbar::vertical(&scroll))
            .into_any_element()
    }

    fn render_webrtc_main(&self, cx: &mut Context<Self>) -> AnyElement {
        let border = cx.theme().border;
        let sub_tab = self.webrtc_state.sub_tab;

        let tabs = TabBar::new("webrtc-subtabs")
            .selected_index(sub_tab.index())
            .on_click(cx.listener(|this, ix: &usize, _, cx| {
                this.set_webrtc_sub_tab(WebRtcSubTab::from_index(*ix), cx);
            }))
            .child(Tab::new().label(tr!("webrtc.tab_datachannel")))
            .child(Tab::new().label(tr!("webrtc.tab_sdp_ice")))
            .child(Tab::new().label(tr!("webrtc.tab_stats")))
            .child(Tab::new().label(tr!("webrtc.tab_events")));

        let content: AnyElement = match sub_tab {
            WebRtcSubTab::DataChannel => self.render_webrtc_datachannel(cx),
            WebRtcSubTab::SdpIce => self.render_webrtc_sdp_ice(cx),
            WebRtcSubTab::Stats => self.render_webrtc_stats(cx),
            WebRtcSubTab::Events => self.render_webrtc_events(cx),
        };

        v_flex()
            .size_full()
            .min_h_0()
            .child(
                div()
                    .px_3()
                    .pt_2()
                    .border_b_1()
                    .border_color(border)
                    .child(tabs),
            )
            .child(div().flex_1().min_h_0().child(content))
            .into_any_element()
    }

    fn render_webrtc_datachannel(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let scroll = self.webrtc_state.messages_scroll.clone();
        let can_send = self.webrtc_state.can_send();

        let channel_bar = h_flex()
            .gap_1p5()
            .items_center()
            .child(
                div()
                    .text_xs()
                    .text_color(muted)
                    .child(tr!("webrtc.open_channels")),
            )
            .children(super::omitted_history(self.webrtc_state.omitted(), cx))
            .children(self.webrtc_state.channels.iter().map(|ch| {
                let selected = self.webrtc_state.selected_channel == Some(ch.id);
                let id = ch.id;
                let btn = Button::new(("rtc-ch", ch.id as usize))
                    .xsmall()
                    .label(format!("#{} {}", ch.id, ch.label))
                    .accessibility_label(ch.label.clone())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.select_webrtc_channel(id, cx);
                    }));
                if selected {
                    btn.primary()
                } else {
                    btn.outline()
                }
            }));

        let list =
            if self.webrtc_state.messages.is_empty() {
                div()
                    .flex_1()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_xs()
                    .text_color(muted)
                    .child(tr!("webrtc.no_messages"))
                    .into_any_element()
            } else {
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .child(
                        v_flex()
                            .id("rtc-messages-scroll")
                            .size_full()
                            .overflow_y_scroll()
                            .track_scroll(&scroll)
                            .p_3()
                            .gap_1p5()
                            .children(self.webrtc_state.messages.iter().enumerate().map(
                                |(ix, m)| {
                                    let (badge, color) = match m.dir {
                                        DataDir::Sent => ("SENT", theme.link),
                                        DataDir::Received => ("RECV", theme.success),
                                    };
                                    let text = if m.binary {
                                        format!("[binary {} bytes]", m.payload.len())
                                    } else {
                                        String::from_utf8_lossy(&m.payload).into_owned()
                                    };
                                    h_flex()
                                        .id(("rtc-msg", ix))
                                        .gap_2()
                                        .p_2()
                                        .rounded(px(6.))
                                        .border_1()
                                        .border_color(theme.border)
                                        .items_start()
                                        .child(
                                            Tag::custom(color, color, color)
                                                .outline()
                                                .small()
                                                .child(badge),
                                        )
                                        .child(
                                            div()
                                                .text_xs()
                                                .text_color(muted)
                                                .child(m.channel_label.clone()),
                                        )
                                        .child(
                                            div().flex_1().min_w_0().text_xs().child(
                                                SelectableText::new(("rtc-msg-txt", ix), text),
                                            ),
                                        )
                                },
                            )),
                    )
                    .child(Scrollbar::vertical(&scroll))
                    .into_any_element()
            };

        let composer = v_flex()
            .p_3()
            .gap_2()
            .border_t_1()
            .border_color(theme.border)
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(channel_bar)
                    .child(div().flex_1())
                    .child(
                        Checkbox::new("rtc-send-binary")
                            .checked(self.webrtc_state.send_binary)
                            .label(tr!("webrtc.send_binary"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.toggle_webrtc_send_binary(cx);
                            })),
                    )
                    .child(
                        Button::new("rtc-send-msg")
                            .primary()
                            .small()
                            .disabled(!can_send)
                            .label(tr!("ws.send"))
                            .accessibility_label(tr!("ws.send"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.webrtc_send_data(window, cx);
                            })),
                    ),
            )
            .when_some(self.webrtc_state.message_editor.as_ref(), |v, ed| {
                v.child(
                    div()
                        .h(px(88.))
                        .child(Editor::new(ed).aria_label(tr!("webrtc.message_aria"))),
                )
            });

        v_flex()
            .size_full()
            .min_h_0()
            .child(list)
            .child(composer)
            .into_any_element()
    }

    fn render_webrtc_sdp_ice(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let scroll = self.webrtc_state.detail_scroll.clone();
        let local_sdp = self.webrtc_state.local_sdp.clone();

        div()
            .relative()
            .size_full()
            .min_h_0()
            .child(
                v_flex()
                    .id("rtc-sdp-scroll")
                    .size_full()
                    .overflow_y_scroll()
                    .track_scroll(&scroll)
                    .p_3()
                    .gap_3()
                    .child(
                        v_flex()
                            .gap_1p5()
                            .child(
                                h_flex()
                                    .items_center()
                                    .justify_between()
                                    .child(section_label(tr!("webrtc.local_sdp"), cx))
                                    .when(!local_sdp.is_empty(), |h| {
                                        h.child(
                                            Clipboard::new("copy-local-sdp")
                                                .value(local_sdp.clone())
                                                .tooltip(tr!("common.copied")),
                                        )
                                    }),
                            )
                            .child(if local_sdp.is_empty() {
                                div()
                                    .p_2p5()
                                    .rounded(px(8.))
                                    .border_1()
                                    .border_color(theme.border)
                                    .text_xs()
                                    .text_color(muted)
                                    .child(tr!("webrtc.no_local_sdp"))
                                    .into_any_element()
                            } else {
                                div()
                                    .id("rtc-local-sdp-box")
                                    .max_h(px(220.))
                                    .overflow_y_scroll()
                                    .p_2p5()
                                    .rounded(px(8.))
                                    .border_1()
                                    .border_color(theme.border)
                                    .text_xs()
                                    .child(SelectableText::new("rtc-local-sdp-txt", local_sdp))
                                    .into_any_element()
                            }),
                    )
                    .child(
                        v_flex()
                            .gap_1p5()
                            .child(
                                h_flex()
                                    .items_center()
                                    .justify_between()
                                    .child(section_label(tr!("webrtc.remote_sdp"), cx))
                                    .child(
                                        Button::new("rtc-apply-remote-sdp")
                                            .outline()
                                            .small()
                                            .label(tr!("webrtc.apply_remote_sdp"))
                                            .accessibility_label(tr!("webrtc.apply_remote_sdp"))
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.webrtc_apply_remote_sdp(cx);
                                            })),
                                    ),
                            )
                            .when_some(self.webrtc_state.remote_sdp_editor.as_ref(), |v, ed| {
                                v.child(div().h(px(140.)).child(
                                    Editor::new(ed).aria_label(tr!("webrtc.remote_sdp_aria")),
                                ))
                            }),
                    )
                    .child(
                        v_flex()
                            .gap_1p5()
                            .child(section_label(tr!("webrtc.trickle_ice"), cx))
                            .when_some(
                                self.webrtc_state.remote_candidate_input.as_ref(),
                                |v, inp| {
                                    v.child(
                                        h_flex()
                                            .gap_1()
                                            .child(
                                                div().flex_1().min_w_0().child(
                                                    Input::new(inp)
                                                        .small()
                                                        .aria_label(tr!("webrtc.remote_cand_aria")),
                                                ),
                                            )
                                            .child(
                                                Button::new("rtc-add-remote-cand")
                                                    .outline()
                                                    .small()
                                                    .label(tr!("webrtc.add_candidate"))
                                                    .accessibility_label(tr!(
                                                        "webrtc.add_candidate"
                                                    ))
                                                    .on_click(cx.listener(
                                                        |this, _, window, cx| {
                                                            this.webrtc_add_remote_candidate(
                                                                window, cx,
                                                            );
                                                        },
                                                    )),
                                            ),
                                    )
                                },
                            ),
                    )
                    .when(!self.webrtc_state.candidates.is_empty(), |v| {
                        v.child(
                            v_flex()
                                .gap_1()
                                .child(section_label(tr!("stun_turn.tab_candidates"), cx))
                                .children(self.webrtc_state.candidates.iter().enumerate().map(
                                    |(ix, c)| {
                                        let line = c
                                            .to_sdp_attribute()
                                            .unwrap_or_else(|| c.error.clone().unwrap_or_default());
                                        div()
                                            .id(("rtc-cand-row", ix))
                                            .p_2()
                                            .rounded(px(6.))
                                            .border_1()
                                            .border_color(theme.border)
                                            .text_xs()
                                            .child(line)
                                    },
                                )),
                        )
                    }),
            )
            .child(Scrollbar::vertical(&scroll))
            .into_any_element()
    }

    fn render_webrtc_stats(&self, cx: &App) -> AnyElement {
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let s = &self.webrtc_state.stats;
        let scroll = self.webrtc_state.detail_scroll.clone();

        let stat_box = |id: &'static str, label: &'static str, val: String| {
            v_flex()
                .id(id)
                .flex_1()
                .min_w_0()
                .p_2p5()
                .gap_0p5()
                .rounded(px(8.))
                .border_1()
                .border_color(theme.border)
                .child(div().text_xs().text_color(muted).child(label))
                .child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .truncate()
                        .child(val),
                )
        };

        div()
            .relative()
            .size_full()
            .min_h_0()
            .child(
                v_flex()
                    .id("rtc-stats-scroll")
                    .size_full()
                    .overflow_y_scroll()
                    .track_scroll(&scroll)
                    .p_3()
                    .gap_3()
                    .child(
                        h_flex()
                            .gap_2()
                            .child(stat_box(
                                "rtc-st-tx",
                                "Peer TX",
                                format!("{} B", s.peer_bytes_tx),
                            ))
                            .child(stat_box(
                                "rtc-st-rx",
                                "Peer RX",
                                format!("{} B", s.peer_bytes_rx),
                            ))
                            .child(stat_box(
                                "rtc-st-rtt",
                                "RTT",
                                s.rtt_ms
                                    .map(|ms| format!("{ms:.1} ms"))
                                    .unwrap_or_else(|| "—".into()),
                            ))
                            .child(stat_box(
                                "rtc-st-bwe",
                                "BWE TX",
                                s.bwe_tx_bps
                                    .map(|b| format!("{} kbps", b / 1000))
                                    .unwrap_or_else(|| "—".into()),
                            )),
                    )
                    .when_some(s.local_candidate.as_ref(), |v, lc| {
                        v.child(
                            v_flex()
                                .p_2p5()
                                .gap_1()
                                .rounded(px(8.))
                                .border_1()
                                .border_color(theme.border)
                                .text_xs()
                                .child(format!(
                                    "Selected Candidate Pair ({}): {lc} -> {}",
                                    s.candidate_pair_protocol.as_deref().unwrap_or("UDP"),
                                    s.remote_candidate.as_deref().unwrap_or("—")
                                )),
                        )
                    })
                    .child(section_label(tr!("webrtc.tracks_stats"), cx))
                    .when(s.tracks.is_empty(), |v| {
                        v.child(
                            div()
                                .text_xs()
                                .text_color(muted)
                                .child(tr!("webrtc.no_track_stats")),
                        )
                    })
                    .children(s.tracks.iter().enumerate().map(|(ix, t)| {
                        h_flex()
                            .id(("rtc-track-stat", ix))
                            .gap_3()
                            .p_2()
                            .rounded(px(6.))
                            .border_1()
                            .border_color(theme.border)
                            .text_xs()
                            .child(
                                Tag::secondary()
                                    .small()
                                    .outline()
                                    .child(t.direction.clone()),
                            )
                            .child(
                                div()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(format!("mid {}", t.mid)),
                            )
                            .child(div().child(format!("{} pkts", t.packets)))
                            .child(div().child(format!("{} B", t.bytes)))
                            .when_some(t.loss_pct, |h, l| {
                                h.child(div().child(format!("loss {l:.1}%")))
                            })
                            .when_some(t.jitter, |h, j| h.child(div().child(format!("jitter {j}"))))
                            .child(
                                div()
                                    .text_color(muted)
                                    .child(format!("NACK {} · PLI {}", t.nacks, t.plis)),
                            )
                    })),
            )
            .child(Scrollbar::vertical(&scroll))
            .into_any_element()
    }

    fn render_webrtc_events(&self, cx: &App) -> AnyElement {
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let scroll = self.webrtc_state.detail_scroll.clone();

        div()
            .relative()
            .size_full()
            .min_h_0()
            .child(
                v_flex()
                    .id("rtc-events-scroll")
                    .size_full()
                    .overflow_y_scroll()
                    .track_scroll(&scroll)
                    .p_3()
                    .gap_1()
                    .children(super::omitted_history(self.webrtc_state.omitted_logs(), cx))
                    .when(self.webrtc_state.logs.is_empty(), |v| {
                        v.child(
                            div()
                                .text_xs()
                                .text_color(muted)
                                .child(tr!("webrtc.no_events")),
                        )
                    })
                    .children(self.webrtc_state.logs.iter().enumerate().map(|(ix, log)| {
                        let color = match log.level.as_str() {
                            "error" => theme.danger,
                            "warn" => theme.warning,
                            _ => muted,
                        };
                        h_flex()
                            .id(("rtc-ev", ix))
                            .gap_2()
                            .text_xs()
                            .child(div().w(px(46.)).text_color(color).child(log.level.clone()))
                            .child(div().flex_1().min_w_0().child(log.message.clone()))
                    })),
            )
            .child(Scrollbar::vertical(&scroll))
            .into_any_element()
    }
}
