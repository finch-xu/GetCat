//! Network Diagnostics UI: URL bar action & options menu, 5-card live summary strip,
//! actionable diagnostic alerts, and 4 detail sub-tabs (Overview, DNS, Traceroute, TLS & Certs).

use getcat_core::diag::{
    CertChainEntry, DiagSnapshot, DiagWarning, DnsReport, HopStat, IpClassTag, PingSummary,
    ReachabilityReport, TlsDiagReport, format_report,
};
use getcat_core::http::ProbeOutcome;
use getcat_core::model::DiagIpFamily;
use gpui_kit::base::SelectableText;
use gpui_kit::component::{
    ActiveTheme, Icon, IconName, Sizable as _,
    alert::Alert,
    button::{Button, ButtonVariants},
    clipboard::Clipboard,
    h_flex,
    menu::{DropdownMenu as _, PopupMenuItem},
    scroll::{Scrollbar, ScrollbarAxis},
    tab::{Tab, TabBar},
    tag::Tag,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::i18n::tr;
use crate::state::diagnostics::{DiagPhase, DiagSubTab};
use crate::state::request_tab::RequestTab;
use crate::ui::text::cert_warning_label;
use crate::ui::{
    animated_spinner, format_duration, format_live_elapsed_for, section_label, send_shortcut_label,
};

const PUBLIC_DNS_PRESETS: [(&str, &str); 4] = [
    ("1.1.1.1", "Cloudflare (1.1.1.1)"),
    ("8.8.8.8", "Google (8.8.8.8)"),
    ("223.5.5.5", "Alibaba (223.5.5.5)"),
    ("119.29.29.29", "DNSPod (119.29.29.29)"),
];

const MAX_HOP_PRESETS: [u8; 3] = [20, 30, 64];

fn format_ms(ms: f64) -> String {
    if ms < 10.0 {
        format!("{ms:.1} ms")
    } else {
        format!("{ms:.0} ms")
    }
}

fn ip_tag_label(tag: IpClassTag) -> Option<SharedString> {
    match tag {
        IpClassTag::Loopback => Some(tr!("diag.tag_loopback")),
        IpClassTag::FakeIp => Some(tr!("diag.tag_fake_ip")),
        IpClassTag::CarrierNatOrTun => Some(tr!("diag.tag_cgnat")),
        IpClassTag::PrivateLan => Some(tr!("diag.tag_lan")),
        IpClassTag::LinkLocal => Some(tr!("diag.tag_link_local")),
        IpClassTag::Public => None,
    }
}

impl RequestTab {
    /// Primary action button on the URL bar: Start diagnostics or Stop with live elapsed timer.
    pub fn render_diag_action(&self, cx: &mut Context<Self>) -> AnyElement {
        if let DiagPhase::Running { started } = self.diag.phase {
            let label = format!(
                "{} · {}",
                tr!("diag.stop"),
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
            Button::new("diag-stop")
                .outline()
                .large()
                .accessibility_label(tr!("diag.stop"))
                .child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .child(indicator)
                        .child(div().text_sm().child(label)),
                )
                .on_click(cx.listener(|this, _, _, cx| this.diag_stop(cx)))
                .into_any_element()
        } else {
            Button::new("diag-start")
                .primary()
                .large()
                .label(tr!("diag.start"))
                .accessibility_label(tr!("diag.start"))
                .icon(IconName::Play)
                .when_some(send_shortcut_label(cx), |btn, label| {
                    btn.child(div().text_xs().opacity(0.75).child(label))
                })
                .on_click(cx.listener(|this, _, _, cx| this.diag_start(cx)))
                .into_any_element()
        }
    }

    /// Compact options picker inside the right edge of the URL capsule.
    pub fn render_diag_options_button(&self, cx: &mut Context<Self>) -> AnyElement {
        let settings = self.diag_settings.clone();
        let tab = cx.entity().downgrade();
        let summary: SharedString = format!(
            "{} · {} hops",
            settings.ip_family.label(),
            settings.max_hops
        )
        .into();

        Button::new("diag-options")
            .ghost()
            .small()
            .dropdown_caret(true)
            .label(summary.clone())
            .accessibility_label(tr!("diag.options_aria", summary = summary))
            .dropdown_menu(move |menu, _, _| {
                let mut menu = menu.label(tr!("diag.opt_ip_family"));
                for family in DiagIpFamily::ALL {
                    let tab = tab.clone();
                    menu = menu.item(
                        PopupMenuItem::new(family.label())
                            .checked(settings.ip_family == family)
                            .on_click(move |_, _, cx| {
                                if let Some(tab) = tab.upgrade() {
                                    tab.update(cx, |t, cx| t.set_diag_ip_family(family, cx));
                                }
                            }),
                    );
                }

                menu = menu.separator().label(tr!("diag.opt_max_hops"));
                for hops in MAX_HOP_PRESETS {
                    let tab = tab.clone();
                    menu = menu.item(
                        PopupMenuItem::new(tr!("diag.hops_count", count = hops))
                            .checked(settings.max_hops == hops)
                            .on_click(move |_, _, cx| {
                                if let Some(tab) = tab.upgrade() {
                                    tab.update(cx, |t, cx| t.set_diag_max_hops(hops, cx));
                                }
                            }),
                    );
                }

                menu = menu.separator().label(tr!("diag.opt_public_dns"));
                for (ip, label) in PUBLIC_DNS_PRESETS {
                    let tab = tab.clone();
                    menu = menu.item(
                        PopupMenuItem::new(label)
                            .checked(settings.public_dns == ip)
                            .on_click(move |_, _, cx| {
                                if let Some(tab) = tab.upgrade() {
                                    tab.update(cx, |t, cx| t.set_diag_public_dns(ip, cx));
                                }
                            }),
                    );
                }

                let tab_ptr = tab.clone();
                menu.separator().item(
                    PopupMenuItem::new(tr!("diag.opt_resolve_ptr"))
                        .checked(settings.resolve_ptr)
                        .on_click(move |_, _, cx| {
                            if let Some(tab) = tab_ptr.upgrade() {
                                tab.update(cx, |t, cx| t.toggle_diag_ptr(cx));
                            }
                        }),
                )
            })
            .into_any_element()
    }

    /// First card of the Diagnostics split (Left in horizontal mode, Top in vertical mode):
    /// target header + live status + 5 metric cards + actionable warnings (or compact intro when idle).
    pub fn render_diag_summary_pane(&self, horizontal: bool, cx: &mut Context<Self>) -> AnyElement {
        let is_idle = matches!(self.diag.phase, DiagPhase::Idle)
            || (matches!(self.diag.phase, DiagPhase::Failed(_))
                && self.diag.snapshot.target.is_none());
        if is_idle {
            return self.render_diag_empty(cx);
        }

        let snap = &self.diag.snapshot;
        let tab = cx.entity();

        let status_badge = match &self.diag.phase {
            DiagPhase::Running { started } => h_flex()
                .gap_1p5()
                .items_center()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(animated_spinner(cx).text_color(cx.theme().muted_foreground))
                .child(tr!(
                    "diag.status_running",
                    elapsed = format_live_elapsed_for(
                        started.elapsed(),
                        crate::state::settings::current(cx).render_mode
                    )
                ))
                .into_any_element(),
            DiagPhase::Done { duration } => div()
                .text_xs()
                .text_color(cx.theme().success)
                .child(tr!(
                    "diag.status_done",
                    elapsed = format_duration(*duration)
                ))
                .into_any_element(),
            DiagPhase::Failed(err) => div()
                .text_xs()
                .text_color(cx.theme().danger)
                .child(err.clone())
                .into_any_element(),
            DiagPhase::Idle => div().into_any_element(),
        };

        let header_title = snap
            .target
            .as_ref()
            .map(|t| format!("{}:{}", t.host, t.port))
            .unwrap_or_default();
        let resolved_ip = snap.chosen_ip.map(|ip| ip.to_string());

        v_flex()
            .id("diag-summary-pane")
            .debug_selector(|| "diag-summary-pane".into())
            .size_full()
            .min_h_0()
            .min_w_0()
            .child(
                h_flex()
                    .flex_none()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .px_3()
                    .py_2p5()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_0p5()
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap_1p5()
                                    .min_w_0()
                                    .child(
                                        Icon::new(IconName::Globe)
                                            .small()
                                            .flex_none()
                                            .text_color(cx.theme().muted_foreground),
                                    )
                                    .child(
                                        div()
                                            .text_sm()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .font_family(cx.theme().mono_font_family.clone())
                                            .truncate()
                                            .child(header_title),
                                    ),
                            )
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap_2()
                                    .min_w_0()
                                    .when_some(resolved_ip, |h, ip| {
                                        h.child(
                                            div()
                                                .text_xs()
                                                .font_family(cx.theme().mono_font_family.clone())
                                                .text_color(cx.theme().muted_foreground)
                                                .truncate()
                                                .child(ip),
                                        )
                                    })
                                    .child(status_badge),
                            ),
                    )
                    .child(
                        h_flex().flex_none().gap_1().items_center().child(
                            Clipboard::new("copy-diag-report")
                                .value_fn(move |_, cx| {
                                    format_report(&tab.read(cx).diag.snapshot).into()
                                })
                                .tooltip(tr!("diag.copy_report")),
                        ),
                    ),
            )
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .child(
                        v_flex()
                            .id("diag-summary-body")
                            .size_full()
                            .overflow_y_scroll()
                            .track_scroll(&self.diag.summary_scroll)
                            .p_3()
                            .gap_2()
                            .child(render_summary_strip(snap, horizontal, cx))
                            .when(!snap.warnings.is_empty(), |v| {
                                v.child(
                                    v_flex().gap_1p5().children(
                                        snap.warnings
                                            .iter()
                                            .enumerate()
                                            .map(|(ix, w)| render_warning_banner(ix, w)),
                                    ),
                                )
                            }),
                    )
                    .child(Scrollbar::vertical(&self.diag.summary_scroll)),
            )
            .into_any_element()
    }

    /// Second card of the Diagnostics split (Right in horizontal mode, Bottom in vertical mode):
    /// holds the Overview / DNS / Traceroute / TLS & Certs tabs and scrollable detail body.
    pub fn render_diag_detail_pane(&self, cx: &mut Context<Self>) -> AnyElement {
        let is_idle = matches!(self.diag.phase, DiagPhase::Idle)
            || (matches!(self.diag.phase, DiagPhase::Failed(_))
                && self.diag.snapshot.target.is_none());
        let snap = &self.diag.snapshot;
        let sub_tab = self.diag.sub_tab;
        let hops_count = snap.hops.len();
        let dns_count = snap.dns.as_ref().map(|d| d.records.len()).unwrap_or(0);
        let tab_label = |base: SharedString, count: usize| -> SharedString {
            if count > 0 {
                format!("{base} ({count})").into()
            } else {
                base
            }
        };

        v_flex()
            .id("diag-detail-pane")
            .debug_selector(|| "diag-detail-pane".into())
            .size_full()
            .min_h_0()
            .min_w_0()
            .child(
                TabBar::new("diag-subtabs")
                    .underline()
                    .small()
                    .px_3()
                    .selected_index(sub_tab.index())
                    .on_click(cx.listener(|this, ix: &usize, _, cx| {
                        this.diag.sub_tab = DiagSubTab::from_index(*ix);
                        this.diag.detail_scroll.set_offset(point(px(0.), px(0.)));
                        cx.notify();
                    }))
                    .child(Tab::new().label(tr!("diag.tab_overview")))
                    .child(Tab::new().label(tab_label(tr!("diag.tab_dns"), dns_count)))
                    .child(Tab::new().label(tab_label(tr!("diag.tab_route"), hops_count)))
                    .child(Tab::new().label(tr!("diag.tab_tls"))),
            )
            .child(if is_idle {
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .p_6()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(tr!("diag.detail_idle_hint"))
                    .into_any_element()
            } else {
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .child(
                        div()
                            .id("diag-tab-body")
                            .size_full()
                            .overflow_scroll()
                            .track_scroll(&self.diag.detail_scroll)
                            .p_4()
                            .child(match sub_tab {
                                DiagSubTab::Overview => render_overview_tab(snap, cx),
                                DiagSubTab::Dns => render_dns_tab(snap, cx),
                                DiagSubTab::Route => render_route_tab(snap, cx),
                                DiagSubTab::Tls => render_tls_tab(snap, cx),
                            }),
                    )
                    .child(Scrollbar::new(&self.diag.detail_scroll).axis(ScrollbarAxis::Both))
                    .into_any_element()
            })
            .into_any_element()
    }

    fn render_diag_empty(&self, cx: &mut Context<Self>) -> AnyElement {
        let failure = match &self.diag.phase {
            DiagPhase::Failed(err) => Some(err.clone()),
            _ => None,
        };
        let target_preview = self.url.read(cx).value().trim().to_string();
        v_flex()
            .id("diag-summary-pane")
            .debug_selector(|| "diag-summary-pane".into())
            .size_full()
            .min_h_0()
            .min_w_0()
            .items_center()
            .justify_center()
            .gap_3()
            .p_5()
            .child(
                Icon::new(IconName::Globe)
                    .size_6()
                    .text_color(cx.theme().muted_foreground),
            )
            .child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(tr!("diag.empty_title")),
            )
            .child(
                div()
                    .max_w(px(360.))
                    .text_center()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(tr!("diag.empty_desc")),
            )
            .when(!target_preview.is_empty(), |v| {
                v.child(
                    div()
                        .max_w_full()
                        .truncate()
                        .px_3()
                        .py_1()
                        .rounded(cx.theme().radius)
                        .bg(cx.theme().muted)
                        .text_xs()
                        .font_family(cx.theme().mono_font_family.clone())
                        .text_color(cx.theme().foreground)
                        .child(target_preview),
                )
            })
            .when_some(failure, |v, msg| {
                v.child(
                    div()
                        .text_center()
                        .text_xs()
                        .text_color(cx.theme().danger)
                        .child(msg),
                )
            })
            .child(
                Button::new("diag-empty-start")
                    .primary()
                    .small()
                    .icon(IconName::Play)
                    .label(tr!("diag.start"))
                    .accessibility_label(tr!("diag.start"))
                    .on_click(cx.listener(|this, _, _, cx| this.diag_start(cx))),
            )
            .into_any_element()
    }
}

