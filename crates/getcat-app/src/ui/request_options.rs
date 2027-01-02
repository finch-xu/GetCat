//! URL bar quick "Request Options" popover: high-frequency live-tuning controls
//! (HTTP protocol, DNS mode, TLS verification, redirect following, fresh connection, and
//! security probe) with a bounded scrollable body, pinned header/footer, and an at-a-glance
//! summary of any additional overrides configured in the full Request Settings tab.

use getcat_core::model::{
    DnsMode, HttpVersionPref, ProxyMode, ProxySettings, RequestDnsOverride, RequestOptions,
    TlsVersionPref,
};
use gpui_kit::component::{
    ActiveTheme, Disableable as _, Icon, Sizable as _,
    button::{Button, ButtonVariants},
    h_flex,
    popover::Popover,
    scroll::Scrollbar,
    switch::Switch,
    tab::{Tab, TabBar},
    tag::Tag,
    tooltip::Tooltip,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::i18n::tr;
use crate::state::request_tab::{RequestSection, RequestTab};
use crate::state::workspaces;
use crate::ui::network_editors::{proxy_summary, source_label};

/// Maximum height of the scrollable popover body so the pinned header and footer stay reachable
/// even on compact screens.
const POPOVER_BODY_MAX_HEIGHT: f32 = 420.;

/// Short trigger label shown beside the icon. Protocol names stay untranslated; only `Auto` is localized.
fn version_label(pref: HttpVersionPref) -> SharedString {
    match pref {
        HttpVersionPref::Auto => tr!("url_bar.http_version_auto"),
        other => other.label().into(),
    }
}

/// Whether any option other than HTTP version (which is already shown in the trigger button) differs
/// from defaults.
fn has_extra(options: &RequestOptions) -> bool {
    RequestOptions {
        http_version: HttpVersionPref::Auto,
        ..options.clone()
    } != RequestOptions::default()
}

fn update(tab: &WeakEntity<RequestTab>, cx: &mut App, f: impl FnOnce(&mut RequestOptions)) {
    let Some(tab) = tab.upgrade() else {
        return;
    };
    tab.update(cx, |t, cx| {
        let mut options = t.options.clone();
        f(&mut options);
        t.set_options(options, cx);
    });
}

fn open_full_settings(tab: &WeakEntity<RequestTab>, cx: &mut App) {
    if let Some(t) = tab.upgrade() {
        t.update(cx, |t, cx| {
            t.request_section = RequestSection::Settings;
            cx.notify();
        });
    }
}

fn field_label(text: SharedString, cx: &App) -> Div {
    div()
        .text_xs()
        .font_weight(FontWeight::MEDIUM)
        .text_color(cx.theme().foreground)
        .child(text)
}

fn field_hint(text: SharedString, cx: &App) -> Div {
    div()
        .text_xs()
        .text_color(cx.theme().muted_foreground)
        .child(text)
}

/// Collects compact summary labels for overrides configured in the full Request Settings tab
/// that are intentionally omitted from the compact URL-bar popover.
pub(crate) fn hidden_override_badges(options: &RequestOptions) -> Vec<SharedString> {
    let mut badges = Vec::new();
    if options.tls_version != TlsVersionPref::Auto {
        badges.push(options.tls_version.label().into());
    }
    if let Some(pq_disabled) = options.effective_disable_pq_override() {
        badges.push(if pq_disabled {
            tr!("request_options.badge_no_pq")
        } else {
            tr!("scope_settings.badge_pq_on")
        });
    }
    if let Some(secs) = options.timeout_secs {
        badges.push(tr!("request_options.badge_timeout", secs = secs));
    }
    if let Some(max) = options.max_redirects {
        badges.push(tr!("request_options.badge_max_redirects", max = max));
    }
    if let Some(cookies_on) = options.effective_cookies_override() {
        badges.push(if cookies_on {
            tr!("scope_settings.badge_cookies_on")
        } else {
            tr!("request_options.badge_no_cookies")
        });
    }
    if let Some(ref hosts) = options.resolve_overrides {
        let count = hosts.iter().filter(|h| h.enabled).count();
        badges.push(tr!("scope_settings.badge_hosts", count = count));
    }
    if !options.encode_url {
        badges.push(tr!("request_options.badge_raw_url"));
    }
    if options.follow_original_method
        || options.follow_auth_header
        || options.remove_referer_on_redirect
    {
        badges.push(tr!("request_options.badge_redirect_rules"));
    }
    if !options.unix_socket.trim().is_empty() {
        badges.push(tr!("docs_auth_ui.unix_socket"));
    }
    if options.llm_content_mode.is_some()
        || options.llm_view_mode.is_some()
        || options.llm_parse_think_tags.is_some()
    {
        badges.push(tr!("llm_view.settings_group"));
    }
    badges
}

fn render_tristate_row(
    id: &'static str,
    label: SharedString,
    value: Option<bool>,
    tab: WeakEntity<RequestTab>,
    on_change: fn(&mut RequestOptions, Option<bool>),
    cx: &App,
) -> AnyElement {
    let selected = match value {
        None => 0,
        Some(true) => 1,
        Some(false) => 2,
    };
    h_flex()
        .w_full()
        .items_center()
        .justify_between()
        .gap_2()
        .child(field_label(label.clone(), cx))
        .child(
            div()
                .id(id)
                .role(Role::Group)
                .aria_label(label)
                .flex_none()
                .child(
                    TabBar::new((id, 1usize))
                        .segmented()
                        .xsmall()
                        .selected_index(selected)
                        .on_click(move |ix: &usize, _, cx| {
                            let next = match ix {
                                1 => Some(true),
                                2 => Some(false),
                                _ => None,
                            };
                            update(&tab, cx, |o| on_change(o, next));
                        })
                        .child(Tab::new().label(tr!("scope_settings.inherit_tab")))
                        .child(Tab::new().label(tr!("request_settings.on")))
                        .child(Tab::new().label(tr!("request_settings.off"))),
                ),
        )
        .into_any_element()
}

fn render_toggle_row(
    id: &'static str,
    label: SharedString,
    hint: SharedString,
    checked: bool,
    tab: WeakEntity<RequestTab>,
    on_change: fn(&mut RequestOptions, bool),
    cx: &App,
) -> AnyElement {
    let tip = hint.clone();
    h_flex()
        .id((id, 0usize))
        .w_full()
        .gap_3()
        .items_center()
        .justify_between()
        .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap_0p5()
                .child(field_label(label.clone(), cx))
                .child(
                    div()
                        .truncate()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(hint),
                ),
        )
        .child(
            Switch::new(id)
                .small()
                .checked(checked)
                .accessibility_label(label)
                .on_click(move |val: &bool, _, cx| {
                    let val = *val;
                    update(&tab, cx, |o| on_change(o, val));
                }),
        )
        .into_any_element()
}

