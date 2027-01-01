//! 响应区的「Headers」「高级信息」两页，以及页签上方的时间轴条。
//!
//! Headers：整页滚动的响应头 KV 列表（左键右值、支持拖选复制与单行/全部复制）。
//! 高级信息：连接（新建/复用、远端、协议、最终 URL、跳转链、Alt-Svc 提示）、
//! 连接安全（真实协商的 TLS 参数 + 主动检测）、证书。

use getcat_core::dns::{DnsDetails, DnsSource};
use getcat_core::http::{HstsInfo, HstsStatus, ProbeOutcome, ProbeReport, TlsDetails};
use getcat_core::tls::CertificateInfo;
use gpui_kit::base::{Accordion, AccordionTrigger, MotionReveal, SelectableText};
use gpui_kit::component::{
    ActiveTheme, Icon, IconName, Sizable, alert::Alert, button::Button, clipboard::Clipboard,
    h_flex, scroll::Scrollbar, tag::Tag, tooltip::Tooltip, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, Context, DefiniteLength, ElementId, FontWeight, InteractiveElement,
    IntoElement, ParentElement, Role, SharedString, StatefulInteractiveElement, Styled, Window,
    div, percentage, px, rems,
};

use crate::i18n::tr;
use crate::state::request_tab::{ProbeState, RequestTab};
use crate::state::response::{ResponseState, ResponseView};
use crate::state::settings;
use crate::ui::format_duration;
use crate::ui::response_pane::empty_state;
use crate::ui::text::cert_warning_label;
use crate::ui::timeline_view::render_timeline;

/// Headers 左侧名称列宽度（px）。
const HEADER_NAME_WIDTH: f32 = 220.;
/// 行内悬浮复制按钮靠 group hover 显示；gpui 的 group 边界按名字入栈，同名跨行也只匹配当前行。
const HEADER_ROW_GROUP: &str = "response-header-row";

/// 单调递增的 `document_order` 分配器：让同页内跨行/跨区块拖选按阅读顺序拼接。
pub(crate) struct SelectableOrder(u64);

impl SelectableOrder {
    pub(crate) fn new() -> Self {
        Self(0)
    }

    pub(crate) fn next(&mut self) -> u64 {
        let cur = self.0;
        self.0 += 1;
        cur
    }
}

/// 紧凑可选中 KV 行（自定义值元素版本）。
///
/// 字号统一跟随设置里的 `mono_font_size`，标签与值都走窗口级选择引擎；
/// 行宽 `w_full()` + 值列 `flex_1().min_w_0()` 确保超长无空格字符串（URL、指纹、base64）
/// 按字符边界折行而不是横向溢出。
fn kv_row_custom(
    id: &'static str,
    label_width: DefiniteLength,
    label: SharedString,
    label_order: u64,
    value: AnyElement,
    cx: &App,
) -> AnyElement {
    h_flex()
        .w_full()
        .items_start()
        .gap_3()
        .text_size(cx.theme().mono_font_size)
        .child(
            div()
                .w(label_width)
                .flex_none()
                .min_w_0()
                .text_color(cx.theme().muted_foreground)
                .child(SelectableText::new((id, 0usize), label).document_order(label_order)),
        )
        .child(div().flex_1().min_w_0().child(value))
        .into_any_element()
}

/// 紧凑可选中 KV 行（纯文本值版本；`mono_value` 为 true 时值列使用等宽字体）。
pub(crate) fn kv_row(
    id: &'static str,
    label_width: DefiniteLength,
    label: impl Into<SharedString>,
    value: impl Into<SharedString>,
    mono_value: bool,
    order: &mut SelectableOrder,
    cx: &App,
) -> AnyElement {
    kv_row_inner(
        id,
        label_width,
        label.into(),
        value.into(),
        mono_value,
        order,
        cx,
    )
}