fn summary_card(
    title: SharedString,
    value: SharedString,
    sub: SharedString,
    accent: Option<Hsla>,
    stacked: bool,
    cx: &App,
) -> Div {
    let base = v_flex()
        .p_2p5()
        .gap_1()
        .rounded(cx.theme().radius)
        .bg(cx.theme().muted.opacity(0.45))
        .border_1()
        .border_color(cx.theme().border);
    let base = if stacked {
        base.w_full().min_w_0()
    } else {
        base.flex_1().min_w(px(140.))
    };
    base.child(
        div()
            .text_xs()
            .text_color(cx.theme().muted_foreground)
            .child(title),
    )
    .child(
        div()
            .text_sm()
            .font_weight(FontWeight::SEMIBOLD)
            .truncate()
            .text_color(accent.unwrap_or(cx.theme().foreground))
            .child(value),
    )
    .child(
        div()
            .text_xs()
            .truncate()
            .text_color(cx.theme().muted_foreground)
            .child(sub),
    )
}

fn render_summary_strip(snap: &DiagSnapshot, stacked: bool, cx: &App) -> AnyElement {
    // 1. Egress / Proxy card
    let (egress_val, egress_sub, egress_accent) = match &snap.egress {
        Some(e) => {
            let val = if e.proxy_active {
                tr!("diag.proxy_active")
            } else {
                tr!("diag.proxy_direct")
            };
            let accent = if e.target_ip_tag == Some(IpClassTag::FakeIp) {
                Some(cx.theme().warning)
            } else {
                None
            };
            let sub = if let Some(tag) = e.target_ip_tag.and_then(ip_tag_label) {
                tag
            } else if let Some(v4) = e.local_ipv4 {
                SharedString::from(v4.to_string())
            } else if let Some(v6) = e.local_ipv6 {
                SharedString::from(v6.to_string())
            } else {
                SharedString::from("—")
            };
            (val, sub, accent)
        }
        None => (tr!("diag.probing"), SharedString::from("—"), None),
    };

    // 2. DNS card
    let (dns_val, dns_sub, dns_accent) = match &snap.dns {
        Some(d) if !d.system_ips.is_empty() => {
            let v4 = d.system_ips.iter().filter(|i| i.is_ipv4()).count();
            let v6 = d.system_ips.iter().filter(|i| i.is_ipv6()).count();
            let val: SharedString = format!("{} v4 · {} v6", v4, v6).into();
            let sub: SharedString = format!(
                "{:.0} ms · {}",
                d.system_elapsed.as_secs_f64() * 1000.0,
                d.system_ips[0]
            )
            .into();
            (val, sub, Some(cx.theme().success))
        }
        Some(d) if d.system_error.is_some() => (
            tr!("diag.failed"),
            SharedString::from(d.system_error.clone().unwrap_or_default()),
            Some(cx.theme().danger),
        ),
        _ => (tr!("diag.probing"), SharedString::from("—"), None),
    };

    // 3. Reachability / Latency card
    let (lat_val, lat_sub, lat_accent) = match &snap.reachability {
        Some(r) => {
            if let Some(best) = r.best_tcp() {
                let val: SharedString = format!(
                    "TCP :{} {}",
                    r.port,
                    best.avg_ms().map(format_ms).unwrap_or_else(|| "—".into())
                )
                .into();
                let sub: SharedString = match r.best_icmp().and_then(PingSummary::avg_ms) {
                    Some(ms) => format!("ICMP {}", format_ms(ms)).into(),
                    None => tr!("diag.loss_fmt", pct = format!("{:.0}", best.loss_pct())),
                };
                (val, sub, Some(cx.theme().success))
            } else {
                (
                    tr!("diag.unreachable"),
                    SharedString::from(format!("TCP :{}", r.port)),
                    Some(cx.theme().danger),
                )
            }
        }
        None => (tr!("diag.probing"), SharedString::from("—"), None),
    };

    // 4. TLS & Protocols card
    let (tls_val, tls_sub, tls_accent) = match &snap.tls {
        Some(t) => {
            let mut caps = Vec::new();
            if t.probe.tls13.is_supported() {
                caps.push("TLS 1.3");
            } else if t.probe.tls12.is_supported() {
                caps.push("TLS 1.2");
            }
            if t.probe.http2.is_supported() {
                caps.push("H2");
            }
            if t.http3.is_supported() {
                caps.push("H3");
            }
            if t.probe.post_quantum.is_supported() {
                caps.push("PQ");
            }
            let val: SharedString = if caps.is_empty() {
                tr!("diag.tls_unavailable")
            } else {
                caps.join(" · ").into()
            };
            let (sub, accent) = match t.cert_chain.first() {
                Some(leaf) if !leaf.info.warnings.is_empty() => (
                    cert_warning_label(leaf.info.warnings[0]),
                    Some(cx.theme().warning),
                ),
                Some(leaf) => {
                    let s = leaf
                        .days_remaining
                        .map(|d| tr!("diag.cert_days_left", days = d))
                        .unwrap_or_else(|| SharedString::from("OK"));
                    (s, Some(cx.theme().success))
                }
                None => (SharedString::from("—"), None),
            };
            (val, sub, accent)
        }
        None => {
            let skipped = snap.target.as_ref().is_some_and(|t| !t.tls_candidate);
            if skipped {
                (tr!("diag.tls_skipped"), SharedString::from("HTTP"), None)
            } else {
                (tr!("diag.probing"), SharedString::from("—"), None)
            }
        }
    };

    // 5. Traceroute card
    let (route_val, route_sub, route_accent) = if snap.trace_finished {
        if snap.trace_reached {
            let dest_rtt = snap
                .hops
                .values()
                .find(|h| h.reached_dest)
                .and_then(HopStat::avg_ms)
                .map(format_ms)
                .unwrap_or_else(|| "—".to_string());
            (
                tr!("diag.route_hops_reached", hops = snap.trace_total_hops),
                SharedString::from(dest_rtt),
                Some(cx.theme().success),
            )
        } else {
            (
                tr!("diag.route_incomplete", hops = snap.trace_total_hops),
                snap.trace_note
                    .clone()
                    .map(SharedString::from)
                    .unwrap_or_else(|| tr!("diag.route_dest_timeout")),
                Some(cx.theme().warning),
            )
        }
    } else {
        (
            tr!("diag.probing"),
            tr!("diag.route_hops_progress", count = snap.hops.len()),
            None,
        )
    };

    let container = if stacked {
        v_flex().w_full().gap_2()
    } else {
        h_flex().w_full().gap_2()
    };

    container
        .child(summary_card(
            tr!("diag.card_egress"),
            egress_val,
            egress_sub,
            egress_accent,
            stacked,
            cx,
        ))
        .child(summary_card(
            tr!("diag.card_dns"),
            dns_val,
            dns_sub,
            dns_accent,
            stacked,
            cx,
        ))
        .child(summary_card(
            tr!("diag.card_latency"),
            lat_val,
            lat_sub,
            lat_accent,
            stacked,
            cx,
        ))
        .child(summary_card(
            tr!("diag.card_tls"),
            tls_val,
            tls_sub,
            tls_accent,
            stacked,
            cx,
        ))
        .child(summary_card(
            tr!("diag.card_route"),
            route_val,
            route_sub,
            route_accent,
            stacked,
            cx,
        ))
        .into_any_element()
}

