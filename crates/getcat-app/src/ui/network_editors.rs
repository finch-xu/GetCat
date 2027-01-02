//! Shared, closure-backed Network & Security configuration editors and 3-tier scope chrome
//! reused identically across Global Settings, Workspace Settings, and Per-Request Settings.

use std::path::PathBuf;
use std::rc::Rc;

use getcat_core::dns::parse_dns_server;
use getcat_core::model::{
    ClientCert, ClientCertKind, DnsIpStrategy, DnsMode, DnsSettings, DnsStrategy, KeyValue,
    ListMergeMode, ProxyMode, ProxySettings,
};
use getcat_core::workspace::SettingSource;
use gpui_kit::component::{
    ActiveTheme, IconName, Sizable as _,
    button::{Button, ButtonVariants},
    checkbox::Checkbox,
    h_flex,
    input::{Input, InputEvent, InputState},
    tab::{Tab, TabBar},
    tag::Tag,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Div, Entity, Focusable as _, FontWeight, Hsla,
    InteractiveElement, IntoElement, ParentElement, PathPromptOptions, Render, Role, SharedString,
    StatefulInteractiveElement as _, Styled, Subscription, Window, div, px,
};

use crate::i18n::{Locale, tr};
use crate::theme;
use crate::ui::kv_table::{TABLE_SIZE, row_aria_label};

/// Localized short label for a configuration [`SettingSource`].
pub(crate) fn source_label(source: SettingSource) -> SharedString {
    match source {
        SettingSource::Global => tr!("scope_settings.source_global"),
        SettingSource::WorkspaceShared => tr!("scope_settings.source_ws_shared"),
        SettingSource::WorkspaceLocal => tr!("scope_settings.source_ws_local"),
        SettingSource::Request => tr!("scope_settings.source_request"),
    }
}

/// Accent color associated with an explicit override source (None for inherited / baseline).
pub(crate) fn override_accent_color(source: SettingSource, cx: &App) -> Option<Hsla> {
    match source {
        SettingSource::Global => None,
        SettingSource::WorkspaceShared => Some(cx.theme().success),
        SettingSource::WorkspaceLocal => Some(theme::accent_foreground(cx)),
        SettingSource::Request => Some(cx.theme().warning),
    }
}

/// Compact pill tag representing a configuration source tier.
pub(crate) fn source_tag(source: SettingSource, cx: &App) -> AnyElement {
    let label = source_label(source);
    match source {
        SettingSource::Global => Tag::secondary().xsmall().child(label).into_any_element(),
        SettingSource::WorkspaceShared => {
            let c = cx.theme().success;
            Tag::custom(c, c, c)
                .outline()
                .xsmall()
                .child(label)
                .into_any_element()
        }
        SettingSource::WorkspaceLocal => {
            let c = theme::accent_foreground(cx);
            Tag::custom(c, c, c)
                .outline()
                .xsmall()
                .child(label)
                .into_any_element()
        }
        SettingSource::Request => {
            let c = cx.theme().warning;
            Tag::custom(c, c, c)
                .outline()
                .xsmall()
                .child(label)
                .into_any_element()
        }
    }
}

/// Compact pill tag shown when a field is inheriting from a parent tier.
pub(crate) fn inherited_tag(parent: SettingSource, _cx: &App) -> AnyElement {
    Tag::secondary()
        .xsmall()
        .child(tr!(
            "scope_settings.inherited_from",
            source = source_label(parent)
        ))
        .into_any_element()
}

/// Renders a polished card with a subtle 3px rounded inner left accent bar when overridden
/// at the current tier, keeping the outer 1px border geometry crisp on all four corners.
pub(crate) fn scoped_card_with_body(
    override_source: Option<SettingSource>,
    body: Div,
    cx: &App,
) -> Div {
    let border = cx.theme().border;
    let accent = override_source.and_then(|s| override_accent_color(s, cx));
    h_flex()
        .w_full()
        .items_stretch()
        .p_3p5()
        .gap_3()
        .rounded(cx.theme().radius_lg)
        .border_1()
        .border_color(border)
        .bg(cx.theme().group_box)
        .when_some(accent, |row, color| {
            row.child(
                div()
                    .w(px(3.))
                    .flex_none()
                    .self_stretch()
                    .rounded_full()
                    .bg(color),
            )
        })
        .child(body.flex_1().min_w_0())
}