fn kv_row_inner(
    id: &'static str,
    label_width: DefiniteLength,
    label: SharedString,
    value: SharedString,
    mono_value: bool,
    order: &mut SelectableOrder,
    cx: &App,
) -> AnyElement {
    let label_order = order.next();
    let value_order = order.next();
    let value_el = div()
        .w_full()
        .min_w_0()
        .when(mono_value, |d| {
            d.font_family(cx.theme().mono_font_family.clone())
        })
        .child(SelectableText::new((id, 1usize), value).document_order(value_order))
        .into_any_element();
    kv_row_custom(id, label_width, label, label_order, value_el, cx)
}

/// 一节的小标题（支持拖选）。
fn section_title(
    id: &'static str,
    text: impl Into<SharedString>,
    order: &mut SelectableOrder,
    cx: &App,
) -> AnyElement {
    div()
        .text_xs()
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(cx.theme().muted_foreground)
        .child(SelectableText::new(id, text).document_order(order.next()))
        .into_any_element()
}

fn header_value<'a>(view: &'a ResponseView, name: &str) -> Option<&'a str> {
    view.meta
        .headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

/// 响应头宣告了 HTTP/3（`Alt-Svc: h3=...`），而这次不是走的 HTTP/3。
fn advertises_h3(view: &ResponseView) -> bool {
    view.meta.http_version.as_deref() != Some("HTTP/3")
        && header_value(view, "alt-svc").is_some_and(|v| {
            v.split(',').any(|entry| {
                entry.trim_start().starts_with("h3=") || entry.trim_start().starts_with("h3-")
            })
        })
}

fn dash() -> String {
    "—".to_string()
}