fn render_warning_banner(ix: usize, warning: &DiagWarning) -> AnyElement {
    let id = ("diag-warning", ix);
    match warning {
        DiagWarning::FakeIpDetected(ip) => {
            Alert::warning(id, tr!("diag.warn_fake_ip", ip = ip.to_string()))
                .banner()
                .xsmall()
                .into_any_element()
        }
        DiagWarning::CgnatOrTunDetected(ip) => {
            Alert::info(id, tr!("diag.warn_cgnat", ip = ip.to_string()))
                .banner()
                .xsmall()
                .into_any_element()
        }
        DiagWarning::DnsMismatch { .. } => Alert::warning(id, tr!("diag.warn_dns_mismatch"))
            .banner()
            .xsmall()
            .into_any_element(),
        DiagWarning::Ipv6Unreachable => Alert::warning(id, tr!("diag.warn_ipv6_unreachable"))
            .banner()
            .xsmall()
            .into_any_element(),
        DiagWarning::CertIssue(w) => Alert::warning(id, cert_warning_label(*w))
            .banner()
            .xsmall()
            .into_any_element(),
        DiagWarning::IntermediateRateLimited => Alert::info(id, tr!("diag.warn_rate_limited"))
            .banner()
            .xsmall()
            .into_any_element(),
    }
}