/// Popover content: pinned header + bounded scrollable quick controls + pinned footer.
fn render_content(tab: &WeakEntity<RequestTab>, window: &mut Window, cx: &mut App) -> AnyElement {
    let Some(entity) = tab.upgrade() else {
        return div().into_any_element();
    };
    let entity_id = entity.entity_id();
    let options = entity.read(cx).options.clone();
    let override_count = options.override_count();
    let scroll_handle = window
        .use_keyed_state(("request-options-scroll", entity_id), cx, |_, _| {
            ScrollHandle::new()
        })
        .read(cx)
        .clone();

    let protocol = {
        let tab = tab.clone();
        v_flex()
            .gap_1()
            .child(field_label(tr!("request_options.protocol"), cx))
            .child(
                div()
                    .id("request-options-protocol")
                    .role(Role::Group)
                    .aria_label(tr!("request_options.protocol"))
                    .child(
                        TabBar::new("request-options-protocol-tabs")
                            .segmented()
                            .xsmall()
                            .selected_index(
                                HttpVersionPref::ALL
                                    .iter()
                                    .position(|p| *p == options.http_version)
                                    .unwrap_or(0),
                            )
                            .on_click(move |ix: &usize, _, cx| {
                                let Some(pref) = HttpVersionPref::ALL.get(*ix).copied() else {
                                    return;
                                };
                                update(&tab, cx, |o| o.http_version = pref);
                            })
                            .children(
                                HttpVersionPref::ALL
                                    .iter()
                                    .map(|p| Tab::new().label(version_label(*p))),
                            ),
                    ),
            )
            .when(options.http_version == HttpVersionPref::Http3, |v| {
                v.child(field_hint(tr!("request_options.http3_desc"), cx))
            })
            .when(
                options.http_version == HttpVersionPref::Http3
                    && options.tls_version == TlsVersionPref::Tls12,
                |v| {
                    v.child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().warning)
                            .child(tr!("request_options.http3_tls12_conflict")),
                    )
                },
            )
    };

    let ws_cfg = workspaces::effective_workspace_config(cx);

    let dns_quick = {
        let tab = tab.clone();
        let tab_for_edit = tab.clone();
        let parent_dns = ws_cfg.request.dns.clone();
        let dns_summary: SharedString = match &options.dns {
            RequestDnsOverride::FollowGlobal => {
                let val: SharedString = match parent_dns.mode {
                    DnsMode::System => tr!("dns.mode_system"),
                    DnsMode::Custom => tr!(
                        "dns.popover_custom_count",
                        count = parent_dns.servers.iter().filter(|s| s.enabled).count()
                    ),
                };
                tr!(
                    "scope_settings.effective_from",
                    source = source_label(ws_cfg.sources.dns),
                    value = val
                )
            }
            RequestDnsOverride::System => tr!("dns.system_hint_empty"),
            RequestDnsOverride::Custom { servers, .. } => {
                let enabled = servers.iter().filter(|s| s.enabled).count();
                if enabled == 0 {
                    tr!("dns.popover_custom_hint")
                } else {
                    tr!("dns.popover_custom_count", count = enabled)
                }
            }
        };
        let is_custom = matches!(options.dns, RequestDnsOverride::Custom { .. });
        let parent_seed = parent_dns;
        v_flex()
            .gap_1()
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(field_label(tr!("dns.title"), cx))
                    .when(is_custom, |h| {
                        h.child(
                            Button::new("request-options-dns-edit")
                                .link()
                                .xsmall()
                                .label(tr!("dns.popover_edit_servers"))
                                .accessibility_label(tr!("dns.popover_edit_servers"))
                                .on_click(move |_, _, cx| open_full_settings(&tab_for_edit, cx)),
                        )
                    }),
            )
            .child(
                div()
                    .id("request-options-dns")
                    .role(Role::Group)
                    .aria_label(tr!("dns.mode"))
                    .child(
                        TabBar::new("request-options-dns-tabs")
                            .segmented()
                            .xsmall()
                            .selected_index(options.dns.mode_index())
                            .on_click(move |ix: &usize, _, cx| {
                                let seed = parent_seed.clone();
                                update(&tab, cx, |o| {
                                    o.dns = match ix {
                                        1 => RequestDnsOverride::System,
                                        2 => match &o.dns {
                                            RequestDnsOverride::Custom { .. } => o.dns.clone(),
                                            _ => RequestDnsOverride::custom_from(&seed),
                                        },
                                        _ => RequestDnsOverride::FollowGlobal,
                                    };
                                });
                            })
                            .child(Tab::new().label(tr!("scope_settings.inherit_tab")))
                            .child(Tab::new().label(tr!("dns.mode_system")))
                            .child(Tab::new().label(tr!("dns.mode_custom"))),
                    ),
            )
            .child(field_hint(dns_summary, cx))
    };

    let proxy_quick = {
        let tab = tab.clone();
        let tab_for_edit = tab.clone();
        let parent_proxy = ws_cfg.request.proxy.clone();
        let selected_ix = match &options.proxy {
            None => 0,
            Some(p) if p.mode == ProxyMode::None => 1,
            Some(_) => 2,
        };
        let is_custom_proxy = selected_ix == 2;
        let proxy_hint: SharedString = match &options.proxy {
            None => tr!(
                "scope_settings.effective_from",
                source = source_label(ws_cfg.sources.proxy),
                value = proxy_summary(&parent_proxy)
            ),
            Some(p) => proxy_summary(p),
        };
        let parent_proxy_seed = parent_proxy;
        v_flex()
            .gap_1()
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(field_label(tr!("settings.proxy"), cx))
                    .when(is_custom_proxy, |h| {
                        h.child(
                            Button::new("request-options-proxy-edit")
                                .link()
                                .xsmall()
                                .label(tr!("workspaces.overview_configure"))
                                .accessibility_label(tr!("workspaces.overview_configure"))
                                .on_click(move |_, _, cx| open_full_settings(&tab_for_edit, cx)),
                        )
                    }),
            )
            .child(
                div()
                    .id("request-options-proxy")
                    .role(Role::Group)
                    .aria_label(tr!("settings.proxy"))
                    .child(
                        TabBar::new("request-options-proxy-tabs")
                            .segmented()
                            .xsmall()
                            .selected_index(selected_ix)
                            .on_click(move |ix: &usize, _, cx| {
                                let seed = parent_proxy_seed.clone();
                                update(&tab, cx, |o| {
                                    o.proxy = match ix {
                                        1 => Some(ProxySettings {
                                            mode: ProxyMode::None,
                                            url: String::new(),
                                            no_proxy: String::new(),
                                        }),
                                        2 => Some(match &o.proxy {
                                            Some(p) if p.mode != ProxyMode::None => p.clone(),
                                            _ => ProxySettings {
                                                mode: ProxyMode::Manual,
                                                url: seed.url.clone(),
                                                no_proxy: seed.no_proxy.clone(),
                                            },
                                        }),
                                        _ => None,
                                    };
                                });
                            })
                            .child(Tab::new().label(tr!("scope_settings.inherit_tab")))
                            .child(Tab::new().label(tr!("scope_settings.badge_proxy_direct")))
                            .child(Tab::new().label(tr!("scope_settings.badge_proxy_manual"))),
                    ),
            )
            .child(field_hint(proxy_hint, cx))
    };

    let verify_tls_row = render_tristate_row(
        "request-options-verify-tls",
        tr!("request_settings.verify_tls"),
        options.verify_tls,
        tab.clone(),
        |o, v| o.verify_tls = v,
        cx,
    );

    let redirects_row = render_tristate_row(
        "request-options-redirects",
        tr!("request_settings.follow_redirects"),
        options.follow_redirects,
        tab.clone(),
        |o, v| o.follow_redirects = v,
        cx,
    );

    let fresh_row = render_toggle_row(
        "request-options-fresh",
        tr!("request_options.fresh_connection"),
        tr!("request_options.fresh_connection_desc"),
        options.fresh_connection,
        tab.clone(),
        |o, v| o.fresh_connection = v,
        cx,
    );

    let probe_row = render_toggle_row(
        "request-options-probe",
        tr!("request_options.security_probe"),
        tr!("request_options.security_probe_desc"),
        options.security_probe,
        tab.clone(),
        |o, v| o.security_probe = v,
        cx,
    );

    let extra_badges = hidden_override_badges(&options);
    let extra_strip = (!extra_badges.is_empty()).then(|| {
        let tab = tab.clone();
        v_flex()
            .id("request-options-more-overrides")
            .w_full()
            .gap_1p5()
            .p_2()
            .rounded(cx.theme().radius)
            .bg(cx.theme().secondary.opacity(0.6))
            .cursor_pointer()
            .on_click(move |_, _, cx| open_full_settings(&tab, cx))
            .child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(tr!("request_options.more_overrides")),
            )
            .child(
                h_flex().flex_wrap().gap_1().children(
                    extra_badges
                        .into_iter()
                        .map(|b| Tag::secondary().xsmall().child(b)),
                ),
            )
    });

    let all_settings = {
        let tab = tab.clone();
        Button::new("request-options-all-settings")
            .ghost()
            .xsmall()
            .label(tr!("request_options.all_settings"))
            .accessibility_label(tr!("request_options.all_settings"))
            .on_click(move |_, _, cx| open_full_settings(&tab, cx))
    };

    let reset = {
        let tab = tab.clone();
        Button::new("request-options-reset")
            .ghost()
            .xsmall()
            .label(tr!("request_options.reset"))
            .accessibility_label(tr!("request_options.reset"))
            .disabled(options.is_default())
            .on_click(move |_, _, cx| {
                update(&tab, cx, |o| *o = RequestOptions::default());
            })
    };

    let border = cx.theme().border;
    v_flex()
        .w(rems(21.5))
        .gap_2p5()
        // Pinned header
        .child(
            v_flex()
                .gap_0p5()
                .child(
                    h_flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(tr!("request_options.title")),
                        )
                        .when(override_count > 0, |h| {
                            h.child(Tag::primary().xsmall().child(override_count.to_string()))
                        }),
                )
                .child(field_hint(tr!("request_options.subtitle"), cx)),
        )
        // Bounded scrollable quick-controls body
        .child(
            div()
                .relative()
                .w_full()
                .max_h(px(POPOVER_BODY_MAX_HEIGHT))
                .child(
                    v_flex()
                        .id("request-options-body-scroll")
                        .w_full()
                        .max_h(px(POPOVER_BODY_MAX_HEIGHT))
                        .overflow_y_scroll()
                        .track_scroll(&scroll_handle)
                        .pr_1()
                        .gap_2p5()
                        .child(protocol)
                        .child(div().h(px(1.)).bg(border))
                        .child(dns_quick)
                        .child(proxy_quick)
                        .child(div().h(px(1.)).bg(border))
                        .child(v_flex().gap_2().child(verify_tls_row).child(redirects_row))
                        .child(div().h(px(1.)).bg(border))
                        .child(v_flex().gap_2().child(fresh_row).child(probe_row))
                        .when_some(extra_strip, |v, strip| v.child(strip)),
                )
                .child(Scrollbar::vertical(&scroll_handle)),
        )
        // Pinned footer
        .child(
            h_flex()
                .pt_2()
                .border_t_1()
                .border_color(border)
                .justify_between()
                .items_center()
                .child(all_settings)
                .child(reset),
        )
        .into_any_element()
}