/// Renders DNS resolution telemetry inside Advanced Info → Connection.
fn dns_rows(
    dns: &DnsDetails,
    label_w: DefiniteLength,
    order: &mut SelectableOrder,
    cx: &App,
) -> AnyElement {
    let muted = cx.theme().muted_foreground;
    let mono = cx.theme().mono_font_family.clone();
    let success = cx.theme().success;
    let primary_label_order = order.next();

    let primary_value: AnyElement = match &dns.source {
        DnsSource::Custom {
            server,
            server_ip,
            protocol,
            failed_attempts,
        } => {
            let mut line = server.clone();
            if let Some(ip) = server_ip
                && !server.contains(ip.as_str())
            {
                line.push_str(&format!(" ({ip})"));
            }
            if !dns.from_cache && !dns.duration.is_zero() {
                line.push_str(&format!(" · {}", format_duration(dns.duration)));
            }
            let val_order = order.next();
            let proto_tag = if protocol.is_encrypted() {
                Tag::custom(success, success, success)
                    .outline()
                    .xsmall()
                    .child(protocol.label())
            } else {
                Tag::secondary().xsmall().child(protocol.label())
            };
            let fallback_el = (!failed_attempts.is_empty()).then(|| {
                let summary = failed_attempts
                    .iter()
                    .map(|(srv, err)| format!("{srv} ({err})"))
                    .collect::<Vec<_>>()
                    .join("; ");
                let fb_order = order.next();
                div().text_xs().text_color(muted).child(
                    SelectableText::new(
                        "adv-dns-fallback",
                        tr!("adv.dns_fallback_note", attempts = summary),
                    )
                    .document_order(fb_order),
                )
            });
            v_flex()
                .w_full()
                .min_w_0()
                .gap_1()
                .child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .gap_1p5()
                        .items_center()
                        .flex_wrap()
                        .child(proto_tag)
                        .when(dns.from_cache, |h| {
                            h.child(Tag::secondary().xsmall().child(tr!("adv.dns_cached_tag")))
                        })
                        .child(div().min_w_0().font_family(mono.clone()).child(
                            SelectableText::new("adv-dns-server", line).document_order(val_order),
                        )),
                )
                .when_some(fallback_el, |v, el| v.child(el))
                .into_any_element()
        }
        DnsSource::System { os_servers } => {
            let mut summary = tr!("adv.dns_system").to_string();
            if !dns.duration.is_zero() {
                summary.push_str(&format!(" · {}", format_duration(dns.duration)));
            }
            let val_order = order.next();
            let os_note = (!os_servers.is_empty()).then(|| {
                let note_order = order.next();
                let tip = tr!("adv.dns_system_tooltip");
                div()
                    .id("adv-dns-os-configured")
                    .text_xs()
                    .font_family(mono.clone())
                    .text_color(muted)
                    .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                    .child(
                        SelectableText::new(
                            "adv-dns-os-list",
                            tr!("adv.dns_system_configured", servers = os_servers.join(", ")),
                        )
                        .document_order(note_order),
                    )
            });
            v_flex()
                .w_full()
                .min_w_0()
                .gap_0p5()
                .child(SelectableText::new("adv-dns-sys", summary).document_order(val_order))
                .when_some(os_note, |v, note| v.child(note))
                .into_any_element()
        }
        DnsSource::StaticOverride { rule } => {
            let val_order = order.next();
            h_flex()
                .w_full()
                .min_w_0()
                .gap_1p5()
                .items_center()
                .flex_wrap()
                .child(
                    Tag::secondary()
                        .xsmall()
                        .child(tr!("adv.dns_static_override")),
                )
                .child(div().min_w_0().font_family(mono.clone()).child(
                    SelectableText::new("adv-dns-override", rule.clone()).document_order(val_order),
                ))
                .into_any_element()
        }
        DnsSource::ProxyRemote { proxy } => {
            let val_order = order.next();
            h_flex()
                .w_full()
                .min_w_0()
                .gap_1p5()
                .items_center()
                .flex_wrap()
                .child(Tag::secondary().xsmall().child(tr!("adv.dns_proxy_remote")))
                .child(div().min_w_0().font_family(mono.clone()).child(
                    SelectableText::new("adv-dns-proxy", proxy.clone()).document_order(val_order),
                ))
                .into_any_element()
        }
        DnsSource::DirectIp => {
            let val_order = order.next();
            SelectableText::new("adv-dns-direct", tr!("adv.dns_direct_ip"))
                .document_order(val_order)
                .into_any_element()
        }
        DnsSource::UnixSocket => {
            let val_order = order.next();
            SelectableText::new("adv-dns-unix", tr!("adv.dns_unix_socket"))
                .document_order(val_order)
                .into_any_element()
        }
    };

    let show_ips = !dns.resolved_ips.is_empty()
        && matches!(
            dns.source,
            DnsSource::Custom { .. } | DnsSource::System { .. } | DnsSource::StaticOverride { .. }
        );
    let ips_row = show_ips.then(|| {
        let mut text = dns.resolved_ips.join(", ");
        if let Some(ttl) = dns.ttl_secs {
            text.push_str(&format!(" ({})", tr!("adv.dns_ttl", secs = ttl)));
        }
        kv_row(
            "adv-dns-ips",
            label_w,
            tr!("adv.dns_resolved_ips"),
            text,
            true,
            order,
            cx,
        )
    });

    let earlier_note = dns.from_earlier_connection.then(|| {
        let earlier_order = order.next();
        div().text_xs().text_color(muted).child(
            SelectableText::new("adv-dns-earlier", tr!("adv.dns_earlier_connection"))
                .document_order(earlier_order),
        )
    });

    v_flex()
        .w_full()
        .gap_1()
        .child(kv_row_custom(
            "adv-dns",
            label_w,
            tr!("adv.dns"),
            primary_label_order,
            primary_value,
            cx,
        ))
        .when_some(ips_row, |v, row| v.child(row))
        .when_some(earlier_note, |v, note| v.child(note))
        .into_any_element()
}

/// TLS 参数三行 + 后量子标记。
fn tls_rows(tls: &TlsDetails, order: &mut SelectableOrder, cx: &App) -> AnyElement {
    let label_w: DefiniteLength = rems(8.).into();
    let success = cx.theme().success;
    let kx_label_order = order.next();
    let kx_val_order = order.next();
    let kx_value: AnyElement = h_flex()
        .w_full()
        .min_w_0()
        .gap_2()
        .items_center()
        .flex_wrap()
        .child(
            div()
                .min_w_0()
                .font_family(cx.theme().mono_font_family.clone())
                .child(
                    SelectableText::new("tls-kx-val", tls.key_exchange.clone())
                        .document_order(kx_val_order),
                ),
        )
        .child(if tls.post_quantum {
            Tag::custom(success, success, success)
                .outline()
                .xsmall()
                .child(tr!("security.pq_tag"))
                .into_any_element()
        } else {
            let classic_order = order.next();
            div()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(
                    SelectableText::new("tls-kx-classic", tr!("security.classic_tag"))
                        .document_order(classic_order),
                )
                .into_any_element()
        })
        .into_any_element();

    v_flex()
        .gap_1()
        .child(kv_row(
            "tls-version",
            label_w,
            tr!("security.tls_version"),
            tls.version.clone(),
            true,
            order,
            cx,
        ))
        .child(kv_row(
            "tls-cipher",
            label_w,
            tr!("security.cipher_suite"),
            tls.cipher_suite.clone(),
            true,
            order,
            cx,
        ))
        .child(kv_row_custom(
            "tls-kx",
            label_w,
            tr!("security.key_exchange"),
            kx_label_order,
            kx_value,
            cx,
        ))
        .into_any_element()
}

