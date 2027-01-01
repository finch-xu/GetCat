//! Workspace Detail subpage ④: Request & Network Overrides with clear 3-layer precedence
//! (Global App Settings → Workspace Shared Defaults → Machine-Local Overrides).
//! Works directly for both active and inactive workspaces.

use getcat_core::folders::effective::active_global_headers;
use getcat_core::model::{DnsMode, DnsServer, DnsSettings, ProxyMode, ProxySettings};
use gpui_kit::component::{
    ActiveTheme, Disableable, Sizable,
    button::{Button, ButtonVariants},
    h_flex,
    input::Input,
    tag::Tag,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{AnyElement, Context, IntoElement, ParentElement, SharedString, Styled, div};

use crate::i18n::tr;
use crate::state::settings;
use crate::state::workspaces::{self, WorkspaceDetailInfo};

use super::{WorkspacesDialogView, form_row, section_card};

impl WorkspacesDialogView {
    pub(super) fn render_detail_network(
        &self,
        info: &WorkspaceDetailInfo,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let entry = &info.snapshot.entry;
        let target_id = entry.local_state_id;
        let read_only = entry.read_only;
        let global_req = settings::current(cx).request.clone();
        let shared_def = info
            .snapshot
            .meta
            .as_ref()
            .map(|m| m.default_request.clone())
            .unwrap_or_default();
        let eff = info
            .snapshot
            .overrides
            .apply(&global_req, Some(&shared_def));
        let shared_headers_count = active_global_headers(&shared_def.headers).len();
        let shared_headers_label: SharedString = if shared_headers_count == 0 {
            tr!("workspaces.overview_none")
        } else {
            tr!(
                "workspaces.overview_global_headers_count",
                count = shared_headers_count
            )
        };

        let muted = cx.theme().muted_foreground;

        let timeout_source: SharedString = if info.snapshot.overrides.timeout_secs.is_some() {
            tr!("workspaces.source_local_override")
        } else if shared_def.timeout_secs.is_some() {
            tr!("workspaces.source_workspace_shared")
        } else {
            tr!("workspaces.source_global_default")
        };
        let tls_source: SharedString = if info.snapshot.overrides.verify_tls.is_some() {
            tr!("workspaces.source_local_override")
        } else {
            tr!("workspaces.source_global_default")
        };
        let proxy_source: SharedString = if info.snapshot.overrides.proxy.is_some() {
            tr!("workspaces.source_local_override")
        } else {
            tr!("workspaces.source_global_default")
        };
        let dns_source: SharedString = if info.snapshot.overrides.dns.is_some() {
            tr!("workspaces.source_local_override")
        } else {
            tr!("workspaces.source_global_default")
        };
        let dns_summary: SharedString = match eff.dns.mode {
            DnsMode::System => tr!("dns.ws_summary_system", source = dns_source),
            DnsMode::Custom => tr!(
                "dns.ws_summary_custom",
                count = eff.dns.servers.iter().filter(|s| s.enabled).count(),
                source = dns_source
            ),
        };

        v_flex()
            .gap_3()
            // Effective summary banner
            .child(
                h_flex()
                    .p_3()
                    .gap_2()
                    .items_center()
                    .flex_wrap()
                    .rounded(cx.theme().radius)
                    .border_1()
                    .border_color(cx.theme().border)
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child(tr!("workspaces.effective_summary_prefix")),
                    )
                    .child(
                        Tag::secondary()
                            .xsmall()
                            .child(format!("Timeout: {}s ({timeout_source})", eff.timeout_secs)),
                    )
                    .child(Tag::secondary().xsmall().child(format!(
                        "TLS: {} ({tls_source})",
                        if eff.verify_tls { "ON" } else { "OFF" }
                    )))
                    .child(
                        Tag::secondary()
                            .xsmall()
                            .child(format!("Proxy: {:?} ({proxy_source})", eff.proxy.mode)),
                    )
                    .child(Tag::secondary().xsmall().child(dns_summary)),
            )
            // Group 1: Workspace Shared Defaults (workspace.meta.json)
            .child(
                section_card(tr!("workspaces.network_shared_defaults_title"), cx)
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child(tr!("workspaces.network_shared_defaults_desc")),
                    )
                    .child(form_row(
                        tr!("workspaces.field_shared_timeout"),
                        Input::new(&self.shared_timeout).small(),
                        cx,
                    ))
                    .child(form_row(
                        tr!("workspaces.field_shared_redirects"),
                        h_flex().gap_1p5().children(
                            [
                                (None, tr!("workspaces.inherit_global")),
                                (Some(true), tr!("workspaces.option_on")),
                                (Some(false), tr!("workspaces.option_off")),
                            ]
                            .into_iter()
                            .enumerate()
                            .map(|(ix, (val, label))| {
                                let sel = self.shared_follow_redirects == val;
                                let b = Button::new(("ws-sh-redir", ix))
                                    .xsmall()
                                    .disabled(read_only)
                                    .label(label)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.shared_follow_redirects = val;
                                        cx.notify();
                                    }));
                                if sel { b.primary() } else { b.outline() }
                            }),
                        ),
                        cx,
                    ))
                    .child(form_row(
                        tr!("workspaces.field_shared_max_redirects"),
                        Input::new(&self.shared_max_redirects).small(),
                        cx,
                    ))
                    .child(form_row(
                        tr!("workspaces.field_shared_global_headers"),
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child(shared_headers_label),
                        cx,
                    ))
                    .child(
                        h_flex().pt_1().justify_end().child(
                            Button::new("ws-det-save-shared-req")
                                .outline()
                                .small()
                                .disabled(read_only)
                                .label(tr!("workspaces.save_shared_defaults"))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    let t_raw =
                                        this.shared_timeout.read(cx).value().trim().to_string();
                                    let timeout_secs = if t_raw.is_empty() {
                                        None
                                    } else {
                                        match t_raw.parse::<u64>() {
                                            Ok(v) => Some(v),
                                            Err(_) => {
                                                this.set_notice(
                                                    true,
                                                    tr!("workspaces.invalid_timeout"),
                                                    cx,
                                                );
                                                return;
                                            }
                                        }
                                    };
                                    let r_raw = this
                                        .shared_max_redirects
                                        .read(cx)
                                        .value()
                                        .trim()
                                        .to_string();
                                    let max_redirects = if r_raw.is_empty() {
                                        None
                                    } else {
                                        match r_raw.parse::<u32>() {
                                            Ok(v) => Some(v.clamp(1, 50)),
                                            Err(_) => {
                                                this.set_notice(
                                                    true,
                                                    tr!("workspaces.invalid_timeout"),
                                                    cx,
                                                );
                                                return;
                                            }
                                        }
                                    };
                                    match workspaces::update_workspace_shared_network_defaults(
                                        target_id,
                                        timeout_secs,
                                        this.shared_follow_redirects,
                                        max_redirects,
                                        cx,
                                    ) {
                                        Ok(()) => this.set_notice(false, tr!("common.done"), cx),
                                        Err(e) => this.set_notice(true, e.to_string(), cx),
                                    }
                                })),
                        ),
                    ),
            )
            // Group 2: Machine-Local Overrides (local-state/<id>/workspace-overrides.json)
            .child(
                section_card(tr!("workspaces.network_local_overrides_title"), cx)
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child(tr!("workspaces.network_local_overrides_desc")),
                    )
                    .child(form_row(
                        tr!("workspaces.overrides_tls"),
                        h_flex().gap_1p5().children(
                            [
                                (None, tr!("workspaces.inherit_global")),
                                (Some(true), tr!("workspaces.option_on")),
                                (Some(false), tr!("workspaces.option_off")),
                            ]
                            .into_iter()
                            .enumerate()
                            .map(|(ix, (val, label))| {
                                let sel = self.override_verify_tls == val;
                                let b = Button::new(("ws-ov-tls-opt", ix))
                                    .xsmall()
                                    .label(label)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.override_verify_tls = val;
                                        cx.notify();
                                    }));
                                if sel { b.primary() } else { b.outline() }
                            }),
                        ),
                        cx,
                    ))
                    .child(form_row(
                        tr!("workspaces.field_override_proxy_mode"),
                        h_flex().gap_1p5().flex_wrap().children(
                            [
                                (None, tr!("workspaces.inherit_global")),
                                (Some(ProxyMode::None), tr!("settings.proxy_none")),
                                (Some(ProxyMode::System), tr!("settings.proxy_system")),
                                (Some(ProxyMode::Manual), tr!("settings.proxy_manual")),
                            ]
                            .into_iter()
                            .enumerate()
                            .map(|(ix, (val, label))| {
                                let sel = self.override_proxy_mode == val;
                                let b = Button::new(("ws-ov-pmode", ix))
                                    .xsmall()
                                    .label(label)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.override_proxy_mode = val;
                                        cx.notify();
                                    }));
                                if sel { b.primary() } else { b.outline() }
                            }),
                        ),
                        cx,
                    ))
                    .when(
                        self.override_proxy_mode == Some(ProxyMode::Manual),
                        |card| {
                            card.child(form_row(
                                tr!("workspaces.field_override_proxy"),
                                Input::new(&self.override_proxy_url).small(),
                                cx,
                            ))
                            .child(form_row(
                                tr!("settings.proxy_no_proxy"),
                                Input::new(&self.override_no_proxy).small(),
                                cx,
                            ))
                        },
                    )
                    .child(form_row(
                        tr!("dns.ws_override_mode"),
                        h_flex().gap_1p5().flex_wrap().children(
                            [
                                (None, tr!("workspaces.inherit_global")),
                                (Some(DnsMode::System), tr!("dns.mode_system")),
                                (Some(DnsMode::Custom), tr!("dns.mode_custom")),
                            ]
                            .into_iter()
                            .enumerate()
                            .map(|(ix, (val, label))| {
                                let sel = self.override_dns_mode == val;
                                let b = Button::new(("ws-ov-dnsmode", ix))
                                    .xsmall()
                                    .label(label)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.override_dns_mode = val;
                                        cx.notify();
                                    }));
                                if sel { b.primary() } else { b.outline() }
                            }),
                        ),
                        cx,
                    ))
                    .when(self.override_dns_mode == Some(DnsMode::Custom), |card| {
                        card.child(form_row(
                            tr!("dns.ws_override_servers"),
                            Input::new(&self.override_dns_servers)
                                .small()
                                .aria_label(tr!("dns.ws_override_servers")),
                            cx,
                        ))
                    })
                    .child(form_row(
                        tr!("workspaces.field_override_timeout"),
                        Input::new(&self.override_timeout).small(),
                        cx,
                    ))
                    .child(
                        h_flex()
                            .pt_1()
                            .justify_end()
                            .gap_2()
                            .child(
                                Button::new("ws-det-ov-clear")
                                    .ghost()
                                    .small()
                                    .label(tr!("workspaces.overrides_clear"))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.override_proxy_mode = None;
                                        this.override_dns_mode = None;
                                        this.override_verify_tls = None;
                                        for input in [
                                            &this.override_proxy_url,
                                            &this.override_no_proxy,
                                            &this.override_dns_servers,
                                            &this.override_timeout,
                                        ] {
                                            input.update(cx, |s, cx| {
                                                s.set_value(String::new(), window, cx)
                                            });
                                        }
                                        workspaces::update_workspace_overrides(
                                            target_id,
                                            |o| *o = Default::default(),
                                            cx,
                                        );
                                        this.set_notice(false, tr!("common.done"), cx);
                                    })),
                            )
                            .child(
                                Button::new("ws-det-ov-save")
                                    .primary()
                                    .small()
                                    .label(tr!("common.save"))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        let timeout_raw = this
                                            .override_timeout
                                            .read(cx)
                                            .value()
                                            .trim()
                                            .to_string();
                                        let timeout_parsed = if timeout_raw.is_empty() {
                                            None
                                        } else {
                                            match timeout_raw.parse::<u64>() {
                                                Ok(v) => Some(v),
                                                Err(_) => {
                                                    this.set_notice(
                                                        true,
                                                        tr!("workspaces.invalid_timeout"),
                                                        cx,
                                                    );
                                                    return;
                                                }
                                            }
                                        };
                                        let proxy =
                                            this.override_proxy_mode.map(|mode| ProxySettings {
                                                mode,
                                                url: this
                                                    .override_proxy_url
                                                    .read(cx)
                                                    .value()
                                                    .trim()
                                                    .to_string(),
                                                no_proxy: this
                                                    .override_no_proxy
                                                    .read(cx)
                                                    .value()
                                                    .trim()
                                                    .to_string(),
                                            });
                                        let dns = this.override_dns_mode.map(|mode| {
                                            let servers = if mode == DnsMode::Custom {
                                                this.override_dns_servers
                                                    .read(cx)
                                                    .value()
                                                    .split([',', '\n', ';'])
                                                    .map(str::trim)
                                                    .filter(|s| !s.is_empty())
                                                    .map(DnsServer::new)
                                                    .collect()
                                            } else {
                                                Vec::new()
                                            };
                                            DnsSettings {
                                                mode,
                                                servers,
                                                ..DnsSettings::default()
                                            }
                                        });
                                        let verify_tls = this.override_verify_tls;
                                        workspaces::update_workspace_overrides(
                                            target_id,
                                            |o| {
                                                o.proxy = proxy;
                                                o.dns = dns;
                                                o.verify_tls = verify_tls;
                                                o.timeout_secs = timeout_parsed;
                                            },
                                            cx,
                                        );
                                        this.set_notice(false, tr!("common.done"), cx);
                                    })),
                            ),
                    ),
            )
            .into_any_element()
    }
}