/// URL 输入框右侧的触发按钮 + 面板。`compact` 在窄面板下省略默认的「自动」字样，
/// 仅保留图标与修改提醒圆点（显式指定了 HTTP 版本时仍保留短标签），把宽度留给 URL 文本。
pub fn render_request_options(
    tab: WeakEntity<RequestTab>,
    options: RequestOptions,
    compact: bool,
    cx: &App,
) -> impl IntoElement {
    let dot = has_extra(&options);
    let primary = cx.theme().primary;
    let show_label = !compact || options.http_version != HttpVersionPref::Auto;
    Popover::new("request-options")
        .anchor(Anchor::TopRight)
        .trigger(
            Button::new("request-options-trigger")
                .ghost()
                .xsmall()
                .icon(Icon::new(gpui_kit::assets::IconName::SlidersHorizontal))
                .when(show_label, |b| b.label(version_label(options.http_version)))
                .dropdown_caret(true)
                .accessibility_label(tr!("request_options.tooltip"))
                .tooltip(tr!("request_options.tooltip"))
                .when(dot, |b| {
                    b.child(div().size(px(6.)).rounded_full().bg(primary))
                }),
        )
        .content(move |_, window, cx| render_content(&tab, window, cx))
}

#[cfg(test)]
mod tests {
    use super::{
        Context, HttpVersionPref, IntoElement, Render, RequestOptions, RequestTab, TlsVersionPref,
        WeakEntity, Window, has_extra, hidden_override_badges,
    };