fn probe_row(
    ix: usize,
    label: SharedString,
    outcome: &ProbeOutcome,
    order: &mut SelectableOrder,
    cx: &App,
) -> AnyElement {
    let (text, detail, color) = match outcome {
        ProbeOutcome::Supported(d) => (tr!("security.supported"), d.clone(), cx.theme().success),
        ProbeOutcome::Unsupported(d) => {
            (tr!("security.unsupported"), d.clone(), cx.theme().warning)
        }
        ProbeOutcome::Failed(d) => (
            tr!("security.unknown"),
            d.clone(),
            cx.theme().muted_foreground,
        ),
    };
    let tip: SharedString = detail.clone().into();
    let label_order = order.next();
    let status_order = order.next();
    let detail_order = (outcome.is_supported() && !detail.is_empty()).then(|| order.next());
    h_flex()
        .id(("probe-row", ix))
        .w_full()
        .gap_3()
        .items_start()
        .text_size(cx.theme().mono_font_size)
        .when(!tip.is_empty(), |h| {
            h.tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
        })
        .child(
            div()
                .w(rems(8.))
                .flex_none()
                .min_w_0()
                .text_color(cx.theme().muted_foreground)
                .child(SelectableText::new(("probe-label", ix), label).document_order(label_order)),
        )
        .child(
            div().flex_none().text_color(color).child(
                SelectableText::new(("probe-status", ix), text).document_order(status_order),
            ),
        )
        // 支持时附上协商到的细节（套件 / 组 / ALPN）；不支持的原因放悬停提示，免得一长串错误挤满一行
        .when_some(detail_order, |h, d_order| {
            h.child(
                div()
                    .flex_1()
                    .min_w_0()
                    .font_family(cx.theme().mono_font_family.clone())
                    .text_color(cx.theme().muted_foreground)
                    .child(
                        SelectableText::new(("probe-detail", ix), detail).document_order(d_order),
                    ),
            )
        })
        .into_any_element()
}

fn probe_report(report: &ProbeReport, order: &mut SelectableOrder, cx: &App) -> AnyElement {
    v_flex()
        .gap_1()
        .child(probe_row(0, "TLS 1.2".into(), &report.tls12, order, cx))
        .child(probe_row(1, "TLS 1.3".into(), &report.tls13, order, cx))
        .child(probe_row(
            2,
            tr!("security.probe_pq"),
            &report.post_quantum,
            order,
            cx,
        ))
        .child(probe_row(3, "HTTP/2".into(), &report.http2, order, cx))
        .child(
            div()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(
                    SelectableText::new(
                        "probe-target",
                        tr!("security.probe_target", target = report.target.clone()),
                    )
                    .document_order(order.next()),
                ),
        )
        .into_any_element()
}

