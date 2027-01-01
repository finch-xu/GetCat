//! URL 栏里的「请求选项」面板：协议、TLS 版本、连接安全检测，以及只针对这一个请求的实验性开关。
//!
//! 勾选即生效（改的是 `RequestTab::options`，随请求保存）；面板不设「应用」按钮。
//! 触发按钮平时显示协议（与旧的版本下拉同位置），有非默认选项时多一个小圆点提醒。

use getcat_core::model::{
    DnsMode, HttpVersionPref, LlmContentMode, LlmViewMode, RequestDnsOverride, RequestOptions,
    TlsVersionPref,
};
use gpui_kit::component::{
    ActiveTheme, Disableable as _, Icon, Sizable as _,
    button::{Button, ButtonVariants},
    checkbox::Checkbox,
    h_flex,
    input::{Input, InputEvent, InputState},
    popover::Popover,
    switch::Switch,
    tab::{Tab, TabBar},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::i18n::tr;
use crate::state::request_tab::{RequestSection, RequestTab};

/// 收起来显示在按钮上的短标签。协议名照写，只有 `Auto` 需要本地化。
fn version_label(pref: HttpVersionPref) -> SharedString {
    match pref {
        HttpVersionPref::Auto => tr!("url_bar.http_version_auto"),
        other => other.label().into(),
    }
}

fn tls_label(pref: TlsVersionPref) -> SharedString {
    match pref {
        TlsVersionPref::Auto => tr!("url_bar.http_version_auto"),
        other => other.label().into(),
    }
}

/// 除协议外有没有改过别的（协议已经写在按钮上了，不再额外提醒）。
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

/// 面板正文。每次渲染都从 tab 读最新的选项（Popover 的 content 闭包会被反复调用）。
fn render_content(tab: &WeakEntity<RequestTab>, window: &mut Window, cx: &mut App) -> AnyElement {
    let Some(entity) = tab.upgrade() else {
        return div().into_any_element();
    };
    let entity_id = entity.entity_id();
    let options = entity.read(cx).options.clone();

    let unix_socket_input = window.use_keyed_state(
        ("request-options-unix-socket", entity_id),
        cx,
        |window, cx| {
            let mut s = InputState::new(window, cx)
                .placeholder(tr!("docs_auth_ui.unix_socket_placeholder"));
            if !options.unix_socket.is_empty() {
                s.set_value(options.unix_socket.clone(), window, cx);
            }
            s
        },
    );
    if unix_socket_input.read(cx).value().as_ref() != options.unix_socket.as_str() {
        let value = options.unix_socket.clone();
        unix_socket_input.update(cx, |s, cx| s.set_value(value, window, cx));
    }
    let _unix_socket_locale_sub = window.use_keyed_state(
        ("request-options-unix-socket-locale", entity_id),
        cx,
        |window, cx| {
            let input = unix_socket_input.clone();
            cx.observe_global_in::<crate::i18n::Locale>(window, move |_, window, cx| {
                input.update(cx, |s, cx| {
                    s.set_placeholder(tr!("docs_auth_ui.unix_socket_placeholder"), window, cx)
                });
            })
        },
    );
    let tab_for_socket = tab.clone();
    let _unix_socket_sub = window.use_keyed_state(
        ("request-options-unix-socket-sub", entity_id),
        cx,
        |_, cx| {
            cx.subscribe(&unix_socket_input, move |_, input, ev: &InputEvent, cx| {
                if matches!(ev, InputEvent::Change) {
                    let raw = input.read(cx).value().to_string();
                    update(&tab_for_socket, cx, |o| {
                        if o.unix_socket != raw {
                            o.unix_socket = raw;
                        }
                    });
                }
            })
        },
    );

    let protocol = {
        let tab = tab.clone();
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
            )
    };

    let tls = {
        let tab = tab.clone();
        div()
            .id("request-options-tls")
            .role(Role::Group)
            .aria_label(tr!("request_options.tls"))
            .child(
                TabBar::new("request-options-tls-tabs")
                    .segmented()
                    .xsmall()
                    .selected_index(
                        TlsVersionPref::ALL
                            .iter()
                            .position(|p| *p == options.tls_version)
                            .unwrap_or(0),
                    )
                    .on_click(move |ix: &usize, _, cx| {
                        let Some(pref) = TlsVersionPref::ALL.get(*ix).copied() else {
                            return;
                        };
                        update(&tab, cx, |o| o.tls_version = pref);
                    })
                    .children(
                        TlsVersionPref::ALL
                            .iter()
                            .map(|p| Tab::new().label(tls_label(*p))),
                    ),
            )
    };

    let probe = {
        let tab = tab.clone();
        h_flex()
            .gap_3()
            .items_start()
            .justify_between()
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_0p5()
                    .child(field_label(tr!("request_options.security_probe"), cx))
                    .child(field_hint(tr!("request_options.security_probe_desc"), cx)),
            )
            .child(
                Switch::new("request-options-probe")
                    .small()
                    .checked(options.security_probe)
                    .accessibility_label(tr!("request_options.security_probe"))
                    .on_click(move |checked: &bool, _, cx| {
                        let checked = *checked;
                        update(&tab, cx, |o| o.security_probe = checked);
                    }),
            )
    };

    let fresh = {
        let tab = tab.clone();
        v_flex()
            .gap_0p5()
            .child(
                Checkbox::new("request-options-fresh")
                    .small()
                    .checked(options.fresh_connection)
                    .label(tr!("request_options.fresh_connection"))
                    .accessibility_label(tr!("request_options.fresh_connection"))
                    .on_click(move |checked: &bool, _, cx| {
                        let checked = *checked;
                        update(&tab, cx, |o| o.fresh_connection = checked);
                    }),
            )
            .child(field_hint(tr!("request_options.fresh_connection_desc"), cx).pl_6())
    };

    let no_pq = {
        let tab = tab.clone();
        v_flex()
            .gap_0p5()
            .child(
                Checkbox::new("request-options-no-pq")
                    .small()
                    .checked(options.disable_post_quantum)
                    .label(tr!("request_options.disable_pq"))
                    .accessibility_label(tr!("request_options.disable_pq"))
                    .on_click(move |checked: &bool, _, cx| {
                        let checked = *checked;
                        update(&tab, cx, |o| o.disable_post_quantum = checked);
                    }),
            )
            .child(field_hint(tr!("request_options.disable_pq_desc"), cx).pl_6())
    };

    let llm_content = {
        let tab = tab.clone();
        div()
            .id("request-options-llm-content")
            .role(Role::Group)
            .aria_label(tr!("llm_view.content_mode"))
            .child(
                TabBar::new("request-options-llm-content-tabs")
                    .segmented()
                    .xsmall()
                    .selected_index(match options.llm_content_mode {
                        None => 0,
                        Some(m) => m.index() + 1,
                    })
                    .on_click(move |ix: &usize, _, cx| {
                        let next = if *ix == 0 {
                            None
                        } else {
                            Some(LlmContentMode::from_index(*ix - 1))
                        };
                        update(&tab, cx, |o| o.llm_content_mode = next);
                    })
                    .child(Tab::new().label(tr!("request_settings.follow_global")))
                    .child(Tab::new().label(tr!("llm_view.render_mode")))
                    .child(Tab::new().label(tr!("llm_view.plain_mode")))
                    .child(Tab::new().label(tr!("response.sse_mode_raw"))),
            )
    };

    let llm_view = {
        let tab = tab.clone();
        div()
            .id("request-options-llm-view")
            .role(Role::Group)
            .aria_label(tr!("llm_view.view_mode"))
            .child(
                TabBar::new("request-options-llm-view-tabs")
                    .segmented()
                    .xsmall()
                    .selected_index(match options.llm_view_mode {
                        None => 0,
                        Some(m) => m.index() + 1,
                    })
                    .on_click(move |ix: &usize, _, cx| {
                        let next = if *ix == 0 {
                            None
                        } else {
                            Some(LlmViewMode::from_index(*ix - 1))
                        };
                        update(&tab, cx, |o| o.llm_view_mode = next);
                    })
                    .child(Tab::new().label(tr!("request_settings.follow_global")))
                    .child(Tab::new().label(tr!("llm_view.view_concise")))
                    .child(Tab::new().label(tr!("llm_view.view_advanced"))),
            )
    };

    let dns_quick = {
        let tab = tab.clone();
        let global_dns = crate::state::settings::current(cx).request.dns.clone();
        let dns_summary: SharedString = match &options.dns {
            RequestDnsOverride::FollowGlobal => match global_dns.mode {
                DnsMode::System => tr!("dns.req_desc_global_system"),
                DnsMode::Custom => tr!(
                    "dns.req_desc_global_custom",
                    count = global_dns.servers.iter().filter(|s| s.enabled).count()
                ),
            },
            RequestDnsOverride::System => tr!("dns.system_hint_empty"),
            RequestDnsOverride::Custom { .. } => tr!("dns.popover_custom_hint"),
        };
        let global_seed = global_dns;
        v_flex()
            .gap_1()
            .child(field_label(tr!("dns.title"), cx))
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
                                let seed = global_seed.clone();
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
                            .child(Tab::new().label(tr!("dns.mode_follow_global")))
                            .child(Tab::new().label(tr!("dns.mode_system")))
                            .child(Tab::new().label(tr!("dns.mode_custom"))),
                    ),
            )
            .child(field_hint(dns_summary, cx))
    };

    let all_settings = {
        let tab = tab.clone();
        Button::new("request-options-all-settings")
            .ghost()
            .xsmall()
            .label(tr!("request_options.all_settings"))
            .on_click(move |_, _, cx| {
                if let Some(t) = tab.upgrade() {
                    t.update(cx, |t, cx| {
                        t.request_section = RequestSection::Settings;
                        cx.notify();
                    });
                }
            })
    };

    let unix_socket_disabled = cfg!(windows);
    let unix_socket = v_flex()
        .gap_1()
        .child(field_label(tr!("docs_auth_ui.unix_socket"), cx))
        .child(
            Input::new(&unix_socket_input)
                .small()
                .disabled(unix_socket_disabled)
                .aria_label(tr!("docs_auth_ui.unix_socket")),
        )
        .child(field_hint(
            if unix_socket_disabled {
                tr!("docs_auth_ui.unix_socket_windows_hint")
            } else {
                tr!("docs_auth_ui.unix_socket_hint")
            },
            cx,
        ));

    let reset = {
        let tab = tab.clone();
        let unix_socket_reset = unix_socket_input.clone();
        Button::new("request-options-reset")
            .ghost()
            .xsmall()
            .label(tr!("request_options.reset"))
            .disabled(options.is_default())
            .on_click(move |_, window, cx| {
                update(&tab, cx, |o| *o = RequestOptions::default());
                unix_socket_reset.update(cx, |s, cx| s.set_value("", window, cx));
            })
    };

    v_flex()
        .w(rems(20.))
        .gap_3()
        .child(
            v_flex()
                .gap_0p5()
                .child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(tr!("request_options.title")),
                )
                .child(field_hint(tr!("request_options.subtitle"), cx)),
        )
        .child(
            v_flex()
                .gap_1()
                .child(field_label(tr!("request_options.protocol"), cx))
                .child(protocol)
                .when(options.http_version == HttpVersionPref::Auto, |v| {
                    v.child(field_hint(tr!("url_bar.http_version_auto_hint"), cx))
                })
                .when(options.http_version == HttpVersionPref::Http3, |v| {
                    v.child(field_hint(tr!("request_options.http3_desc"), cx))
                }),
        )
        .child(
            v_flex()
                .gap_1()
                .child(field_label(tr!("request_options.tls"), cx))
                .child(tls)
                .child(field_hint(tr!("request_options.tls_desc"), cx))
                // QUIC 只有 TLS 1.3：组合不成立时当场说清楚，不等发出去才报错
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
                ),
        )
        .child(div().h(px(1.)).bg(cx.theme().border))
        .child(
            v_flex()
                .gap_2()
                .child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(tr!("llm_view.settings_group")),
                )
                .child(
                    v_flex()
                        .gap_1()
                        .child(field_label(tr!("llm_view.content_mode"), cx))
                        .child(llm_content),
                )
                .child(
                    v_flex()
                        .gap_1()
                        .child(field_label(tr!("llm_view.view_mode"), cx))
                        .child(llm_view),
                ),
        )
        .child(div().h(px(1.)).bg(cx.theme().border))
        .child(dns_quick)
        .child(div().h(px(1.)).bg(cx.theme().border))
        .child(probe)
        .child(div().h(px(1.)).bg(cx.theme().border))
        .child(
            v_flex()
                .gap_2()
                .child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(tr!("request_options.experimental")),
                )
                .child(fresh)
                .child(no_pq)
                .child(unix_socket),
        )
        .child(h_flex().justify_between().child(all_settings).child(reset))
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
    use super::{HttpVersionPref, RequestOptions, has_extra};

    #[test]
    fn dot_ignores_protocol_only_changes() {
        let mut o = RequestOptions::default();
        assert!(!has_extra(&o));
        o.http_version = HttpVersionPref::Http2;
        assert!(!has_extra(&o), "协议已写在按钮上");
        o.fresh_connection = true;
        assert!(has_extra(&o));
    }

    #[test]
    fn unix_socket_triggers_extra_dot_and_non_default() {
        let mut o = RequestOptions::default();
        assert!(o.is_default());
        assert!(!has_extra(&o));
        o.unix_socket = "/var/run/docker.sock".into();
        assert!(!o.is_default());
        assert!(has_extra(&o));
    }
}