/// Compact read-only preview of an inherited [`DnsSettings`] block.
pub(crate) fn render_dns_preview(dns: &DnsSettings, cx: &App) -> AnyElement {
    let muted = cx.theme().muted_foreground;
    let mono = cx.theme().mono_font_family.clone();
    let border = cx.theme().border;
    let radius = cx.theme().radius;

    if dns.mode == DnsMode::System {
        let servers = getcat_core::dns::system_nameservers();
        let detail: SharedString = if servers.is_empty() {
            tr!("scope_settings.preview_dns_system")
        } else {
            let list = servers
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", ");
            tr!("dns.system_hint_servers", servers = list)
        };
        return div()
            .w_full()
            .px_3()
            .py_2()
            .rounded(radius)
            .border_1()
            .border_color(border.opacity(0.7))
            .bg(cx.theme().secondary.opacity(0.45))
            .text_xs()
            .font_family(mono)
            .text_color(muted)
            .child(detail)
            .into_any_element();
    }

    let enabled_count = dns.servers.iter().filter(|s| s.enabled).count();
    let strat = match dns.strategy {
        DnsStrategy::Sequential => tr!("dns.strategy_sequential"),
        DnsStrategy::Concurrent => tr!("dns.strategy_concurrent"),
    };
    let ip = match dns.ip_strategy {
        DnsIpStrategy::DualStack => tr!("dns.ip_dual"),
        DnsIpStrategy::Ipv4Only => tr!("dns.ip_v4_only"),
        DnsIpStrategy::Ipv6Only => tr!("dns.ip_v6_only"),
        DnsIpStrategy::Ipv4First => tr!("dns.ip_v4_first"),
        DnsIpStrategy::Ipv6First => tr!("dns.ip_v6_first"),
    };
    let meta_line = tr!(
        "scope_settings.preview_dns_custom",
        count = enabled_count,
        strategy = strat,
        ip = ip,
        timeout = dns.clamped_timeout_ms()
    );

    v_flex()
        .w_full()
        .px_3()
        .py_2()
        .gap_1p5()
        .rounded(radius)
        .border_1()
        .border_color(border.opacity(0.7))
        .bg(cx.theme().secondary.opacity(0.45))
        .child(div().text_xs().text_color(muted).child(meta_line))
        .when(!dns.servers.is_empty(), |col| {
            col.children(dns.servers.iter().map(|srv| {
                let parsed = (!srv.uses_variables()).then(|| parse_dns_server(srv));
                let badge: SharedString = match &parsed {
                    None => tr!("dns.variable_tag"),
                    Some(Ok(p)) => p.protocol.label().into(),
                    Some(Err(_)) => tr!("dns.invalid_tag"),
                };
                let is_encrypted = matches!(parsed, Some(Ok(ref p)) if p.protocol.is_encrypted());
                let tag = if matches!(parsed, Some(Err(_))) {
                    Tag::danger().xsmall().child(badge)
                } else if is_encrypted {
                    let s = cx.theme().success;
                    Tag::custom(s, s, s).outline().xsmall().child(badge)
                } else {
                    Tag::secondary().xsmall().child(badge)
                };
                h_flex()
                    .w_full()
                    .gap_2()
                    .items_center()
                    .when(!srv.enabled, |h| h.opacity(0.5))
                    .child(tag)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_family(mono.clone())
                            .text_xs()
                            .child(srv.address.clone()),
                    )
                    .when(!srv.bootstrap_ip.is_empty(), |h| {
                        h.child(
                            div()
                                .flex_none()
                                .text_xs()
                                .text_color(muted)
                                .child(tr!("dns.bootstrap_tag", ip = srv.bootstrap_ip.clone())),
                        )
                    })
            }))
        })
        .into_any_element()
}

/// Compact human-readable proxy summary string.
pub(crate) fn proxy_summary(proxy: &ProxySettings) -> SharedString {
    match proxy.mode {
        ProxyMode::System => tr!("settings.proxy_system"),
        ProxyMode::None => tr!("settings.proxy_none"),
        ProxyMode::Manual => {
            if proxy.url.trim().is_empty() {
                tr!("settings.proxy_manual")
            } else {
                proxy.url.trim().to_string().into()
            }
        }
    }
}

/// Compact read-only preview of an inherited [`ProxySettings`] block.
pub(crate) fn render_proxy_preview(proxy: &ProxySettings, cx: &App) -> AnyElement {
    let muted = cx.theme().muted_foreground;
    let mono = cx.theme().mono_font_family.clone();
    h_flex()
        .w_full()
        .px_3()
        .py_2()
        .gap_2()
        .items_center()
        .justify_between()
        .flex_wrap()
        .rounded(cx.theme().radius)
        .border_1()
        .border_color(cx.theme().border.opacity(0.7))
        .bg(cx.theme().secondary.opacity(0.45))
        .child(
            div()
                .text_xs()
                .font_family(mono.clone())
                .text_color(cx.theme().foreground)
                .child(proxy_summary(proxy)),
        )
        .when(
            proxy.mode == ProxyMode::Manual && !proxy.no_proxy.trim().is_empty(),
            |h| {
                h.child(
                    div()
                        .text_xs()
                        .font_family(mono)
                        .text_color(muted)
                        .truncate()
                        .child(format!("NO_PROXY: {}", proxy.no_proxy.trim())),
                )
            },
        )
        .into_any_element()
}