/// 「高级信息」里的证书一节：体检结论在前，证书原文字段在后。
///
/// 字段值一律原样展示（主体、颁发者、SAN 都是证书里的原文），只有体检结论
/// 是我们下的判断、需要翻译——与 `ui::text` 的规则一致。
fn render_certificate(info: &CertificateInfo, order: &mut SelectableOrder, cx: &App) -> AnyElement {
    let label_w: DefiniteLength = rems(8.).into();
    let san = if info.san.is_empty() {
        tr!("cert.san_empty").to_string()
    } else {
        info.san.join("\n")
    };
    let rows = v_flex()
        .gap_1()
        .child(kv_row(
            "cert-subject",
            label_w,
            tr!("cert.subject"),
            info.subject.clone(),
            true,
            order,
            cx,
        ))
        .child(kv_row(
            "cert-issuer",
            label_w,
            tr!("cert.issuer"),
            info.issuer.clone(),
            true,
            order,
            cx,
        ))
        .child(kv_row(
            "cert-not-before",
            label_w,
            tr!("cert.not_before"),
            info.not_before.clone(),
            true,
            order,
            cx,
        ))
        .child(kv_row(
            "cert-not-after",
            label_w,
            tr!("cert.not_after"),
            info.not_after.clone(),
            true,
            order,
            cx,
        ))
        .child(kv_row(
            "cert-san",
            label_w,
            tr!("cert.san"),
            san,
            true,
            order,
            cx,
        ))
        .child(kv_row(
            "cert-serial",
            label_w,
            tr!("cert.serial"),
            info.serial.clone(),
            true,
            order,
            cx,
        ))
        .child(kv_row(
            "cert-sig-alg",
            label_w,
            tr!("cert.signature_algorithm"),
            info.signature_algorithm.clone(),
            true,
            order,
            cx,
        ))
        .child(kv_row(
            "cert-fingerprint",
            label_w,
            tr!("cert.fingerprint"),
            info.sha256_fingerprint.clone(),
            true,
            order,
            cx,
        ));

    v_flex()
        .gap_3()
        .children(
            info.warnings.iter().enumerate().map(|(ix, w)| {
                Alert::warning(("cert-warning", ix), cert_warning_label(*w)).xsmall()
            }),
        )
        .child(rows)
        .into_any_element()
}

fn render_hsts(
    hsts: &HstsInfo,
    label_w: DefiniteLength,
    order: &mut SelectableOrder,
    cx: &App,
) -> AnyElement {
    let status = match hsts.status {
        HstsStatus::Missing => tr!("security.hsts_missing"),
        HstsStatus::Insecure => tr!("security.hsts_insecure"),
        HstsStatus::IpAddress => tr!("security.hsts_ip_address"),
        HstsStatus::Invalid => tr!("security.hsts_invalid"),
        HstsStatus::Clear => tr!("security.hsts_clear"),
        HstsStatus::Declared {
            max_age,
            include_subdomains,
            preload,
        } => {
            let lifetime = tr!("security.hsts_declared", seconds = max_age);
            let scope = if include_subdomains {
                tr!("security.hsts_subdomains")
            } else {
                tr!("security.hsts_host_only")
            };
            let preload = if preload {
                tr!("security.hsts_preload")
            } else {
                tr!("security.hsts_no_preload")
            };
            format!("{lifetime} · {scope} · {preload}").into()
        }
    };
    v_flex()
        .gap_1()
        .child(kv_row(
            "adv-hsts",
            label_w,
            tr!("security.hsts"),
            status,
            false,
            order,
            cx,
        ))
        .when_some(hsts.raw.as_deref(), |d, raw| {
            d.child(kv_row(
                "adv-hsts-raw",
                label_w,
                tr!("security.hsts_header"),
                if raw.is_empty() {
                    tr!("security.hsts_empty")
                } else {
                    SharedString::from(raw.to_owned())
                },
                true,
                order,
                cx,
            ))
        })
        .when(hsts.multiple_headers, |d| {
            d.child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(
                        SelectableText::new("adv-hsts-multiple", tr!("security.hsts_multiple"))
                            .document_order(order.next()),
                    ),
            )
        })
        .into_any_element()
}

impl RequestTab {
    /// 时间轴条：有时间轴（进行中 / 完成 / 失败）才出现。
    pub(crate) fn render_timeline_strip(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let timeline = self.response.timeline()?;
        let now = match &self.response {
            ResponseState::InFlight { started, .. } => Some(started.elapsed()),
            _ => None,
        };
        let remote = match &self.response {
            ResponseState::Done { view, .. } => view
                .meta
                .connection
                .as_ref()
                .and_then(|c| c.remote_addr.clone())
                .map(SharedString::from),
            _ => None,
        };
        let expanded = settings::current(cx).timeline_expanded;
        let tab_id = cx.entity_id().as_u64();
        Some(render_timeline(
            tab_id,
            timeline,
            now,
            expanded,
            remote,
            cx.listener(|this, _, _, cx| this.toggle_timeline(cx)),
            window,
            cx,
        ))
    }

