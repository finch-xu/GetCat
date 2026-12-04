//! 响应区的「基本信息」「高级信息」两页，以及页签上方的时间轴条。
//!
//! 基本信息：一眼要看的摘要（状态、耗时、大小、编码、版本、远端、最终 URL、跳转、Cookie）+ 全部响应头。
//! 高级信息：连接（新建/复用、跳转链）、连接安全（真实协商的 TLS 参数 + 主动检测）、证书、实际发出的请求。

use getcat_core::http::{ProbeOutcome, ProbeReport, TlsDetails};
use gpui_kit::component::{
    ActiveTheme, Sizable, alert::Alert, button::Button, description_list::DescriptionList, h_flex,
    tag::Tag, tooltip::Tooltip, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, Context, FontWeight, InteractiveElement, IntoElement, ParentElement,
    SharedString, StatefulInteractiveElement, Styled, div, rems,
};

use crate::i18n::tr;
use crate::state::request_tab::{ProbeState, RequestTab};
use crate::state::response::{ResponseState, ResponseView};
use crate::state::{settings, variables};
use crate::ui::body_view::render_header_rows;
use crate::ui::response_pane::{mask_with, render_certificate, secret_values};
use crate::ui::timeline_view::render_timeline;
use crate::ui::{format_bytes, format_duration};

/// 一节的小标题。
fn section_title(text: impl Into<SharedString>, cx: &App) -> impl IntoElement {
    div()
        .text_xs()
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(cx.theme().muted_foreground)
        .child(text.into())
}

fn list() -> DescriptionList {
    DescriptionList::new()
        .columns(1)
        .bordered(false)
        .small()
        .label_width(rems(8.))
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

/// TLS 参数三行 + 后量子标记。
fn tls_rows(tls: &TlsDetails, cx: &App) -> DescriptionList {
    let success = cx.theme().success;
    let kx: AnyElement = h_flex()
        .gap_2()
        .items_center()
        .child(tls.key_exchange.clone())
        .child(if tls.post_quantum {
            Tag::custom(success, success, success)
                .outline()
                .xsmall()
                .child(tr!("security.pq_tag"))
                .into_any_element()
        } else {
            div()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(tr!("security.classic_tag"))
                .into_any_element()
        })
        .into_any_element();
    list()
        .item(tr!("security.tls_version"), tls.version.clone(), 1)
        .item(tr!("security.cipher_suite"), tls.cipher_suite.clone(), 1)
        .item(tr!("security.key_exchange"), kx, 1)
}

fn probe_row(ix: usize, label: SharedString, outcome: &ProbeOutcome, cx: &App) -> impl IntoElement {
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
    h_flex()
        .id(("probe-row", ix))
        .gap_2()
        .items_center()
        .text_sm()
        .when(!tip.is_empty(), |h| {
            h.tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
        })
        .child(
            div()
                .w(rems(8.))
                .flex_none()
                .text_color(cx.theme().muted_foreground)
                .child(label),
        )
        .child(div().flex_none().text_color(color).child(text))
        // 支持时附上协商到的细节（套件 / 组 / ALPN）；不支持的原因放悬停提示，免得一长串错误挤满一行
        .when(outcome.is_supported() && !detail.is_empty(), |h| {
            h.child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(detail),
            )
        })
}

fn probe_report(report: &ProbeReport, cx: &App) -> impl IntoElement {
    v_flex()
        .gap_1()
        .child(probe_row(0, "TLS 1.2".into(), &report.tls12, cx))
        .child(probe_row(1, "TLS 1.3".into(), &report.tls13, cx))
        .child(probe_row(
            2,
            tr!("security.probe_pq"),
            &report.post_quantum,
            cx,
        ))
        .child(probe_row(3, "HTTP/2".into(), &report.http2, cx))
        .child(
            div()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(tr!("security.probe_target", target = report.target.clone())),
        )
}

impl RequestTab {
    /// 时间轴条：有时间轴（进行中 / 完成 / 失败）才出现。
    pub(crate) fn render_timeline_strip(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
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
        let expanded = settings::settings(cx).timeline_expanded;
        Some(render_timeline(
            timeline,
            now,
            expanded,
            remote,
            cx.listener(|this, _, _, cx| this.toggle_timeline(cx)),
            cx,
        ))
    }