/// Compact read-only preview of inherited host resolve overrides.
pub(crate) fn render_resolve_overrides_preview(entries: &[KeyValue], cx: &App) -> AnyElement {
    let muted = cx.theme().muted_foreground;
    let mono = cx.theme().mono_font_family.clone();
    v_flex()
        .w_full()
        .px_3()
        .py_2()
        .gap_1()
        .rounded(cx.theme().radius)
        .border_1()
        .border_color(cx.theme().border.opacity(0.7))
        .bg(cx.theme().secondary.opacity(0.45))
        .when(entries.is_empty(), |v| {
            v.child(
                div()
                    .text_xs()
                    .text_color(muted)
                    .child(tr!("scope_settings.preview_hosts_empty")),
            )
        })
        .children(entries.iter().map(|row| {
            div()
                .text_xs()
                .font_family(mono.clone())
                .text_color(if row.enabled {
                    cx.theme().foreground
                } else {
                    muted
                })
                .when(!row.enabled, |d| d.opacity(0.55))
                .truncate()
                .child(format!("{} → {}", row.key, row.value))
        }))
        .into_any_element()
}

/// Compact read-only preview of inherited custom root CA certificate paths.
pub(crate) fn render_custom_ca_preview(paths: &[PathBuf], cx: &App) -> AnyElement {
    let muted = cx.theme().muted_foreground;
    v_flex()
        .w_full()
        .px_3()
        .py_2()
        .gap_1()
        .rounded(cx.theme().radius)
        .border_1()
        .border_color(cx.theme().border.opacity(0.7))
        .bg(cx.theme().secondary.opacity(0.45))
        .when(paths.is_empty(), |v| {
            v.child(
                div()
                    .text_xs()
                    .text_color(muted)
                    .child(tr!("scope_settings.preview_ca_empty")),
            )
        })
        .children(paths.iter().map(|p| {
            let name = p
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| p.to_string_lossy().into_owned());
            div().text_xs().truncate().child(name)
        }))
        .into_any_element()
}

/// Compact read-only preview of inherited mTLS client certificates.
pub(crate) fn render_client_certs_preview(certs: &[ClientCert], cx: &App) -> AnyElement {
    let muted = cx.theme().muted_foreground;
    v_flex()
        .w_full()
        .px_3()
        .py_2()
        .gap_1()
        .rounded(cx.theme().radius)
        .border_1()
        .border_color(cx.theme().border.opacity(0.7))
        .bg(cx.theme().secondary.opacity(0.45))
        .when(certs.is_empty(), |v| {
            v.child(
                div()
                    .text_xs()
                    .text_color(muted)
                    .child(tr!("scope_settings.preview_certs_empty")),
            )
        })
        .children(certs.iter().map(|c| {
            let kind = match &c.kind {
                ClientCertKind::Pem { .. } => "PEM",
                ClientCertKind::Pkcs12 { .. } => "PKCS#12",
            };
            h_flex()
                .gap_2()
                .items_center()
                .child(Tag::secondary().xsmall().child(kind))
                .child(div().text_xs().truncate().child(c.host.clone()))
        }))
        .into_any_element()
}

/// Segmented `Append | Replace` toggle row for list-valued overrides.
pub(crate) fn render_list_merge_mode_row(
    id: &'static str,
    mode: ListMergeMode,
    on_change: impl Fn(ListMergeMode, &mut Window, &mut App) + 'static,
    cx: &App,
) -> AnyElement {
    h_flex()
        .w_full()
        .items_center()
        .justify_between()
        .gap_2()
        .child(
            div()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(tr!("scope_settings.merge_mode_label")),
        )
        .child(
            div()
                .id(id)
                .role(Role::Group)
                .aria_label(tr!("scope_settings.merge_mode_label"))
                .child(
                    TabBar::new((id, 1usize))
                        .segmented()
                        .xsmall()
                        .selected_index(mode.index())
                        .on_click(move |ix: &usize, window, cx| {
                            on_change(ListMergeMode::from_index(*ix), window, cx);
                        })
                        .child(Tab::new().label(tr!("scope_settings.merge_append")))
                        .child(Tab::new().label(tr!("scope_settings.merge_replace"))),
                ),
        )
        .into_any_element()
}