    /// 「Headers」页：整页滚动的响应头 KV 列表（左键右值，支持拖选复制与单行复制）。
    pub(crate) fn render_headers(&self, view: &ResponseView, cx: &mut Context<Self>) -> AnyElement {
        if view.header_rows.is_empty() {
            return empty_state(tr!("response.empty_headers"), cx);
        }
        let muted = cx.theme().muted_foreground;
        let rows = view
            .header_rows
            .iter()
            .enumerate()
            .map(|(ix, (name, value))| {
                h_flex()
                    .id(("response-header-row", ix))
                    .relative()
                    .w_full()
                    .items_start()
                    .gap_3()
                    .py_0p5()
                    .pr_8()
                    .group(HEADER_ROW_GROUP)
                    .child(
                        div()
                            .w(px(HEADER_NAME_WIDTH))
                            .flex_none()
                            .min_w_0()
                            .text_color(muted)
                            .child(
                                SelectableText::new(("header-name", ix), name.clone())
                                    .document_order(2 * ix as u64),
                            ),
                    )
                    .child(
                        div().flex_1().min_w_0().child(
                            SelectableText::new(("header-value", ix), value.clone())
                                .document_order(2 * ix as u64 + 1),
                        ),
                    )
                    // 悬浮才出现的单行复制：`Name: value`
                    .child(
                        div()
                            .absolute()
                            .right_0()
                            .top_0()
                            .invisible()
                            .group_hover(HEADER_ROW_GROUP, |s| s.visible())
                            .child(
                                Clipboard::new(("copy-header", ix))
                                    .value(format!("{name}: {value}"))
                                    .tooltip(tr!("response.copy_header")),
                            ),
                    )
            });

        div()
            .id("response-headers-region")
            .role(Role::Group)
            .aria_label(tr!("response.headers_aria"))
            .relative()
            .size_full()
            .min_h_0()
            .child(
                v_flex()
                    .id("response-headers-scroll")
                    .size_full()
                    .min_w_0()
                    .overflow_y_scroll()
                    .track_scroll(&self.headers_scroll)
                    .px_3()
                    .py_2()
                    .gap_1()
                    .font_family(cx.theme().mono_font_family.clone())
                    .text_size(cx.theme().mono_font_size)
                    .children(rows),
            )
            .child(Scrollbar::vertical(&self.headers_scroll))
            .into_any_element()
    }