fn render_overview_tab(snap: &DiagSnapshot, cx: &App) -> AnyElement {
    let egress_box = if let Some(egress) = &snap.egress {
        v_flex()
            .gap_1p5()
            .p_3()
            .rounded(cx.theme().radius)
            .border_1()
            .border_color(cx.theme().border)
            .child(section_label(tr!("diag.section_egress"), cx))
            .child(kv_line(
                "egress-proxy",
                tr!("diag.label_proxy"),
                if egress.proxy_active {
                    egress
                        .proxy_summary
                        .clone()
                        .map(SharedString::from)
                        .unwrap_or_else(|| tr!("diag.proxy_active"))
                } else {
                    tr!("diag.proxy_direct")
                },
                cx,
            ))
            .child(kv_line(
                "egress-v4",
                tr!("diag.label_local_v4"),
                egress
                    .local_ipv4
                    .map(|ip| SharedString::from(ip.to_string()))
                    .unwrap_or_else(|| SharedString::from("—")),
                cx,
            ))
            .child(kv_line(
                "egress-v6",
                tr!("diag.label_local_v6"),
                egress
                    .local_ipv6
                    .map(|ip| SharedString::from(ip.to_string()))
                    .unwrap_or_else(|| SharedString::from("—")),
                cx,
            ))
            .child(
                div()
                    .pt_1()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(tr!("diag.proxy_bypass_note")),
            )
            .into_any_element()
    } else {
        div().into_any_element()
    };

    let reach_box = if let Some(reach) = &snap.reachability {
        render_reachability_box(reach, cx)
    } else {
        v_flex()
            .p_3()
            .rounded(cx.theme().radius)
            .border_1()
            .border_color(cx.theme().border)
            .child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(tr!("diag.probing")),
            )
            .into_any_element()
    };

    v_flex()
        .gap_3()
        .child(egress_box)
        .child(reach_box)
        .into_any_element()
}