// ---------------------------------------------------------------------------
// ProxyConfigEditor (reused identically across Global / Workspace / Request)
// ---------------------------------------------------------------------------

type ReadProxyFn = Rc<dyn Fn(&App) -> ProxySettings>;
type ChangeProxyFn = Rc<dyn Fn(ProxySettings, &mut App)>;

pub(crate) struct ProxyConfigEditor {
    id_prefix: &'static str,
    url: Entity<InputState>,
    no_proxy: Entity<InputState>,
    read_current: ReadProxyFn,
    on_change: ChangeProxyFn,
    _subs: Vec<Subscription>,
}

impl ProxyConfigEditor {
    pub(crate) fn new(
        id_prefix: &'static str,
        initial: ProxySettings,
        read_current: impl Fn(&App) -> ProxySettings + 'static,
        on_change: impl Fn(ProxySettings, &mut App) + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let read_current: ReadProxyFn = Rc::new(read_current);
        let on_change: ChangeProxyFn = Rc::new(on_change);

        let url = cx.new(|cx| {
            let mut s = InputState::new(window, cx)
                .placeholder(tr!("workspaces.overrides_proxy_placeholder"));
            s.set_value(initial.url.clone(), window, cx);
            s
        });
        let no_proxy = cx.new(|cx| {
            let mut s = InputState::new(window, cx).placeholder("localhost, 127.0.0.1, .internal");
            s.set_value(initial.no_proxy.clone(), window, cx);
            s
        });

        let subs = vec![
            cx.subscribe_in(&url, window, |this, input, ev: &InputEvent, _, cx| {
                if matches!(
                    ev,
                    InputEvent::Change | InputEvent::Blur | InputEvent::PressEnter { .. }
                ) {
                    let val = input.read(cx).value().to_string();
                    this.mutate(cx, |p| {
                        if p.url != val {
                            p.url = val;
                        }
                    });
                }
            }),
            cx.subscribe_in(&no_proxy, window, |this, input, ev: &InputEvent, _, cx| {
                if matches!(
                    ev,
                    InputEvent::Change | InputEvent::Blur | InputEvent::PressEnter { .. }
                ) {
                    let val = input.read(cx).value().to_string();
                    this.mutate(cx, |p| {
                        if p.no_proxy != val {
                            p.no_proxy = val;
                        }
                    });
                }
            }),
            cx.observe_global_in::<Locale>(window, |this, window, cx| {
                this.url.update(cx, |s, cx| {
                    s.set_placeholder(tr!("workspaces.overrides_proxy_placeholder"), window, cx)
                });
            }),
        ];

        Self {
            id_prefix,
            url,
            no_proxy,
            read_current,
            on_change,
            _subs: subs,
        }
    }

    fn mutate(&mut self, cx: &mut Context<Self>, f: impl FnOnce(&mut ProxySettings)) {
        let before = (self.read_current)(cx);
        let mut next = before.clone();
        f(&mut next);
        if next != before {
            (self.on_change)(next, cx);
            cx.notify();
        }
    }
}

impl Render for ProxyConfigEditor {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let proxy = (self.read_current)(cx);
        let muted = cx.theme().muted_foreground;
        let prefix = self.id_prefix;

        if self.url.read(cx).value().as_ref() != proxy.url.as_str()
            && !self.url.read(cx).focus_handle(cx).is_focused(window)
        {
            let v = proxy.url.clone();
            self.url.update(cx, |s, cx| s.set_value(v, window, cx));
        }
        if self.no_proxy.read(cx).value().as_ref() != proxy.no_proxy.as_str()
            && !self.no_proxy.read(cx).focus_handle(cx).is_focused(window)
        {
            let v = proxy.no_proxy.clone();
            self.no_proxy.update(cx, |s, cx| s.set_value(v, window, cx));
        }

        let err = proxy.validate().err();