    /// 「高级信息」：连接、连接安全、证书，整页滚动且全文字支持选中复制。
    pub(crate) fn render_advanced_info(
        &self,
        view: &ResponseView,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let meta = &view.meta;
        let conn = meta.connection.as_deref();
        let muted = cx.theme().muted_foreground;
        let label_w: DefiniteLength = rems(8.).into();
        let mut order = SelectableOrder::new();

        // —— 连接 ——
        let conn_title = section_title(
            "adv-conn-title",
            tr!("adv.connection_title"),
            &mut order,
            cx,
        );
        let reused = meta.timeline.as_ref().is_some_and(|t| t.reused());
        let mut connection = v_flex()
            .gap_1()
            .child(kv_row(
                "adv-conn",
                label_w,
                tr!("adv.connection"),
                if reused {
                    tr!("adv.connection_reused")
                } else {
                    tr!("adv.connection_new")
                },
                false,
                &mut order,
                cx,
            ))
            .child(kv_row(
                "adv-remote",
                label_w,
                tr!("info.remote_addr"),
                conn.and_then(|c| c.remote_addr.clone())
                    .unwrap_or_else(dash),
                true,
                &mut order,
                cx,
            ))
            .child(kv_row(
                "adv-proto",
                label_w,
                tr!("adv.protocol"),
                meta.http_version.clone().unwrap_or_else(dash),
                true,
                &mut order,
                cx,
            ))
            .child(kv_row(
                "adv-final-url",
                label_w,
                tr!("info.final_url"),
                conn.map(|c| c.final_url.clone()).unwrap_or_else(dash),
                true,
                &mut order,
                cx,
            ))
            .when_some(conn.and_then(|c| c.dns.as_ref()), |v, dns| {
                v.child(dns_rows(dns, label_w, &mut order, cx))
            });
        if let Some(t) = meta.timeline.as_ref().filter(|t| t.hops.len() > 1) {
            let chain = t
                .hops
                .iter()
                .map(|h| match h.status {
                    Some(code) => format!("{code}  {}", h.url),
                    None => h.url.clone(),
                })
                .collect::<Vec<_>>()
                .join("\n");
            connection = connection.child(kv_row(
                "adv-redirects",
                label_w,
                tr!("adv.redirect_chain"),
                chain,
                true,
                &mut order,
                cx,
            ));
        }
        // 服务器通过 Alt-Svc 宣告了 HTTP/3，而这次没走：提示去请求选项里试
        if advertises_h3(view) {
            connection = connection.child(
                div().text_xs().text_color(muted).child(
                    SelectableText::new("adv-alt-svc", tr!("info.alt_svc_h3"))
                        .document_order(order.next()),
                ),
            );
        }

        // —— 连接安全 ——
        let sec_title = section_title("adv-sec-title", tr!("security.title"), &mut order, cx);
        let is_https = conn.is_some_and(|c| c.final_url.starts_with("https://"));
        let tls = conn.and_then(|c| c.tls.as_ref());
        let tls_block = tls.map(|tls| {
            let rows = tls_rows(tls, &mut order, cx);
            let earlier = tls.from_earlier_handshake.then(|| {
                div().text_xs().text_color(muted).child(
                    SelectableText::new("tls-earlier", tr!("security.earlier_handshake"))
                        .document_order(order.next()),
                )
            });
            v_flex()
                .gap_2()
                .child(rows)
                .when_some(earlier, |v, el| v.child(el))
        });
        let diagnostics = meta.diagnostics.as_deref();
        let hsts = diagnostics
            .map(|d| &d.hsts)
            .filter(|hsts| is_https || hsts.raw.is_some())
            .map(|hsts| render_hsts(hsts, label_w, &mut order, cx));
        let probe_block = is_https.then(|| self.render_probe(&mut order, cx));
        let security = v_flex()
            .gap_2()
            .when_some(tls_block, |v, block| v.child(block))
            .when(tls.is_none() && !is_https, |v| {
                v.child(Alert::warning("plaintext-http", tr!("security.plaintext")).xsmall())
            })
            .when(
                diagnostics.is_some_and(|d| d.tls_verification_disabled),
                |v| {
                    v.child(
                        Alert::warning(
                            "tls-verification-disabled",
                            tr!("security.tls_verification_disabled"),
                        )
                        .xsmall(),
                    )
                },
            )
            .when_some(hsts, |v, block| v.child(block))
            .when_some(probe_block, |v, block| v.child(block));

        let diagnostics_section = diagnostics
            .filter(|d| !d.headers.is_empty())
            .map(|d| self.render_diagnostics(&d.headers, label_w, &mut order, window, cx));

        // —— 证书 ——
        let cert_section = meta.certificate.as_deref().map(|info| {
            let cert_title = section_title("adv-cert-title", tr!("cert.title"), &mut order, cx);
            let cert_body = render_certificate(info, &mut order, cx);
            v_flex().gap_2().child(cert_title).child(cert_body)
        });

        div()
            .relative()
            .size_full()
            .min_h_0()
            .child(
                v_flex()
                    .id("advanced-info")
                    .role(Role::Group)
                    .aria_label(tr!("response.section_advanced"))
                    .size_full()
                    .min_w_0()
                    .overflow_y_scroll()
                    .track_scroll(&self.advanced_scroll)
                    .p_3()
                    .gap_4()
                    .child(v_flex().gap_2().child(conn_title).child(connection))
                    .child(v_flex().gap_2().child(sec_title).child(security))
                    .when_some(diagnostics_section, |v, section| v.child(section))
                    .when_some(cert_section, |v, section| v.child(section)),
            )
            .child(Scrollbar::vertical(&self.advanced_scroll))
            .into_any_element()
    }