fn render_reachability_box(reach: &ReachabilityReport, cx: &App) -> AnyElement {
    let row = |id: &'static str, label: &str, summary: Option<&PingSummary>| -> AnyElement {
        let Some(s) = summary else {
            return div().into_any_element();
        };
        let stats = match (s.min_ms(), s.avg_ms(), s.max_ms()) {
            (Some(min), Some(avg), Some(max)) => {
                let jitter = s
                    .jitter_ms()
                    .map(|j| format!(" · jitter {:.1} ms", j))
                    .unwrap_or_default();
                format!(
                    "{} / {} / {} (loss {:.0}%{jitter})",
                    format_ms(min),
                    format_ms(avg),
                    format_ms(max),
                    s.loss_pct()
                )
            }
            _ => s
                .last_error
                .clone()
                .unwrap_or_else(|| tr!("diag.unreachable").to_string()),
        };
        let ok = s.received > 0;
        h_flex()
            .id(id)
            .items_center()
            .justify_between()
            .gap_3()
            .py_1()
            .border_b_1()
            .border_color(cx.theme().border.opacity(0.6))
            .text_xs()
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(
                        div()
                            .w(px(88.))
                            .font_weight(FontWeight::MEDIUM)
                            .child(label.to_string()),
                    )
                    .child(
                        div()
                            .font_family(cx.theme().mono_font_family.clone())
                            .text_color(cx.theme().muted_foreground)
                            .child(s.ip.to_string()),
                    ),
            )
            .child(
                div()
                    .font_family(cx.theme().mono_font_family.clone())
                    .text_color(if ok {
                        cx.theme().success
                    } else {
                        cx.theme().danger
                    })
                    .child(stats),
            )
            .into_any_element()
    };

    v_flex()
        .gap_1p5()
        .p_3()
        .rounded(cx.theme().radius)
        .border_1()
        .border_color(cx.theme().border)
        .child(section_label(
            tr!("diag.section_reachability", port = reach.port),
            cx,
        ))
        .child(row("reach-tcp4", "TCP IPv4", reach.tcp_v4.as_ref()))
        .child(row("reach-tcp6", "TCP IPv6", reach.tcp_v6.as_ref()))
        .child(row("reach-icmp4", "ICMP IPv4", reach.icmp_v4.as_ref()))
        .child(row("reach-icmp6", "ICMP IPv6", reach.icmp_v6.as_ref()))
        .into_any_element()
}