        v_flex()
            .id((prefix, 0usize))
            .w_full()
            .gap_2p5()
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .child(tr!("settings.proxy_mode")),
                    )
                    .child(
                        div()
                            .id((prefix, 1usize))
                            .role(Role::Group)
                            .aria_label(tr!("settings.proxy_mode"))
                            .child(
                                TabBar::new((prefix, 2usize))
                                    .segmented()
                                    .xsmall()
                                    .selected_index(proxy.mode.index())
                                    .on_click(cx.listener(|this, ix: &usize, _, cx| {
                                        let mode = ProxyMode::from_index(*ix);
                                        this.mutate(cx, |p| p.mode = mode);
                                    }))
                                    .child(Tab::new().label(tr!("settings.proxy_system")))
                                    .child(Tab::new().label(tr!("settings.proxy_manual")))
                                    .child(Tab::new().label(tr!("settings.proxy_none"))),
                            ),
                    ),
            )
            .when(proxy.mode == ProxyMode::Manual, |col| {
                col.child(
                    v_flex()
                        .w_full()
                        .gap_1()
                        .child(
                            div()
                                .text_xs()
                                .text_color(muted)
                                .child(tr!("settings.proxy_url")),
                        )
                        .child(
                            Input::new(&self.url)
                                .small()
                                .aria_label(tr!("settings.proxy_url")),
                        ),
                )
                .child(
                    v_flex()
                        .w_full()
                        .gap_1()
                        .child(
                            div()
                                .text_xs()
                                .text_color(muted)
                                .child(tr!("settings.proxy_no_proxy")),
                        )
                        .child(
                            Input::new(&self.no_proxy)
                                .small()
                                .aria_label(tr!("settings.proxy_no_proxy")),
                        ),
                )
                .when_some(err, |col, error| {
                    col.child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().danger)
                            .child(tr!("settings.proxy_invalid", error = error.to_string())),
                    )
                })
            })
    }
}

// ---------------------------------------------------------------------------
// ResolveOverridesEditor (reused identically across Global / Workspace / Request)
// Uses the exact same inline-editable Headers-style table paradigm as KvTable & DnsConfigEditor.
// ---------------------------------------------------------------------------

type ReadKvListFn = Rc<dyn Fn(&App) -> Vec<KeyValue>>;
type ChangeKvListFn = Rc<dyn Fn(Vec<KeyValue>, &mut App)>;
type ReadInheritedKvFn = Rc<dyn Fn(&App) -> Vec<KeyValue>>;

struct ResolveRow {
    enabled: bool,
    host: Entity<InputState>,
    ip: Entity<InputState>,
    _subs: Vec<Subscription>,
}

pub(crate) struct ResolveOverridesEditor {
    id_prefix: &'static str,
    rows: Vec<ResolveRow>,
    last_synced_rows: Vec<KeyValue>,
    read_current: ReadKvListFn,
    on_change: ChangeKvListFn,
    read_inherited: Option<ReadInheritedKvFn>,
    _subscriptions: Vec<Subscription>,
}

impl ResolveOverridesEditor {
    pub(crate) fn new(
        id_prefix: &'static str,
        read_current: impl Fn(&App) -> Vec<KeyValue> + 'static,
        on_change: impl Fn(Vec<KeyValue>, &mut App) + 'static,
        read_inherited: Option<ReadInheritedKvFn>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let subs = vec![cx.observe_global_in::<Locale>(window, |this, window, cx| {
            this.refresh_placeholders(window, cx);
        })];
        let mut editor = Self {
            id_prefix,
            rows: Vec::new(),
            last_synced_rows: Vec::new(),
            read_current: Rc::new(read_current),
            on_change: Rc::new(on_change),
            read_inherited,
            _subscriptions: subs,
        };
        editor.push_row(true, "", "", window, cx);
        editor
    }

    fn refresh_placeholders(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let host_ph = tr!("docs_auth_ui.resolve_override_host_placeholder");
        let ip_ph = tr!("docs_auth_ui.resolve_override_ip_placeholder");
        for row in &self.rows {
            row.host
                .update(cx, |s, cx| s.set_placeholder(host_ph.clone(), window, cx));
            row.ip
                .update(cx, |s, cx| s.set_placeholder(ip_ph.clone(), window, cx));
        }
    }