    #[test]
    fn dot_ignores_protocol_only_changes() {
        let mut o = RequestOptions::default();
        assert!(!has_extra(&o));
        o.http_version = HttpVersionPref::Http2;
        assert!(!has_extra(&o), "protocol is already shown on the trigger");
        o.fresh_connection = true;
        assert!(has_extra(&o));
    }

    #[test]
    fn unix_socket_and_advanced_overrides_trigger_dot_and_hidden_badges() {
        let mut o = RequestOptions::default();
        assert!(o.is_default());
        assert!(!has_extra(&o));
        assert!(hidden_override_badges(&o).is_empty());

        o.unix_socket = "/var/run/docker.sock".into();
        o.tls_version = TlsVersionPref::Tls12;
        o.timeout_secs = Some(15);
        assert!(!o.is_default());
        assert!(has_extra(&o));
        assert_eq!(hidden_override_badges(&o).len(), 3);
    }

    #[gpui_kit::test]
    fn popover_content_renders_with_scroll_and_hidden_badges_in_both_themes(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        use getcat_core::model::{DnsServer, RequestDnsOverride};
        use gpui_kit::component::{Theme, ThemeMode};
        use gpui_kit::{point, px, size};

        let _locale = crate::i18n::locale_test_lock();
        let previous = rust_i18n::locale().to_string();
        rust_i18n::set_locale("en");

        cx.update(|cx| {
            crate::i18n::init();
            gpui_kit::init(cx);
            crate::theme::install(cx);
            crate::bridge::init(cx);
            crate::state::settings::install(cx, None);
        });

        let (tab, vcx) = cx.add_window_view(|window, cx| {
            crate::state::request_tab::RequestTab::new(
                getcat_core::model::Ulid::generate(),
                window,
                cx,
            )
        });
        vcx.update(|_, cx| {
            tab.update(cx, |t, cx| {
                t.set_options(
                    RequestOptions {
                        http_version: HttpVersionPref::Http3,
                        tls_version: TlsVersionPref::Tls12,
                        verify_tls: Some(false),
                        follow_redirects: Some(false),
                        fresh_connection: true,
                        timeout_secs: Some(10),
                        dns: RequestDnsOverride::Custom {
                            servers: vec![DnsServer::new("1.1.1.1")],
                            strategy: getcat_core::model::DnsStrategy::Sequential,
                            ip_strategy: getcat_core::model::DnsIpStrategy::DualStack,
                            timeout_ms: 3000,
                            cache_enabled: true,
                        },
                        ..RequestOptions::default()
                    },
                    cx,
                );
            });
        });

        struct PopoverHarness {
            tab: WeakEntity<RequestTab>,
        }

        impl Render for PopoverHarness {
            fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                super::render_content(&self.tab, window, cx)
            }
        }

        let weak = tab.downgrade();
        let (harness, hcx) = cx.add_window_view(|_, _| PopoverHarness { tab: weak });
        for mode in [ThemeMode::Light, ThemeMode::Dark] {
            hcx.update(|_, cx| Theme::change(mode, None, cx));
            let view = harness.clone();
            hcx.draw(
                point(px(0.), px(0.)),
                size(px(400.), px(600.)),
                move |_, _| view.clone().into_any_element(),
            );
        }

        rust_i18n::set_locale(&previous);
    }
}