fn render_dns_tab(snap: &DiagSnapshot, cx: &App) -> AnyElement {
    let Some(dns) = &snap.dns else {
        return div()
            .text_xs()
            .text_color(cx.theme().muted_foreground)
            .child(tr!("diag.probing"))
            .into_any_element();
    };

    let compare = render_dns_compare_card(dns, cx);

    let records_table = v_flex()
        .gap_1p5()
        .p_3()
        .rounded(cx.theme().radius)
        .border_1()
        .border_color(cx.theme().border)
        .child(
            h_flex()
                .justify_between()
                .items_center()
                .child(section_label(tr!("diag.section_dns_records"), cx))
                .when_some(dns.records_source.clone(), |h, src| {
                    h.child(
                        div()
                            .text_xs()
                            .font_family(cx.theme().mono_font_family.clone())
                            .text_color(cx.theme().muted_foreground)
                            .child(format!("@{src}")),
                    )
                }),
        )
        .when(dns.records.is_empty(), |v| {
            v.child(
                div()
                    .py_2()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(tr!("diag.no_records")),
            )
        })
        .children(dns.records.iter().enumerate().map(|(ix, rec)| {
            h_flex()
                .id(("dns-rec", ix))
                .items_start()
                .gap_3()
                .py_1()
                .border_b_1()
                .border_color(cx.theme().border.opacity(0.6))
                .text_xs()
                .child(
                    div()
                        .w(px(56.))
                        .flex_none()
                        .font_weight(FontWeight::SEMIBOLD)
                        .font_family(cx.theme().mono_font_family.clone())
                        .text_color(crate::theme::accent_foreground(cx))
                        .child(rec.record_type.label()),
                )
                .child(
                    div()
                        .w(px(190.))
                        .flex_none()
                        .min_w_0()
                        .font_family(cx.theme().mono_font_family.clone())
                        .text_color(cx.theme().muted_foreground)
                        .child(SelectableText::new(("dns-name", ix), rec.name.clone())),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .font_family(cx.theme().mono_font_family.clone())
                        .child(SelectableText::new(("dns-val", ix), rec.value.clone())),
                )
                .child(
                    div()
                        .w(px(56.))
                        .flex_none()
                        .text_right()
                        .font_family(cx.theme().mono_font_family.clone())
                        .text_color(cx.theme().muted_foreground)
                        .child(format!("{}s", rec.ttl)),
                )
        }));

    v_flex()
        .gap_3()
        .child(compare)
        .child(records_table)
        .into_any_element()
}

fn render_dns_compare_card(dns: &DnsReport, cx: &App) -> AnyElement {
    let sys_ips = if dns.system_ips.is_empty() {
        dns.system_error.clone().unwrap_or_else(|| "—".to_string())
    } else {
        dns.system_ips
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(", ")
    };
    let pub_ips = if dns.public_ips.is_empty() {
        dns.public_error.clone().unwrap_or_else(|| "—".to_string())
    } else {
        dns.public_ips
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(", ")
    };

    v_flex()
        .gap_1p5()
        .p_3()
        .rounded(cx.theme().radius)
        .border_1()
        .border_color(cx.theme().border)
        .child(section_label(tr!("diag.section_dns_compare"), cx))
        .child(kv_line(
            "dns-sys",
            tr!(
                "diag.label_system_dns",
                ms = format!("{:.0}", dns.system_elapsed.as_secs_f64() * 1000.0)
            ),
            SharedString::from(sys_ips),
            cx,
        ))
        .child(kv_line(
            "dns-pub",
            tr!(
                "diag.label_public_dns",
                server = dns.public_dns_server.clone()
            ),
            SharedString::from(pub_ips),
            cx,
        ))
        .into_any_element()
}