    fn push_row(
        &mut self,
        enabled: bool,
        host: &str,
        ip: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let host_state = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(tr!("docs_auth_ui.resolve_override_host_placeholder"))
                .default_value(host.to_string())
        });
        let ip_state = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(tr!("docs_auth_ui.resolve_override_ip_placeholder"))
                .default_value(ip.to_string())
        });
        let subs = vec![
            cx.subscribe_in(&host_state, window, Self::on_row_input),
            cx.subscribe_in(&ip_state, window, Self::on_row_input),
        ];
        self.rows.push(ResolveRow {
            enabled,
            host: host_state,
            ip: ip_state,
            _subs: subs,
        });
    }

    fn rebuild_rows(&mut self, entries: &[KeyValue], window: &mut Window, cx: &mut Context<Self>) {
        self.rows.clear();
        for row in entries {
            self.push_row(row.enabled, &row.key, &row.value, window, cx);
        }
        self.push_row(true, "", "", window, cx);
        self.last_synced_rows = entries.to_vec();
    }

    fn row_is_empty(row: &ResolveRow, cx: &App) -> bool {
        row.host.read(cx).value().trim().is_empty() && row.ip.read(cx).value().trim().is_empty()
    }

    fn ensure_trailing_empty_row(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.rows.last().is_some_and(|r| Self::row_is_empty(r, cx)) {
            self.push_row(true, "", "", window, cx);
        }
    }

    fn sync_rows_to_model(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.ensure_trailing_empty_row(window, cx);
        let valid: Vec<KeyValue> = self
            .rows
            .iter()
            .filter_map(|r| {
                let host = r.host.read(cx).value().trim().to_string();
                let ip = r.ip.read(cx).value().trim().to_string();
                if host.is_empty() || ip.parse::<std::net::IpAddr>().is_err() {
                    return None;
                }
                let mut kv = KeyValue::new(host, ip);
                kv.enabled = r.enabled;
                Some(kv)
            })
            .collect();
        self.last_synced_rows = valid.clone();
        (self.on_change)(valid, cx);
        cx.notify();
    }

    fn on_row_input(
        &mut self,
        _: &Entity<InputState>,
        ev: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if matches!(ev, InputEvent::Change) {
            self.sync_rows_to_model(window, cx);
        }
    }

    #[cfg(test)]
    pub(crate) fn add_entry(&mut self, host: String, ip: String, cx: &mut Context<Self>) -> bool {
        let host = host.trim().to_string();
        let ip = ip.trim().to_string();
        if host.is_empty() {
            return false;
        }
        if ip.parse::<std::net::IpAddr>().is_err() {
            return false;
        }
        let mut rows = (self.read_current)(cx);
        rows.push(KeyValue::new(host, ip));
        (self.on_change)(rows, cx);
        cx.notify();
        true
    }

    fn toggle(&mut self, index: usize, enabled: bool, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(row) = self.rows.get_mut(index) {
            row.enabled = enabled;
            self.sync_rows_to_model(window, cx);
        }
    }

    fn remove(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if index < self.rows.len() {
            self.rows.remove(index);
        }
        self.sync_rows_to_model(window, cx);
    }
}

impl Render for ResolveOverridesEditor {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let current_rows = (self.read_current)(cx);
        if current_rows != self.last_synced_rows {
            self.rebuild_rows(&current_rows, window, cx);
        } else if self.rows.is_empty() {
            self.push_row(true, "", "", window, cx);
        }

        let muted = cx.theme().muted_foreground;
        let mono = cx.theme().mono_font_family.clone();
        let border = cx.theme().border;
        let row_border = cx.theme().table_row_border;
        let hover_bg = cx.theme().table_hover;
        let inherited = self
            .read_inherited
            .as_ref()
            .map(|f| f(cx))
            .unwrap_or_default();
        let prefix = self.id_prefix;
        let total_rows = self.rows.len();

        let mut first_error: Option<SharedString> = None;

