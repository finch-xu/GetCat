//! STUN / TURN diagnostic UI: URL bar Probe/Stop button & options menu, left configuration +
//! live KPI summary pane, and right tabbed detail pane (Steps, ICE Candidates, TLS, Report).

use getcat_core::model::{StunTurnAuthMode, StunTurnTransport};
use getcat_core::stun::{ProbeStepStatus, format_report};
use gpui_kit::base::SelectableText;
use gpui_kit::component::{
    ActiveTheme, Icon, IconName, Sizable as _,
    alert::Alert,
    button::{Button, ButtonVariants},
    checkbox::Checkbox,
    clipboard::Clipboard,
    h_flex,
    input::Input,
    menu::{DropdownMenu as _, PopupMenuItem},
    scroll::Scrollbar,
    tab::{Tab, TabBar},
    tag::Tag,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::i18n::tr;
use crate::state::request_tab::RequestTab;
use crate::state::stun_turn::{StunTurnPhase, StunTurnSubTab};
use crate::ui::text::cert_warning_label;
use crate::ui::{
    animated_spinner, format_duration, format_live_elapsed_for, section_label, send_shortcut_label,
};

const TIMEOUT_PRESETS_MS: [u64; 3] = [3000, 5000, 10_000];
const REST_TTL_PRESETS: [u64; 3] = [600, 3600, 86400];

impl RequestTab {
    pub fn render_stun_turn_action(&self, cx: &mut Context<Self>) -> AnyElement {
        if let StunTurnPhase::Running { started } = self.stun_turn_state.phase {
            let label = format!(
                "{} · {}",
                tr!("stun_turn.stop"),
                format_live_elapsed_for(
                    started.elapsed(),
                    crate::state::settings::current(cx).render_mode
                )
            );
            let indicator = if cx.reduce_motion() {
                Icon::new(IconName::Close).xsmall().into_any_element()
            } else {
                animated_spinner(cx).into_any_element()
            };
            Button::new("stun-turn-stop")
                .outline()
                .large()
                .accessibility_label(tr!("stun_turn.stop"))
                .child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .child(indicator)
                        .child(div().text_sm().child(label)),
                )
                .on_click(cx.listener(|this, _, _, cx| this.stun_turn_stop(cx)))
                .into_any_element()
        } else {
            Button::new("stun-turn-start")
                .primary()
                .large()
                .label(tr!("stun_turn.start"))
                .accessibility_label(tr!("stun_turn.start"))
                .icon(IconName::Play)
                .when_some(send_shortcut_label(cx), |btn, label| {
                    btn.child(div().text_xs().opacity(0.75).child(label))
                })
                .on_click(cx.listener(|this, _, _, cx| this.stun_turn_start(cx)))
                .into_any_element()
        }
    }

    pub fn render_stun_turn_options_button(&self, cx: &mut Context<Self>) -> AnyElement {
        let settings = self.stun_turn_settings.clone();
        let tab = cx.entity().downgrade();
        let summary: SharedString = format!(
            "{} · {} · {}s",
            settings.transport.label(),
            settings.auth_mode.label(),
            settings.timeout_ms / 1000
        )
        .into();

        Button::new("stun-turn-options")
            .ghost()
            .small()
            .dropdown_caret(true)
            .label(summary.clone())
            .accessibility_label(tr!("stun_turn.options_aria", summary = summary))
            .dropdown_menu(move |menu, _, _| {
                let mut menu = menu.label(tr!("stun_turn.opt_transport"));
                for tr_kind in StunTurnTransport::ALL {
                    let tab = tab.clone();
                    menu = menu.item(
                        PopupMenuItem::new(tr_kind.label())
                            .checked(settings.transport == tr_kind)
                            .on_click(move |_, _, cx| {
                                if let Some(tab) = tab.upgrade() {
                                    tab.update(cx, |t, cx| t.set_stun_turn_transport(tr_kind, cx));
                                }
                            }),
                    );
                }

                menu = menu.separator().label(tr!("stun_turn.opt_auth"));
                for auth in StunTurnAuthMode::ALL {
                    let tab = tab.clone();
                    menu = menu.item(
                        PopupMenuItem::new(auth.label())
                            .checked(settings.auth_mode == auth)
                            .on_click(move |_, _, cx| {
                                if let Some(tab) = tab.upgrade() {
                                    tab.update(cx, |t, cx| t.set_stun_turn_auth_mode(auth, cx));
                                }
                            }),
                    );
                }

                menu = menu.separator().label(tr!("stun_turn.opt_timeout"));
                for ms in TIMEOUT_PRESETS_MS {
                    let tab = tab.clone();
                    menu = menu.item(
                        PopupMenuItem::new(format!("{} s", ms / 1000))
                            .checked(settings.timeout_ms == ms)
                            .on_click(move |_, _, cx| {
                                if let Some(tab) = tab.upgrade() {
                                    tab.update(cx, |t, cx| t.set_stun_turn_timeout(ms, cx));
                                }
                            }),
                    );
                }

                let tab_nat = tab.clone();
                let tab_loop = tab.clone();
                menu.separator()
                    .item(
                        PopupMenuItem::new(tr!("stun_turn.opt_nat_check"))
                            .checked(settings.run_nat_mapping_check)
                            .on_click(move |_, _, cx| {
                                if let Some(tab) = tab_nat.upgrade() {
                                    tab.update(cx, |t, cx| t.toggle_stun_turn_nat_check(cx));
                                }
                            }),
                    )
                    .item(
                        PopupMenuItem::new(tr!("stun_turn.opt_loopback"))
                            .checked(settings.run_relay_loopback)
                            .on_click(move |_, _, cx| {
                                if let Some(tab) = tab_loop.upgrade() {
                                    tab.update(cx, |t, cx| t.toggle_stun_turn_loopback(cx));
                                }
                            }),
                    )
            })
            .into_any_element()
    }

    pub fn render_stun_turn_summary_pane(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        self.ensure_stun_turn_inputs(window, cx);
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let tab = cx.entity().downgrade();
        let scroll = self.stun_turn_state.summary_scroll.clone();

        let status_banner = match &self.stun_turn_state.phase {
            StunTurnPhase::Idle => None,
            StunTurnPhase::Running { started } => Some(
                div()
                    .px_2p5()
                    .py_1p5()
                    .rounded(px(6.))
                    .bg(theme.secondary)
                    .text_xs()
                    .text_color(theme.foreground)
                    .child(tr!(
                        "stun_turn.running",
                        elapsed = format_duration(started.elapsed())
                    ))
                    .into_any_element(),
            ),
            StunTurnPhase::Done { duration } => Some(
                div()
                    .px_2p5()
                    .py_1p5()
                    .rounded(px(6.))
                    .bg(theme.success.opacity(0.12))
                    .text_xs()
                    .text_color(theme.success)
                    .child(tr!("stun_turn.done", elapsed = format_duration(*duration)))
                    .into_any_element(),
            ),
            StunTurnPhase::Failed(err) => Some(
                Alert::error("stun-turn-err", err.clone())
                    .title(tr!("stun_turn.failed_title"))
                    .into_any_element(),
            ),
        };

        let cur_auth = self.stun_turn_settings.auth_mode;
        let cur_ttl = self.stun_turn_settings.rest_ttl_secs;

        let auth_bar =
            h_flex()
                .gap_1()
                .items_center()
                .children(StunTurnAuthMode::ALL.into_iter().map(|mode| {
                    let active = cur_auth == mode;
                    let btn = Button::new(("stun-auth-mode", mode as usize))
                        .xsmall()
                        .label(mode.label())
                        .accessibility_label(mode.label())
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.set_stun_turn_auth_mode(mode, cx);
                        }));
                    if active { btn.primary() } else { btn.ghost() }
                }));

        let extra_list = v_flex().gap_1().children(
            self.stun_turn_settings
                .extra_servers
                .iter()
                .enumerate()
                .map(|(ix, srv)| {
                    h_flex()
                        .id(("stun-extra", ix))
                        .gap_1()
                        .items_center()
                        .px_2()
                        .py_0p5()
                        .rounded(px(6.))
                        .bg(theme.secondary)
                        .text_xs()
                        .child(div().flex_1().min_w_0().truncate().child(srv.urls.clone()))
                        .child(
                            Button::new(("stun-extra-rm", ix))
                                .ghost()
                                .xsmall()
                                .icon(IconName::Close)
                                .accessibility_label(tr!("common.delete"))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.stun_turn_remove_extra_server(ix, cx);
                                })),
                        )
                }),
        );

        let kpi_card = |id: &'static str, title: SharedString, value: String| {
            v_flex()
                .id(id)
                .p_2()
                .gap_0p5()
                .rounded(px(8.))
                .border_1()
                .border_color(theme.border)
                .bg(theme.secondary.opacity(0.4))
                .child(div().text_xs().text_color(muted).child(title))
                .child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .truncate()
                        .child(value),
                )
        };

        let report_opt = self.stun_turn_state.report.as_ref();
        let mapped_val = report_opt
            .and_then(|r| r.mapped_address.map(|a| a.to_string()))
            .unwrap_or_else(|| "—".to_string());
        let relayed_val = report_opt
            .and_then(|r| r.relayed_address.map(|a| a.to_string()))
            .unwrap_or_else(|| "—".to_string());
        let nat_val = report_opt
            .map(|r| r.nat_mapping.label().to_string())
            .unwrap_or_else(|| "—".to_string());
        let rtt_val = report_opt
            .and_then(|r| r.binding_rtt_ms.map(|ms| format!("{ms} ms")))
            .unwrap_or_else(|| "—".to_string());
        let loopback_val = match report_opt.and_then(|r| r.loopback_ok) {
            Some(true) => report_opt
                .and_then(|r| r.loopback_rtt_ms)
                .map(|ms| format!("OK ({ms} ms)"))
                .unwrap_or_else(|| "OK".to_string()),
            Some(false) => "Blocked / Warn".to_string(),
            None => "—".to_string(),
        };

        div()
            .relative()
            .size_full()
            .min_h_0()
            .child(
                v_flex()
                    .id("stun-summary-scroll")
                    .size_full()
                    .overflow_y_scroll()
                    .track_scroll(&scroll)
                    .p_3()
                    .gap_3()
                    .children(status_banner)
                    .child(
                        v_flex()
                            .gap_1p5()
                            .child(section_label(tr!("stun_turn.credentials_section"), cx))
                            .child(auth_bar)
                            .when(cur_auth != StunTurnAuthMode::None, |v| {
                                v.when_some(self.stun_turn_state.username_input.as_ref(), |v, i| {
                                    v.child(
                                        Input::new(i)
                                            .small()
                                            .aria_label(tr!("stun_turn.username_aria")),
                                    )
                                })
                                .when_some(
                                    self.stun_turn_state.credential_input.as_ref(),
                                    |v, i| {
                                        v.child(
                                            Input::new(i)
                                                .small()
                                                .mask_toggle()
                                                .aria_label(tr!("stun_turn.credential_aria")),
                                        )
                                    },
                                )
                            })
                            .when(cur_auth == StunTurnAuthMode::RestSecret, |v| {
                                v.child(
                                    h_flex()
                                        .gap_1()
                                        .items_center()
                                        .child(
                                            div()
                                                .text_xs()
                                                .text_color(muted)
                                                .child(tr!("stun_turn.rest_ttl")),
                                        )
                                        .children(REST_TTL_PRESETS.into_iter().map(|ttl| {
                                            let active = cur_ttl == ttl;
                                            let btn = Button::new(("stun-ttl", ttl as usize))
                                                .xsmall()
                                                .label(format!("{ttl}s"))
                                                .accessibility_label(format!("TTL {ttl}s"))
                                                .on_click({
                                                    let tab = tab.clone();
                                                    move |_, _, cx| {
                                                        if let Some(tab) = tab.upgrade() {
                                                            tab.update(cx, |t, cx| {
                                                                t.set_stun_turn_rest_ttl(ttl, cx);
                                                            });
                                                        }
                                                    }
                                                });
                                            if active { btn.primary() } else { btn.ghost() }
                                        })),
                                )
                            }),
                    )
                    .child(
                        v_flex()
                            .gap_1p5()
                            .child(section_label(tr!("stun_turn.checks_section"), cx))
                            .child(
                                Checkbox::new("stun-nat-check")
                                    .checked(self.stun_turn_settings.run_nat_mapping_check)
                                    .label(tr!("stun_turn.opt_nat_check"))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.toggle_stun_turn_nat_check(cx);
                                    })),
                            )
                            .child(
                                Checkbox::new("stun-loopback-check")
                                    .checked(self.stun_turn_settings.run_relay_loopback)
                                    .label(tr!("stun_turn.opt_loopback"))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.toggle_stun_turn_loopback(cx);
                                    })),
                            ),
                    )
                    .child(
                        v_flex()
                            .gap_1p5()
                            .child(section_label(tr!("stun_turn.extra_servers"), cx))
                            .when_some(
                                self.stun_turn_state.extra_server_input.as_ref(),
                                |v, inp| {
                                    v.child(
                                        h_flex()
                                            .gap_1()
                                            .child(
                                                div().flex_1().min_w_0().child(
                                                    Input::new(inp).small().aria_label(tr!(
                                                        "stun_turn.extra_server_aria"
                                                    )),
                                                ),
                                            )
                                            .child(
                                                Button::new("stun-add-extra")
                                                    .outline()
                                                    .small()
                                                    .icon(IconName::Plus)
                                                    .accessibility_label(tr!(
                                                        "stun_turn.add_server"
                                                    ))
                                                    .on_click(cx.listener(
                                                        |this, _, window, cx| {
                                                            this.stun_turn_add_extra_server(
                                                                window, cx,
                                                            );
                                                        },
                                                    )),
                                            ),
                                    )
                                },
                            )
                            .child(extra_list),
                    )
                    .child(
                        v_flex()
                            .gap_1p5()
                            .child(section_label(tr!("stun_turn.kpis_section"), cx))
                            .child(kpi_card(
                                "kpi-mapped",
                                tr!("stun_turn.kpi_mapped"),
                                mapped_val,
                            ))
                            .child(kpi_card(
                                "kpi-relayed",
                                tr!("stun_turn.kpi_relayed"),
                                relayed_val,
                            ))
                            .child(kpi_card("kpi-nat", tr!("stun_turn.kpi_nat"), nat_val))
                            .child(
                                h_flex()
                                    .gap_2()
                                    .child(div().flex_1().min_w_0().child(kpi_card(
                                        "kpi-rtt",
                                        tr!("stun_turn.kpi_rtt"),
                                        rtt_val,
                                    )))
                                    .child(div().flex_1().min_w_0().child(kpi_card(
                                        "kpi-loopback",
                                        tr!("stun_turn.kpi_loopback"),
                                        loopback_val,
                                    ))),
                            ),
                    ),
            )
            .child(Scrollbar::vertical(&scroll))
            .into_any_element()
    }

    pub fn render_stun_turn_detail_pane(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let sub_tab = self.stun_turn_state.sub_tab;
        let scroll = self.stun_turn_state.detail_scroll.clone();

        let tabs = TabBar::new("stun-turn-subtabs")
            .selected_index(sub_tab.index())
            .on_click(cx.listener(|this, ix: &usize, _, cx| {
                this.set_stun_turn_sub_tab(StunTurnSubTab::from_index(*ix), cx);
            }))
            .child(Tab::new().label(tr!("stun_turn.tab_steps")))
            .child(Tab::new().label(tr!("stun_turn.tab_candidates")))
            .child(Tab::new().label(tr!("stun_turn.tab_tls")))
            .child(Tab::new().label(tr!("stun_turn.tab_report")));

        let body: AnyElement =
            match sub_tab {
                StunTurnSubTab::Steps => {
                    if self.stun_turn_state.steps.is_empty() {
                        self.render_stun_turn_empty(cx)
                    } else {
                        v_flex()
                            .gap_1p5()
                            .children(self.stun_turn_state.steps.iter().enumerate().map(
                                |(ix, s)| {
                                    let badge_color = match s.status {
                                        ProbeStepStatus::Ok => theme.success,
                                        ProbeStepStatus::Warn => theme.warning,
                                        ProbeStepStatus::Failed => theme.danger,
                                        ProbeStepStatus::Skipped => muted,
                                    };
                                    h_flex()
                                        .id(("stun-step", ix))
                                        .gap_2()
                                        .p_2()
                                        .rounded(px(6.))
                                        .border_1()
                                        .border_color(theme.border)
                                        .items_center()
                                        .child(
                                            Tag::custom(badge_color, badge_color, badge_color)
                                                .outline()
                                                .small()
                                                .child(s.status.label()),
                                        )
                                        .child(
                                            div()
                                                .w(px(170.))
                                                .flex_none()
                                                .text_xs()
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .child(s.name.clone()),
                                        )
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .text_xs()
                                                .child(s.detail.clone()),
                                        )
                                        .child(
                                            div()
                                                .text_xs()
                                                .text_color(muted)
                                                .child(format!("{} ms", s.duration_ms)),
                                        )
                                },
                            ))
                            .into_any_element()
                    }
                }
                StunTurnSubTab::Candidates => {
                    if self.stun_turn_state.candidates.is_empty() {
                        self.render_stun_turn_empty(cx)
                    } else {
                        v_flex()
                            .gap_1p5()
                            .children(self.stun_turn_state.candidates.iter().enumerate().map(
                                |(ix, c)| {
                                    let line = c
                                        .to_sdp_attribute()
                                        .unwrap_or_else(|| c.error.clone().unwrap_or_default());
                                    h_flex()
                                        .id(("stun-cand", ix))
                                        .gap_2()
                                        .p_2()
                                        .rounded(px(6.))
                                        .border_1()
                                        .border_color(theme.border)
                                        .items_center()
                                        .child(
                                            Tag::secondary()
                                                .small()
                                                .outline()
                                                .child(c.candidate_type.sdp_type()),
                                        )
                                        .child(div().flex_1().min_w_0().text_xs().child(
                                            SelectableText::new(("cand-txt", ix), line.clone()),
                                        ))
                                        .when_some(c.rtt_ms, |h, ms| {
                                            h.child(
                                                div()
                                                    .text_xs()
                                                    .text_color(muted)
                                                    .child(format!("{ms} ms")),
                                            )
                                        })
                                },
                            ))
                            .into_any_element()
                    }
                }
                StunTurnSubTab::Tls => {
                    if let Some(cert) = &self.stun_turn_state.tls_cert {
                        v_flex()
                            .gap_2()
                            .child(section_label(tr!("stun_turn.tls_leaf"), cx))
                            .child(
                                v_flex()
                                    .p_3()
                                    .gap_1()
                                    .rounded(px(8.))
                                    .border_1()
                                    .border_color(theme.border)
                                    .text_xs()
                                    .child(format!("Subject: {}", cert.subject))
                                    .child(format!("Issuer: {}", cert.issuer))
                                    .child(format!(
                                        "Valid: {} — {}",
                                        cert.not_before, cert.not_after
                                    ))
                                    .child(format!("SHA-256: {}", cert.sha256_fingerprint))
                                    .when(!cert.warnings.is_empty(), |v| {
                                        v.children(cert.warnings.iter().map(|w| {
                                            div()
                                                .text_color(theme.warning)
                                                .child(cert_warning_label(*w))
                                        }))
                                    }),
                            )
                            .into_any_element()
                    } else {
                        div()
                            .py_6()
                            .text_sm()
                            .text_color(muted)
                            .child(tr!("stun_turn.no_tls_cert"))
                            .into_any_element()
                    }
                }
                StunTurnSubTab::Report => {
                    if let Some(report) = &self.stun_turn_state.report {
                        let md = format_report(report);
                        v_flex()
                            .gap_2()
                            .child(
                                h_flex().justify_end().child(
                                    Clipboard::new("copy-stun-report")
                                        .value(md.clone())
                                        .tooltip(tr!("common.copied")),
                                ),
                            )
                            .child(
                                div()
                                    .p_3()
                                    .rounded(px(8.))
                                    .border_1()
                                    .border_color(theme.border)
                                    .text_xs()
                                    .child(SelectableText::new("stun-report-md", md)),
                            )
                            .into_any_element()
                    } else {
                        self.render_stun_turn_empty(cx)
                    }
                }
            };

        v_flex()
            .size_full()
            .min_h_0()
            .child(
                div()
                    .px_3()
                    .pt_2()
                    .border_b_1()
                    .border_color(theme.border)
                    .child(tabs),
            )
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .child(
                        div()
                            .id("stun-detail-scroll")
                            .size_full()
                            .overflow_y_scroll()
                            .track_scroll(&scroll)
                            .p_3()
                            .child(body),
                    )
                    .child(Scrollbar::vertical(&scroll)),
            )
            .into_any_element()
    }

    fn render_stun_turn_empty(&self, cx: &App) -> AnyElement {
        let theme = cx.theme();
        v_flex()
            .py_8()
            .items_center()
            .justify_center()
            .gap_1()
            .child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::MEDIUM)
                    .child(tr!("stun_turn.empty_title")),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(tr!("stun_turn.empty_hint")),
            )
            .into_any_element()
    }
}