fn render_route_tab(snap: &DiagSnapshot, cx: &App) -> AnyElement {
    if snap.hops.is_empty() {
        return div()
            .text_xs()
            .text_color(cx.theme().muted_foreground)
            .child(if snap.trace_finished {
                snap.trace_note
                    .clone()
                    .map(SharedString::from)
                    .unwrap_or_else(|| tr!("diag.route_empty"))
            } else {
                tr!("diag.probing")
            })
            .into_any_element();
    }

    let max_avg = snap
        .hops
        .values()
        .filter_map(HopStat::avg_ms)
        .fold(1.0f64, f64::max);

    let header = h_flex()
        .items_center()
        .gap_3()
        .pb_1p5()
        .border_b_1()
        .border_color(cx.theme().border)
        .text_xs()
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(cx.theme().muted_foreground)
        .child(div().w(px(32.)).child("#"))
        .child(div().flex_1().min_w_0().child(tr!("diag.col_hop_node")))
        .child(div().w(px(58.)).text_right().child(tr!("diag.col_loss")))
        .child(div().w(px(160.)).text_right().child(tr!("diag.col_rtt")))
        .child(div().w(px(96.)).child(tr!("diag.col_bar")));

    v_flex()
        .gap_1()
        .p_3()
        .rounded(cx.theme().radius)
        .border_1()
        .border_color(cx.theme().border)
        .child(header)
        .children(snap.hops.values().map(|hop| {
            let unanswered = hop.ips.is_empty();
            let node_text: String = if unanswered {
                "*".to_string()
            } else {
                hop.ips
                    .iter()
                    .map(|ip| match hop.hostnames.get(ip) {
                        Some(host) => format!("{host} ({ip})"),
                        None => ip.to_string(),
                    })
                    .collect::<Vec<_>>()
                    .join(" / ")
            };
            let tag_text = hop.ip_tag.and_then(ip_tag_label);
            let loss = hop.loss_pct();
            let loss_color = if loss >= 50.0 {
                cx.theme().warning
            } else if loss > 0.0 {
                cx.theme().muted_foreground
            } else {
                cx.theme().success
            };
            let rtt_text = match (hop.min_ms(), hop.avg_ms(), hop.max_ms()) {
                (Some(min), Some(avg), Some(max)) => {
                    format!("{:.1} / {:.1} / {:.1} ms", min, avg, max)
                }
                _ => "*".to_string(),
            };
            let bar_frac = hop
                .avg_ms()
                .map(|avg| ((avg / max_avg) as f32).clamp(0.06, 1.0))
                .unwrap_or(0.0);
            let bar_color = if hop.reached_dest {
                cx.theme().success
            } else {
                cx.theme().primary
            };

            h_flex()
                .id(("hop-row", hop.ttl as usize))
                .items_center()
                .gap_3()
                .py_1()
                .border_b_1()
                .border_color(cx.theme().border.opacity(0.5))
                .text_xs()
                .child(
                    div()
                        .w(px(32.))
                        .font_family(cx.theme().mono_font_family.clone())
                        .text_color(if hop.reached_dest {
                            cx.theme().success
                        } else {
                            cx.theme().muted_foreground
                        })
                        .font_weight(if hop.reached_dest {
                            FontWeight::SEMIBOLD
                        } else {
                            FontWeight::NORMAL
                        })
                        .child(hop.ttl.to_string()),
                )
                .child(
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .gap_1p5()
                        .items_center()
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .font_family(cx.theme().mono_font_family.clone())
                                .text_color(if unanswered {
                                    cx.theme().muted_foreground
                                } else {
                                    cx.theme().foreground
                                })
                                .child(SelectableText::new(
                                    ("hop-ip", hop.ttl as usize),
                                    node_text,
                                )),
                        )
                        .when_some(tag_text, |h, label| {
                            h.child(Tag::secondary().outline().xsmall().child(label))
                        }),
                )
                .child(
                    div()
                        .w(px(58.))
                        .text_right()
                        .font_family(cx.theme().mono_font_family.clone())
                        .text_color(loss_color)
                        .child(format!("{loss:.0}%")),
                )
                .child(
                    div()
                        .w(px(160.))
                        .text_right()
                        .font_family(cx.theme().mono_font_family.clone())
                        .text_color(if unanswered {
                            cx.theme().muted_foreground
                        } else {
                            cx.theme().foreground
                        })
                        .child(rtt_text),
                )
                .child(
                    div()
                        .w(px(96.))
                        .h(px(6.))
                        .rounded_full()
                        .bg(cx.theme().muted)
                        .when(bar_frac > 0.0, |d| {
                            d.child(
                                div()
                                    .h_full()
                                    .w(relative(bar_frac))
                                    .rounded_full()
                                    .bg(bar_color),
                            )
                        }),
                )
        }))
        .into_any_element()
}