        let table_header = h_flex()
            .w_full()
            .h(TABLE_SIZE.table_row_height() - px(2.))
            .flex_none()
            .bg(cx.theme().table_head)
            .border_b_1()
            .border_color(row_border)
            .text_xs()
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(cx.theme().table_head_foreground)
            .child(div().w_8().flex_none())
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .flex()
                    .items_center()
                    .px_2()
                    .border_r_1()
                    .border_color(row_border)
                    .child(tr!("docs_auth_ui.resolve_override_host")),
            )
            .child(
                div()
                    .w(px(156.))
                    .flex_none()
                    .h_full()
                    .flex()
                    .items_center()
                    .px_2()
                    .border_r_1()
                    .border_color(row_border)
                    .child(tr!("docs_auth_ui.resolve_override_ip")),
            )
            .child(div().w_8().flex_none());

        let row_views: Vec<_> = self
            .rows
            .iter()
            .enumerate()
            .map(|(ix, row)| {
                let is_empty = Self::row_is_empty(row, cx);
                let is_last = ix + 1 == total_rows;
                let enabled = row.enabled;
                let host_val = row.host.read(cx).value().trim().to_string();
                let ip_val = row.ip.read(cx).value().trim().to_string();
                if !is_empty && first_error.is_none() {
                    if host_val.is_empty() {
                        first_error = Some(tr!("docs_auth_ui.resolve_override_error_host"));
                    } else if !ip_val.is_empty() && ip_val.parse::<std::net::IpAddr>().is_err() {
                        first_error = Some(tr!("docs_auth_ui.resolve_override_error_ip"));
                    }
                }
                let toggle_aria = row_aria_label(ix, &tr!("kv.enabled"));
                let host_aria = row_aria_label(ix, &tr!("docs_auth_ui.resolve_override_host"));
                let ip_aria = row_aria_label(ix, &tr!("docs_auth_ui.resolve_override_ip"));
                let remove_aria = row_aria_label(ix, &tr!("kv.remove"));

                h_flex()
                    .id((prefix, 1000 + ix))
                    .w_full()
                    .h(TABLE_SIZE.table_row_height())
                    .flex_none()
                    .when(!is_last, |h| h.border_b_1().border_color(row_border))
                    .hover(|d| d.bg(hover_bg))
                    .child(
                        div()
                            .id((prefix, 2000 + ix))
                            .role(Role::Group)
                            .aria_label(toggle_aria.clone())
                            .w_8()
                            .h_full()
                            .flex_none()
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(
                                Checkbox::new((prefix, 2500 + ix))
                                    .checked(enabled)
                                    .tooltip(toggle_aria)
                                    .on_click(cx.listener(move |this, val: &bool, window, cx| {
                                        this.toggle(ix, *val, window, cx);
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .flex()
                            .items_center()
                            .border_r_1()
                            .border_color(row_border)
                            .when(!enabled && !is_empty, |d| d.opacity(0.55))
                            .child(
                                Input::new(&row.host)
                                    .small()
                                    .appearance(false)
                                    .w_full()
                                    .aria_label(host_aria),
                            ),
                    )
                    .child(
                        div()
                            .w(px(156.))
                            .flex_none()
                            .h_full()
                            .flex()
                            .items_center()
                            .border_r_1()
                            .border_color(row_border)
                            .when(!enabled && !is_empty, |d| d.opacity(0.55))
                            .child(
                                Input::new(&row.ip)
                                    .small()
                                    .appearance(false)
                                    .w_full()
                                    .aria_label(ip_aria),
                            ),
                    )
                    .child(
                        div()
                            .w_8()
                            .h_full()
                            .flex_none()
                            .flex()
                            .items_center()
                            .justify_center()
                            .when(!is_empty, |d| {
                                d.child(
                                    Button::new((prefix, 3000 + ix))
                                        .ghost()
                                        .xsmall()
                                        .icon(IconName::Close)
                                        .accessibility_label(remove_aria.clone())
                                        .tooltip(remove_aria)
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.remove(ix, window, cx);
                                        })),
                                )
                            }),
                    )
            })
            .collect();

        v_flex()
            .id((prefix, 0usize))
            .w_full()
            .gap_2()
            .when(!inherited.is_empty(), |el| {
                el.child(
                    v_flex()
                        .w_full()
                        .gap_1()
                        .px_2p5()
                        .py_2()
                        .rounded(cx.theme().radius)
                        .bg(cx.theme().secondary.opacity(0.4))
                        .child(
                            div()
                                .text_xs()
                                .text_color(muted)
                                .child(tr!("scope_settings.inherited_entries_label")),
                        )
                        .children(inherited.iter().map(|inh| {
                            let shadowed = current_rows
                                .iter()
                                .any(|r| r.key.trim().eq_ignore_ascii_case(inh.key.trim()));
                            h_flex()
                                .w_full()
                                .gap_2()
                                .items_center()
                                .justify_between()
                                .opacity(if shadowed { 0.45 } else { 0.8 })
                                .child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .font_family(mono.clone())
                                        .text_xs()
                                        .when(shadowed, |d| d.line_through())
                                        .child(format!("{} → {}", inh.key, inh.value)),
                                )
                                .when(shadowed, |h| {
                                    h.child(
                                        Tag::secondary()
                                            .xsmall()
                                            .child(tr!("scope_settings.shadowed_badge")),
                                    )
                                })
                        })),
                )
            })
            .child(
                v_flex()
                    .w_full()
                    .rounded(cx.theme().radius)
                    .border_1()
                    .border_color(border)
                    .bg(cx.theme().table)
                    .overflow_hidden()
                    .child(table_header)
                    .children(row_views),
            )
            .when_some(first_error, |el, error| {
                el.child(div().text_xs().text_color(cx.theme().danger).child(error))
            })
    }
}

// ---------------------------------------------------------------------------
// CustomCaCertsEditor (reused identically across Global / Workspace)
// ---------------------------------------------------------------------------

type ReadPathsFn = Rc<dyn Fn(&App) -> Vec<PathBuf>>;
type ChangePathsFn = Rc<dyn Fn(Vec<PathBuf>, &mut App)>;

pub(crate) struct CustomCaCertsEditor {
    id_prefix: &'static str,
    error: Option<SharedString>,
    read_current: ReadPathsFn,
    on_change: ChangePathsFn,
    read_inherited: Option<ReadPathsFn>,
}