    /// 「基本信息」：摘要 + 响应头列表（列表虚拟化，占满剩余高度）。
    pub(crate) fn render_basic_info(
        &self,
        view: &ResponseView,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let meta = &view.meta;
        let conn = meta.connection.as_deref();
        let redirects = meta
            .timeline
            .as_ref()
            .map(|t| t.hops.len().saturating_sub(1))
            .unwrap_or(0);
        let cookies = meta
            .headers
            .iter()
            .filter(|(k, _)| k.eq_ignore_ascii_case("set-cookie"))
            .count();
        let summary = list()
            .columns(2)
            .item(
                tr!("info.status"),
                format!("{} {}", meta.status, meta.status_text),
                1,
            )
            .item(tr!("info.duration"), format_duration(meta.duration), 1)
            .item(tr!("info.size"), format_bytes(meta.body_len), 1)
            .item(
                tr!("info.http_version"),
                meta.http_version.clone().unwrap_or_else(dash),
                1,
            )
            .item(
                tr!("info.content_type"),
                meta.content_type.clone().unwrap_or_else(dash),
                1,
            )
            .item(
                tr!("info.content_encoding"),
                header_value(view, "content-encoding")
                    .map(str::to_string)
                    .unwrap_or_else(dash),
                1,
            )
            .item(
                tr!("info.remote_addr"),
                conn.and_then(|c| c.remote_addr.clone())
                    .unwrap_or_else(dash),
                1,
            )
            .item(tr!("info.redirects"), redirects.to_string(), 1)
            .item(tr!("info.set_cookies"), cookies.to_string(), 1)
            .item(
                tr!("info.final_url"),
                conn.map(|c| c.final_url.clone()).unwrap_or_else(dash),
                2,
            );
        v_flex()
            .size_full()
            .min_h_0()
            .child(
                v_flex()
                    .flex_none()
                    .px_3()
                    .pt_2()
                    .pb_1()
                    .gap_2()
                    .child(summary)
                    // 服务器通过 Alt-Svc 宣告了 HTTP/3，而这次没走：提示去请求选项里试
                    .when(advertises_h3(view), |v| {
                        v.child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(tr!("info.alt_svc_h3")),
                        )
                    })
                    .child(section_title(
                        tr!("info.headers_title", count = view.header_rows.len()),
                        cx,
                    )),
            )
            .child(div().flex_1().min_h_0().child(render_header_rows(
                view.header_rows.clone(),
                &self.headers_list,
                cx,
            )))
            .into_any_element()
    }

    /// 「高级信息」：连接、连接安全、证书、实际发出的请求，整页滚动。
    pub(crate) fn render_advanced_info(
        &self,
        view: &ResponseView,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let meta = &view.meta;
        let conn = meta.connection.as_deref();
        let muted = cx.theme().muted_foreground;

        // —— 连接 ——
        let reused = meta.timeline.as_ref().is_some_and(|t| t.reused());
        let mut connection = list()
            .item(
                tr!("adv.connection"),
                if reused {
                    tr!("adv.connection_reused")
                } else {
                    tr!("adv.connection_new")
                },
                1,
            )
            .item(
                tr!("info.remote_addr"),
                conn.and_then(|c| c.remote_addr.clone())
                    .unwrap_or_else(dash),
                1,
            )
            .item(
                tr!("adv.protocol"),
                meta.http_version.clone().unwrap_or_else(dash),
                1,
            );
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
            connection = connection.item(tr!("adv.redirect_chain"), chain, 1);
        }

        // —— 连接安全 ——
        let is_https = conn.is_some_and(|c| c.final_url.starts_with("https://"));
        let tls = conn.and_then(|c| c.tls.as_ref());
        let security = v_flex()
            .gap_2()
            .when_some(tls, |v, tls| {
                v.child(tls_rows(tls, cx))
                    .when(tls.from_earlier_handshake, |v| {
                        v.child(
                            div()
                                .text_xs()
                                .text_color(muted)
                                .child(tr!("security.earlier_handshake")),
                        )
                    })
            })
            .when(tls.is_none() && !is_https, |v| {
                v.child(Alert::warning("plaintext-http", tr!("security.plaintext")).xsmall())
            })
            .when(is_https, |v| v.child(self.render_probe(cx)));

        // —— 实际发出的请求（secret 变量的值掩码） ——
        let sent = self.sent_request.as_ref().map(|req| {
            let secrets = secret_values(variables::variables(cx));
            let mut text = format!("{} {}\n", req.method, mask_with(&req.url, &secrets));
            for (k, v) in &req.headers {
                text.push_str(&format!("{k}: {}\n", mask_with(v, &secrets)));
            }
            div()
                .id("sent-request")
                .p_2()
                .rounded_md()
                .bg(cx.theme().muted)
                .text_xs()
                .font_family(cx.theme().mono_font_family.clone())
                .whitespace_normal()
                .child(text)
        });

        v_flex()
            .id("advanced-info")
            .size_full()
            .min_h_0()
            .overflow_y_scroll()
            .p_3()
            .gap_4()
            .child(
                v_flex()
                    .gap_2()
                    .child(section_title(tr!("adv.connection_title"), cx))
                    .child(connection),
            )
            .child(
                v_flex()
                    .gap_2()
                    .child(section_title(tr!("security.title"), cx))
                    .child(security),
            )
            .when_some(meta.certificate.as_deref(), |v, info| {
                v.child(
                    v_flex()
                        .gap_2()
                        .child(section_title(tr!("cert.title"), cx))
                        .child(render_certificate(info)),
                )
            })
            .when_some(sent, |v, sent| {
                v.child(
                    v_flex()
                        .gap_2()
                        .child(section_title(tr!("sent.title"), cx))
                        .child(sent)
                        .child(div().text_xs().text_color(muted).child(tr!("sent.note"))),
                )
            })
            .into_any_element()
    }

    /// 主动检测的结果；没开时给一句说明和「立即检测」。
    fn render_probe(&self, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let body = match &self.probe {
            ProbeState::Done(Ok(report)) => probe_report(report, cx).into_any_element(),
            ProbeState::Done(Err(msg)) => div()
                .text_xs()
                .text_color(muted)
                .child(tr!("security.probe_failed", reason = msg.clone()))
                .into_any_element(),
            ProbeState::Running(_) => div()
                .text_xs()
                .text_color(muted)
                .child(tr!("security.probe_running"))
                .into_any_element(),
            ProbeState::Idle => h_flex()
                .gap_2()
                .items_center()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_xs()
                        .text_color(muted)
                        .child(tr!("security.probe_hint")),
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
                div()
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .child(tr!("security.probe_title")),
            )
            .child(body)
            .into_any_element()
    }
}