fn render_tls_tab(snap: &DiagSnapshot, cx: &App) -> AnyElement {
    let Some(tls) = &snap.tls else {
        let skipped = snap.target.as_ref().is_some_and(|t| !t.tls_candidate);
        return div()
            .text_xs()
            .text_color(cx.theme().muted_foreground)
            .child(if skipped {
                tr!("diag.tls_not_applicable")
            } else {
                tr!("diag.probing")
            })
            .into_any_element();
    };

    render_tls_details(tls, cx)
}

fn render_tls_details(tls: &TlsDiagReport, cx: &App) -> AnyElement {
    let proto_row = |id: &'static str, name: SharedString, outcome: &ProbeOutcome| -> AnyElement {
        let (badge_text, detail, color) = match outcome {
            ProbeOutcome::Supported(d) => (tr!("diag.supported"), d.clone(), cx.theme().success),
            ProbeOutcome::Unsupported(d) => (
                tr!("diag.unsupported"),
                d.clone(),
                cx.theme().muted_foreground,
            ),
            ProbeOutcome::Failed(d) => (tr!("diag.failed"), d.clone(), cx.theme().danger),
        };
        h_flex()
            .id(id)
            .items_center()
            .justify_between()
            .gap_3()
            .py_1()
            .border_b_1()
            .border_color(cx.theme().border.opacity(0.6))
            .text_xs()
            .child(
                div()
                    .w(px(180.))
                    .font_weight(FontWeight::MEDIUM)
                    .child(name),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .font_family(cx.theme().mono_font_family.clone())
                    .text_color(cx.theme().muted_foreground)
                    .child(detail),
            )
            .child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(color)
                    .child(badge_text),
            )
            .into_any_element()
    };

    let matrix = v_flex()
        .gap_1()
        .p_3()
        .rounded(cx.theme().radius)
        .border_1()
        .border_color(cx.theme().border)
        .child(section_label(tr!("diag.section_protocols"), cx))
        .child(proto_row(
            "tls-13",
            SharedString::from("TLS 1.3"),
            &tls.probe.tls13,
        ))
        .child(proto_row(
            "tls-12",
            SharedString::from("TLS 1.2"),
            &tls.probe.tls12,
        ))
        .child(proto_row(
            "tls-pq",
            tr!("diag.proto_pq"),
            &tls.probe.post_quantum,
        ))
        .child(proto_row(
            "tls-h2",
            SharedString::from("HTTP/2 (ALPN)"),
            &tls.probe.http2,
        ))
        .child(proto_row(
            "tls-h3",
            SharedString::from("HTTP/3 (QUIC)"),
            &tls.http3,
        ));

    let certs = v_flex()
        .gap_2()
        .child(section_label(tr!("diag.section_cert_chain"), cx))
        .when(tls.cert_chain.is_empty(), |v| {
            v.child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(tr!("diag.no_certs")),
            )
        })
        .children(
            tls.cert_chain
                .iter()
                .map(|entry| render_cert_card(entry, cx)),
        );

    v_flex()
        .gap_3()
        .child(matrix)
        .child(certs)
        .into_any_element()
}

fn render_cert_card(entry: &CertChainEntry, cx: &App) -> AnyElement {
    let role = if entry.depth == 0 {
        tr!("diag.cert_leaf")
    } else {
        tr!("diag.cert_chain_idx", index = entry.depth + 1)
    };
    let validity_extra = entry
        .days_remaining
        .map(|d| format!(" · {}", tr!("diag.cert_days_left", days = d)))
        .unwrap_or_default();
    let san = if entry.info.san.is_empty() {
        "—".to_string()
    } else {
        entry.info.san.join(", ")
    };

    v_flex()
        .id(("cert-card", entry.depth))
        .gap_1()
        .p_3()
        .rounded(cx.theme().radius)
        .border_1()
        .border_color(cx.theme().border)
        .child(
            h_flex()
                .justify_between()
                .items_center()
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(role),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(format!("{}{}", entry.info.not_after, validity_extra)),
                ),
        )
        .child(kv_line(
            ("cert-subj", entry.depth),
            tr!("diag.cert_subject"),
            SharedString::from(entry.info.subject.clone()),
            cx,
        ))
        .child(kv_line(
            ("cert-iss", entry.depth),
            tr!("diag.cert_issuer"),
            SharedString::from(entry.info.issuer.clone()),
            cx,
        ))
        .child(kv_line(
            ("cert-san", entry.depth),
            SharedString::from("SAN"),
            SharedString::from(san),
            cx,
        ))
        .child(kv_line(
            ("cert-sha", entry.depth),
            SharedString::from("SHA-256"),
            SharedString::from(entry.info.sha256_fingerprint.clone()),
            cx,
        ))
        .into_any_element()
}

fn kv_line(
    id: impl Into<ElementId>,
    label: SharedString,
    value: SharedString,
    cx: &App,
) -> AnyElement {
    let id = id.into();
    h_flex()
        .id(id.clone())
        .items_start()
        .gap_3()
        .text_xs()
        .child(
            div()
                .w(px(140.))
                .flex_none()
                .text_color(cx.theme().muted_foreground)
                .child(label),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .font_family(cx.theme().mono_font_family.clone())
                .child(SelectableText::new(id, value)),
        )
        .into_any_element()
}