impl CustomCaCertsEditor {
    pub(crate) fn new(
        id_prefix: &'static str,
        read_current: impl Fn(&App) -> Vec<PathBuf> + 'static,
        on_change: impl Fn(Vec<PathBuf>, &mut App) + 'static,
        read_inherited: Option<ReadPathsFn>,
    ) -> Self {
        Self {
            id_prefix,
            error: None,
            read_current: Rc::new(read_current),
            on_change: Rc::new(on_change),
            read_inherited,
        }
    }

    fn choose(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some(tr!("docs_auth_ui.custom_ca_add")),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = rx.await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                for path in paths {
                    this.add_path(path, cx);
                }
            });
        })
        .detach();
    }

    pub(crate) fn add_path(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let mut certs = (self.read_current)(cx);
        if certs.iter().any(|p| p == &path) {
            self.error = Some(tr!("docs_auth_ui.custom_ca_error_duplicate"));
            cx.notify();
            return;
        }
        let bytes = match std::fs::read(&path) {
            Ok(bytes) => bytes,
            Err(err) => {
                self.error = Some(tr!(
                    "docs_auth_ui.custom_ca_error_read",
                    error = err.to_string()
                ));
                cx.notify();
                return;
            }
        };
        let text = String::from_utf8_lossy(&bytes);
        if !text.contains("-----BEGIN CERTIFICATE-----") {
            self.error = Some(tr!("docs_auth_ui.custom_ca_error_invalid"));
            cx.notify();
            return;
        }
        certs.push(path);
        (self.on_change)(certs, cx);
        self.error = None;
        cx.notify();
    }

    fn remove(&mut self, index: usize, cx: &mut Context<Self>) {
        let mut certs = (self.read_current)(cx);
        if index < certs.len() {
            certs.remove(index);
            (self.on_change)(certs, cx);
        }
        self.error = None;
        cx.notify();
    }
}

impl Render for CustomCaCertsEditor {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let certs = (self.read_current)(cx);
        let inherited = self
            .read_inherited
            .as_ref()
            .map(|f| f(cx))
            .unwrap_or_default();
        let prefix = self.id_prefix;

        v_flex()
            .id((prefix, 0usize))
            .w_full()
            .gap_2()
            .when(!inherited.is_empty(), |el| {
                el.child(
                    v_flex()
                        .w_full()
                        .gap_1()
                        .px_2p5()
                        .py_2()
                        .rounded(cx.theme().radius)
                        .bg(cx.theme().secondary.opacity(0.4))
                        .child(
                            div()
                                .text_xs()
                                .text_color(muted)
                                .child(tr!("scope_settings.inherited_entries_label")),
                        )
                        .children(inherited.iter().map(|path| {
                            let name = path
                                .file_name()
                                .map(|n| n.to_string_lossy().into_owned())
                                .unwrap_or_else(|| path.to_string_lossy().into_owned());
                            div().text_xs().opacity(0.75).truncate().child(name)
                        })),
                )
            })
            .when(certs.is_empty(), |el| {
                el.child(
                    div()
                        .text_xs()
                        .text_color(muted)
                        .child(tr!("docs_auth_ui.custom_ca_empty")),
                )
            })
            .children(certs.iter().enumerate().map(|(ix, path)| {
                let name = path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| path.to_string_lossy().into_owned());
                let full_path = path.to_string_lossy().into_owned();
                h_flex()
                    .id((prefix, 1000 + ix))
                    .gap_2()
                    .items_center()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::MEDIUM)
                                    .child(name.clone()),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .text_xs()
                                    .text_color(muted)
                                    .child(full_path),
                            ),
                    )
                    .child(
                        Button::new((prefix, 2000 + ix))
                            .ghost()
                            .xsmall()
                            .label(tr!("cookies.delete"))
                            .accessibility_label(tr!(
                                "docs_auth_ui.custom_ca_remove_aria",
                                name = name
                            ))
                            .on_click(cx.listener(move |this, _, _, cx| this.remove(ix, cx))),
                    )
            }))
            .when_some(self.error.clone(), |el, error| {
                el.child(div().text_xs().text_color(cx.theme().danger).child(error))
            })
            .child(
                h_flex().justify_start().child(
                    Button::new((prefix, 9000usize))
                        .outline()
                        .small()
                        .label(tr!("docs_auth_ui.custom_ca_add"))
                        .accessibility_label(tr!("docs_auth_ui.custom_ca_add"))
                        .on_click(cx.listener(|this, _, window, cx| this.choose(window, cx))),
                ),
            )
    }
}