    fn render_diagnostics(
        &self,
        headers: &[(&'static str, String)],
        label_w: DefiniteLength,
        order: &mut SelectableOrder,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let expanded = self.diagnostics_expanded;
        let tab_id = cx.entity_id().as_u64();
        let progress = crate::ui::reveal_progress(
            ElementId::from(("response-diagnostics-reveal", tab_id)),
            expanded,
            window,
            cx,
        );
        let title = tr!("adv.diagnostics_title");
        let hover = cx.theme().muted;
        let on_change = cx.listener(|this, open: &bool, _, cx| {
            this.diagnostics_expanded = *open;
            cx.notify();
        });
        let trigger = AccordionTrigger::new(("trigger", 0usize))
            .open(expanded)
            .aria_label(title.clone())
            .tab_index(0)
            .flex()
            .items_center()
            .gap_1()
            .py_1()
            .text_xs()
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(cx.theme().muted_foreground)
            .cursor_pointer()
            .rounded_sm()
            .hover(move |d| d.bg(hover))
            .focus_visible(move |d| d.bg(hover))
            .child(
                Icon::new(IconName::ChevronRight)
                    .xsmall()
                    .rotate(percentage(0.25 * progress.clamp(0.0, 1.0))),
            )
            .child(title)
            .on_change(move |open, _, window, cx| on_change(&open, window, cx));

        let rows: Vec<AnyElement> = headers
            .iter()
            .enumerate()
            .map(|(index, (name, value))| {
                div()
                    .id(("response-diagnostic-row", index))
                    .child(kv_row(
                        "diagnostic-header",
                        label_w,
                        *name,
                        SharedString::from(value.clone()),
                        true,
                        order,
                        cx,
                    ))
                    .into_any_element()
            })
            .collect();

        Accordion::new("response-diagnostics")
            .flex()
            .flex_col()
            .gap_1()
            .child(trigger)
            .when(expanded || progress != 0.0, |v| {
                v.child(MotionReveal::new(
                    ("response-diagnostics-body", tab_id),
                    progress,
                    v_flex().gap_1().children(rows).into_any_element(),
                ))
            })
            .into_any_element()
    }

    /// 主动检测的结果；没开时给一句说明和「立即检测」。
    fn render_probe(&self, order: &mut SelectableOrder, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let title_order = order.next();
        let body = match &self.probe {
            ProbeState::Done(Ok(report)) => probe_report(report, order, cx).into_any_element(),
            ProbeState::Done(Err(msg)) => div()
                .text_xs()
                .text_color(muted)
                .child(
                    SelectableText::new(
                        "probe-failed",
                        tr!("security.probe_failed", reason = msg.clone()),
                    )
                    .document_order(order.next()),
                )
                .into_any_element(),
            ProbeState::Running(_) => div()
                .text_xs()
                .text_color(muted)
                .child(
                    SelectableText::new("probe-running", tr!("security.probe_running"))
                        .document_order(order.next()),
                )
                .into_any_element(),
            ProbeState::Idle => h_flex()
                .gap_2()
                .items_center()
                .child(
                    div().flex_1().min_w_0().text_xs().text_color(muted).child(
                        SelectableText::new("probe-hint", tr!("security.probe_hint"))
                            .document_order(order.next()),
                    ),
                )
                .child(
                    Button::new("probe-now")
                        .outline()
                        .xsmall()
                        .label(tr!("security.probe_now"))
                        .tooltip(tr!("security.probe_now_tooltip"))
                        .on_click(cx.listener(|this, _, _, cx| this.enable_probe_now(cx))),
                )
                .into_any_element(),
        };
        v_flex()
            .gap_1()
            .child(
                div().text_xs().font_weight(FontWeight::MEDIUM).child(
                    SelectableText::new("probe-title", tr!("security.probe_title"))
                        .document_order(title_order),
                ),
            )
            .child(body)
            .into_any_element()
    }
}
