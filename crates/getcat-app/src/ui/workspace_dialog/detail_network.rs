//! Workspace Detail subpages ② Network & ③ Request: aligned 1:1 with Global Settings
//! (`Network`: DNS / Hosts / Proxy; `Request`: Protocol & Security / Timeouts & Redirects /
//! Cookies & Behavior / LLM Response Display). Every control reuses the identical editors from
//! Global & Request settings, applies immediately without manual Save buttons, and supports
//! per-field Shared (Git) vs Machine-Local storage where safe.

use std::hash::{DefaultHasher, Hash as _, Hasher as _};
use std::rc::Rc;

use getcat_core::folders::effective::active_global_headers;
use getcat_core::model::{
    DnsMode, HttpVersionPref, KeyValue, ListMergeMode, LlmContentMode, LlmViewMode, TlsVersionPref,
    Ulid,
};
use getcat_core::workspace::{
    EffectiveRequestConfig, SettingSource, WorkspaceOverrides, WorkspaceRequestDefaults,
};
use gpui_kit::component::{
    ActiveTheme, Disableable as _, Sizable as _,
    button::{Button, ButtonVariants},
    h_flex,
    input::{Input, InputEvent, InputState},
    tab::{Tab, TabBar},
    tag::Tag,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, Context, Focusable as _, FontWeight, InteractiveElement, IntoElement,
    ParentElement, Role, SharedString, StatefulInteractiveElement as _, Styled, Window, div, px,
};

use crate::i18n::tr;
use crate::state::settings;
use crate::state::workspaces::{self, WorkspaceDetailInfo};
use crate::ui::client_certs_editor::ClientCertsEditor;
use crate::ui::dns_editor::DnsConfigEditor;
use crate::ui::network_editors::{
    CustomCaCertsEditor, ProxyConfigEditor, ResolveOverridesEditor, inherited_tag,
    override_accent_color, proxy_summary, render_client_certs_preview, render_custom_ca_preview,
    render_dns_preview, render_list_merge_mode_row, render_proxy_preview,
    render_resolve_overrides_preview, scoped_card_with_body, source_label, source_tag,
};

use super::WorkspacesDialogView;

#[derive(Clone, Copy, PartialEq, Eq)]
enum WsStorage {
    Shared,
    Local,
}

impl WsStorage {
    fn from_source(src: SettingSource) -> Option<Self> {
        match src {
            SettingSource::WorkspaceShared => Some(Self::Shared),
            SettingSource::WorkspaceLocal => Some(Self::Local),
            _ => None,
        }
    }

    fn as_source(self) -> SettingSource {
        match self {
            Self::Shared => SettingSource::WorkspaceShared,
            Self::Local => SettingSource::WorkspaceLocal,
        }
    }
}

fn ulid_key(id: Ulid) -> u64 {
    let mut h = DefaultHasher::new();
    id.hash(&mut h);
    h.finish()
}

fn read_ws_state(target_id: Ulid, cx: &App) -> (WorkspaceRequestDefaults, WorkspaceOverrides) {
    let Some(info) = workspaces::inspect_entry_detail(cx, target_id) else {
        return Default::default();
    };
    let shared = info
        .snapshot
        .meta
        .as_ref()
        .map(|m| m.default_request.clone())
        .unwrap_or_default();
    (shared, info.snapshot.overrides)
}

fn http_version_label(v: HttpVersionPref) -> SharedString {
    match v {
        HttpVersionPref::Auto => tr!("url_bar.http_version_auto"),
        other => other.label().into(),
    }
}

fn tls_version_label(v: TlsVersionPref) -> SharedString {
    match v {
        TlsVersionPref::Auto => tr!("url_bar.http_version_auto"),
        other => other.label().into(),
    }
}

fn llm_content_label(m: LlmContentMode) -> SharedString {
    match m {
        LlmContentMode::Rendered => tr!("llm_view.content_rendered"),
        LlmContentMode::Extracted => tr!("llm_view.content_extracted"),
        LlmContentMode::Raw => tr!("llm_view.content_raw"),
    }
}

fn llm_view_label(m: LlmViewMode) -> SharedString {
    match m {
        LlmViewMode::Concise => tr!("llm_view.view_concise"),
        LlmViewMode::Advanced => tr!("llm_view.view_advanced"),
    }
}

/// Renders the `Shared (Git) | Local` storage selector pill for a shareable workspace override.
fn storage_switcher(
    id: (&'static str, usize),
    current: WsStorage,
    read_only: bool,
    on_switch: impl Fn(WsStorage, &mut App) + 'static,
) -> AnyElement {
    div()
        .id(id)
        .role(Role::Group)
        .aria_label(tr!("scope_settings.storage_shared"))
        .child(
            TabBar::new((id.0, id.1 + 100))
                .segmented()
                .xsmall()
                .selected_index(usize::from(current == WsStorage::Local))
                .on_click(move |ix: &usize, _, cx| {
                    let next = if *ix == 0 {
                        WsStorage::Shared
                    } else {
                        WsStorage::Local
                    };
                    if next == WsStorage::Shared && read_only {
                        return;
                    }
                    if next != current {
                        on_switch(next, cx);
                    }
                })
                .child(Tab::new().label(tr!("scope_settings.storage_shared")))
                .child(Tab::new().label(tr!("scope_settings.storage_local"))),
        )
        .into_any_element()
}

fn local_only_badge() -> AnyElement {
    Tag::secondary()
        .xsmall()
        .child(tr!("scope_settings.local_only_badge"))
        .into_any_element()
}

type SwitchStorageFn = Rc<dyn Fn(WsStorage, &mut App)>;

/// Renders a header row inside a complex scoped card (DNS / Hosts / Proxy / Certs / CA).
#[allow(clippy::too_many_arguments)]
fn complex_card_header(
    id: &'static str,
    title: SharedString,
    desc: SharedString,
    source: SettingSource,
    can_share: bool,
    read_only: bool,
    on_override: impl Fn(&mut App) + 'static,
    on_reset: impl Fn(&mut App) + 'static,
    on_switch_storage: Option<SwitchStorageFn>,
    cx: &App,
) -> AnyElement {
    let muted = cx.theme().muted_foreground;
    let storage = WsStorage::from_source(source);
    let badge = match storage {
        None => inherited_tag(SettingSource::Global, cx),
        Some(st) => source_tag(st.as_source(), cx),
    };

    h_flex()
        .w_full()
        .items_start()
        .justify_between()
        .gap_3()
        .flex_wrap()
        .child(
            v_flex()
                .flex_1()
                .min_w(px(180.))
                .gap_0p5()
                .child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .flex_wrap()
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(title.clone()),
                        )
                        .child(badge),
                )
                .child(div().text_xs().text_color(muted).child(desc)),
        )
        .child(
            h_flex()
                .flex_none()
                .gap_1p5()
                .items_center()
                .flex_wrap()
                .when_some(storage, |h, st| {
                    h.map(|h| {
                        if can_share
                            && !read_only
                            && let Some(switch) = on_switch_storage
                        {
                            h.child(storage_switcher((id, 1), st, read_only, move |next, cx| {
                                switch(next, cx)
                            }))
                        } else if !can_share {
                            h.child(local_only_badge())
                        } else {
                            h
                        }
                    })
                    .child(
                        Button::new((id, 2usize))
                            .ghost()
                            .xsmall()
                            .label(tr!("scope_settings.reset_inherit"))
                            .accessibility_label(tr!(
                                "scope_settings.reset_inherit_aria",
                                name = title.clone()
                            ))
                            .on_click(move |_, _, cx| on_reset(cx)),
                    )
                })
                .when(storage.is_none(), |h| {
                    h.child(
                        Button::new((id, 3usize))
                            .outline()
                            .xsmall()
                            .label(tr!("scope_settings.override_action"))
                            .accessibility_label(title)
                            .on_click(move |_, _, cx| on_override(cx)),
                    )
                }),
        )
        .into_any_element()
}

/// Renders one scalar setting row inside a Workspace Request group card with an inner rounded
/// left accent bar when overridden, source badge, clean storage/reset controls, and zero crowding.
#[allow(clippy::too_many_arguments)]
fn scalar_row(
    id: &'static str,
    title: SharedString,
    desc: SharedString,
    source: SettingSource,
    can_share: bool,
    read_only: bool,
    control: AnyElement,
    on_reset: impl Fn(&mut App) + 'static,
    on_switch_storage: Option<SwitchStorageFn>,
    cx: &App,
) -> AnyElement {
    let muted = cx.theme().muted_foreground;
    let storage = WsStorage::from_source(source);
    let accent = storage.and_then(|st| override_accent_color(st.as_source(), cx));
    let badge = match storage {
        None => inherited_tag(SettingSource::Global, cx),
        Some(st) => source_tag(st.as_source(), cx),
    };

    h_flex()
        .w_full()
        .items_stretch()
        .px_3p5()
        .py_2p5()
        .gap_2p5()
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
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap_1p5()
                .child(
                    h_flex()
                        .w_full()
                        .items_center()
                        .justify_between()
                        .gap_3()
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .gap_0p5()
                                .child(
                                    h_flex()
                                        .gap_1p5()
                                        .items_center()
                                        .flex_wrap()
                                        .child(
                                            div()
                                                .text_sm()
                                                .font_weight(FontWeight::MEDIUM)
                                                .child(title.clone()),
                                        )
                                        .child(badge),
                                )
                                .child(div().text_xs().text_color(muted).child(desc)),
                        )
                        .child(div().flex_none().child(control)),
                )
                .when_some(storage, |col, st| {
                    col.child(
                        h_flex()
                            .w_full()
                            .items_center()
                            .justify_end()
                            .gap_2()
                            .map(|h| {
                                if can_share
                                    && !read_only
                                    && let Some(switch) = on_switch_storage
                                {
                                    h.child(storage_switcher(
                                        (id, 1),
                                        st,
                                        read_only,
                                        move |next, cx| switch(next, cx),
                                    ))
                                } else if !can_share {
                                    h.child(local_only_badge())
                                } else {
                                    h
                                }
                            })
                            .child(
                                Button::new((id, 2usize))
                                    .ghost()
                                    .xsmall()
                                    .label(tr!("scope_settings.reset_inherit"))
                                    .accessibility_label(tr!(
                                        "scope_settings.reset_inherit_aria",
                                        name = title
                                    ))
                                    .on_click(move |_, _, cx| on_reset(cx)),
                            ),
                    )
                }),
        )
        .into_any_element()
}

fn group_shell(title: SharedString, rows: Vec<AnyElement>, cx: &App) -> AnyElement {
    let border = cx.theme().border;
    let muted = cx.theme().muted_foreground;
    let len = rows.len();
    let mut card = v_flex()
        .w_full()
        .rounded(cx.theme().radius_lg)
        .border_1()
        .border_color(border)
        .bg(cx.theme().group_box);
    for (ix, row) in rows.into_iter().enumerate() {
        let is_last = ix + 1 == len;
        card = card.child(
            div()
                .w_full()
                .when(!is_last, |d| {
                    d.border_b_1().border_color(border.opacity(0.7))
                })
                .child(row),
        );
    }
    v_flex()
        .w_full()
        .gap_1p5()
        .child(
            div()
                .px_0p5()
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(muted)
                .child(title),
        )
        .child(card)
        .into_any_element()
}

impl WorkspacesDialogView {
    /// Subpage ②: Workspace Network overrides — identical order & components to Global Network:
    /// 1. DNS Resolver (`DnsConfigEditor`)
    /// 2. Host Resolve Overrides (`ResolveOverridesEditor`)
    /// 3. Proxy (`ProxyConfigEditor`)
    pub(super) fn render_detail_network(
        &self,
        info: &WorkspaceDetailInfo,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let target_id = info.snapshot.entry.local_state_id;
        let read_only = info.snapshot.entry.read_only;
        let app = settings::current(cx).clone();
        let shared = info
            .snapshot
            .meta
            .as_ref()
            .map(|m| m.default_request.clone())
            .unwrap_or_default();
        let local = info.snapshot.overrides.clone();
        let eff = EffectiveRequestConfig::resolve_workspace(&app, Some(&shared), &local);
        let muted = cx.theme().muted_foreground;

        let has_any_network_override = eff.sources.dns != SettingSource::Global
            || eff.sources.resolve_overrides != SettingSource::Global
            || eff.sources.proxy != SettingSource::Global;

        // Effective summary bar
        let dns_summary: SharedString = match eff.request.dns.mode {
            DnsMode::System => {
                tr!(
                    "dns.ws_summary_system",
                    source = source_label(eff.sources.dns)
                )
            }
            DnsMode::Custom => tr!(
                "dns.ws_summary_custom",
                count = eff.request.dns.servers.iter().filter(|s| s.enabled).count(),
                source = source_label(eff.sources.dns)
            ),
        };
        let hosts_count = eff
            .request
            .resolve_overrides
            .iter()
            .filter(|r| r.enabled)
            .count();

        let header_bar = h_flex()
            .w_full()
            .items_center()
            .justify_between()
            .gap_3()
            .child(
                v_flex()
                    .min_w_0()
                    .gap_0p5()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(tr!("settings.network")),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child(tr!("scope_settings.ws_network_subtitle")),
                    ),
            )
            .child(
                Button::new("ws-net-reset-all")
                    .ghost()
                    .xsmall()
                    .disabled(!has_any_network_override)
                    .label(tr!("scope_settings.ws_reset_all_network"))
                    .on_click(move |_, _, cx| {
                        workspaces::update_workspace_overrides(
                            target_id,
                            |o| {
                                o.dns = None;
                                o.resolve_overrides = None;
                                o.resolve_overrides_mode = ListMergeMode::Append;
                                o.proxy = None;
                            },
                            cx,
                        );
                        if !read_only {
                            let _ = workspaces::mutate_workspace_shared_defaults(
                                target_id,
                                |d| {
                                    d.dns = None;
                                    d.resolve_overrides = None;
                                    d.resolve_overrides_mode = ListMergeMode::Append;
                                },
                                cx,
                            );
                        }
                    }),
            );

        let summary_banner = h_flex()
            .w_full()
            .px_3()
            .py_2()
            .gap_2()
            .items_center()
            .flex_wrap()
            .rounded(cx.theme().radius)
            .border_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().secondary.opacity(0.35))
            .child(
                div()
                    .text_xs()
                    .text_color(muted)
                    .child(tr!("workspaces.effective_summary_prefix")),
            )
            .child(Tag::secondary().xsmall().child(dns_summary))
            .child(Tag::secondary().xsmall().child(format!(
                "Hosts: {hosts_count} ({})",
                source_label(eff.sources.resolve_overrides)
            )))
            .child(Tag::secondary().xsmall().child(format!(
                "Proxy: {} ({})",
                proxy_summary(&eff.request.proxy),
                source_label(eff.sources.proxy)
            )));

        // Card 1: DNS Resolver (reuses DnsConfigEditor identically to Global & Request!)
        let dns_source = eff.sources.dns;
        let dns_storage = WsStorage::from_source(dns_source);
        let global_dns_seed = app.request.dns.clone();
        let target_key = ulid_key(target_id);
        let dns_editor = window.use_keyed_state(("ws-dns-editor", target_key), cx, |window, cx| {
            let initial = eff.request.dns.clone();
            DnsConfigEditor::new(
                "ws-dns",
                initial,
                true,
                move |cx| {
                    let (sh, lo) = read_ws_state(target_id, cx);
                    lo.dns
                        .or(sh.dns)
                        .unwrap_or_else(|| settings::current(cx).request.dns.clone())
                },
                move |next, cx| {
                    let (sh, lo) = read_ws_state(target_id, cx);
                    if lo.dns.is_some() || sh.dns.is_none() {
                        workspaces::update_workspace_overrides(
                            target_id,
                            |o| o.dns = Some(next),
                            cx,
                        );
                    } else {
                        let _ = workspaces::mutate_workspace_shared_defaults(
                            target_id,
                            |d| d.dns = Some(next),
                            cx,
                        );
                    }
                },
                window,
                cx,
            )
        });

        let dns_body: AnyElement = match dns_storage {
            None => render_dns_preview(&eff.request.dns, cx),
            Some(st) => {
                let dns_mode = eff.request.dns.mode;
                let mode_tabs = div()
                    .id("ws-dns-mode")
                    .role(Role::Group)
                    .aria_label(tr!("dns.mode"))
                    .child(
                        TabBar::new("ws-dns-mode-tabs")
                            .segmented()
                            .xsmall()
                            .selected_index(dns_mode.index())
                            .on_click(move |ix: &usize, _, cx| {
                                let next_mode = DnsMode::from_index(*ix);
                                match st {
                                    WsStorage::Local => {
                                        workspaces::update_workspace_overrides(
                                            target_id,
                                            |o| {
                                                let mut d = o.dns.clone().unwrap_or_default();
                                                d.mode = next_mode;
                                                o.dns = Some(d);
                                            },
                                            cx,
                                        );
                                    }
                                    WsStorage::Shared => {
                                        let _ = workspaces::mutate_workspace_shared_defaults(
                                            target_id,
                                            |d| {
                                                let mut cur = d.dns.clone().unwrap_or_default();
                                                cur.mode = next_mode;
                                                d.dns = Some(cur);
                                            },
                                            cx,
                                        );
                                    }
                                }
                            })
                            .child(Tab::new().label(tr!("dns.mode_system")))
                            .child(Tab::new().label(tr!("dns.mode_custom"))),
                    );

                let system_hint = (dns_mode == DnsMode::System).then(|| {
                    let servers = getcat_core::dns::system_nameservers();
                    let text: SharedString = if servers.is_empty() {
                        tr!("dns.system_hint_empty")
                    } else {
                        let list = servers
                            .iter()
                            .map(ToString::to_string)
                            .collect::<Vec<_>>()
                            .join(", ");
                        tr!("dns.system_hint_servers", servers = list)
                    };
                    div()
                        .text_xs()
                        .font_family(cx.theme().mono_font_family.clone())
                        .text_color(muted)
                        .child(text)
                });

                v_flex()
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
                                    .child(tr!("dns.mode")),
                            )
                            .child(mode_tabs),
                    )
                    .when_some(system_hint, |v, hint| v.child(hint))
                    .when(dns_mode == DnsMode::Custom, |v| v.child(dns_editor))
                    .into_any_element()
            }
        };

        let dns_card = scoped_card_with_body(
            dns_storage.map(WsStorage::as_source),
            v_flex()
                .gap_2p5()
                .child(complex_card_header(
                    "ws-dns-hdr",
                    tr!("dns.settings_title"),
                    tr!("dns.settings_desc"),
                    dns_source,
                    true,
                    read_only,
                    move |cx| {
                        let seed = global_dns_seed.clone();
                        workspaces::update_workspace_overrides(
                            target_id,
                            |o| o.dns = Some(seed),
                            cx,
                        );
                    },
                    move |cx| {
                        workspaces::update_workspace_overrides(target_id, |o| o.dns = None, cx);
                        if !read_only {
                            let _ = workspaces::mutate_workspace_shared_defaults(
                                target_id,
                                |d| d.dns = None,
                                cx,
                            );
                        }
                    },
                    Some(Rc::new(move |next_storage, cx| {
                        let (sh, lo) = read_ws_state(target_id, cx);
                        let val = lo
                            .dns
                            .or(sh.dns)
                            .unwrap_or_else(|| settings::current(cx).request.dns.clone());
                        match next_storage {
                            WsStorage::Shared => {
                                if workspaces::mutate_workspace_shared_defaults(
                                    target_id,
                                    |d| d.dns = Some(val),
                                    cx,
                                )
                                .is_ok()
                                {
                                    workspaces::update_workspace_overrides(
                                        target_id,
                                        |o| o.dns = None,
                                        cx,
                                    );
                                }
                            }
                            WsStorage::Local => {
                                workspaces::update_workspace_overrides(
                                    target_id,
                                    |o| o.dns = Some(val),
                                    cx,
                                );
                                let _ = workspaces::mutate_workspace_shared_defaults(
                                    target_id,
                                    |d| d.dns = None,
                                    cx,
                                );
                            }
                        }
                    })),
                    cx,
                ))
                .child(dns_body),
            cx,
        );

        // Card 2: Host Resolve Overrides (reuses ResolveOverridesEditor!)
        let hosts_source = eff.sources.resolve_overrides;
        let hosts_storage = WsStorage::from_source(hosts_source);
        let hosts_merge_mode = match hosts_storage {
            Some(WsStorage::Local) => local.resolve_overrides_mode,
            Some(WsStorage::Shared) => shared.resolve_overrides_mode,
            None => ListMergeMode::Append,
        };
        let hosts_editor =
            window.use_keyed_state(("ws-hosts-editor", target_key), cx, |window, cx| {
                ResolveOverridesEditor::new(
                    "ws-hosts",
                    move |cx| {
                        let (sh, lo) = read_ws_state(target_id, cx);
                        lo.resolve_overrides
                            .or(sh.resolve_overrides)
                            .unwrap_or_default()
                    },
                    move |rows, cx| {
                        let (sh, lo) = read_ws_state(target_id, cx);
                        if lo.resolve_overrides.is_some() || sh.resolve_overrides.is_none() {
                            workspaces::update_workspace_overrides(
                                target_id,
                                |o| o.resolve_overrides = Some(rows),
                                cx,
                            );
                        } else {
                            let _ = workspaces::mutate_workspace_shared_defaults(
                                target_id,
                                |d| d.resolve_overrides = Some(rows),
                                cx,
                            );
                        }
                    },
                    Some(Rc::new(move |cx| {
                        let (sh, lo) = read_ws_state(target_id, cx);
                        let mode = if lo.resolve_overrides.is_some() {
                            lo.resolve_overrides_mode
                        } else {
                            sh.resolve_overrides_mode
                        };
                        if mode == ListMergeMode::Append {
                            settings::current(cx).request.resolve_overrides.clone()
                        } else {
                            Vec::new()
                        }
                    })),
                    window,
                    cx,
                )
            });

        let hosts_body: AnyElement = match hosts_storage {
            None => render_resolve_overrides_preview(&eff.request.resolve_overrides, cx),
            Some(st) => v_flex()
                .w_full()
                .gap_2()
                .child(render_list_merge_mode_row(
                    "ws-hosts-merge",
                    hosts_merge_mode,
                    move |mode, _, cx| match st {
                        WsStorage::Local => {
                            workspaces::update_workspace_overrides(
                                target_id,
                                |o| o.resolve_overrides_mode = mode,
                                cx,
                            );
                        }
                        WsStorage::Shared => {
                            let _ = workspaces::mutate_workspace_shared_defaults(
                                target_id,
                                |d| d.resolve_overrides_mode = mode,
                                cx,
                            );
                        }
                    },
                    cx,
                ))
                .child(hosts_editor)
                .into_any_element(),
        };

        let hosts_card = scoped_card_with_body(
            hosts_storage.map(WsStorage::as_source),
            v_flex()
                .gap_2p5()
                .child(complex_card_header(
                    "ws-hosts-hdr",
                    tr!("docs_auth_ui.resolve_overrides_title"),
                    tr!("docs_auth_ui.resolve_overrides_desc"),
                    hosts_source,
                    true,
                    read_only,
                    move |cx| {
                        workspaces::update_workspace_overrides(
                            target_id,
                            |o| {
                                o.resolve_overrides = Some(Vec::<KeyValue>::new());
                                o.resolve_overrides_mode = ListMergeMode::Append;
                            },
                            cx,
                        );
                    },
                    move |cx| {
                        workspaces::update_workspace_overrides(
                            target_id,
                            |o| {
                                o.resolve_overrides = None;
                                o.resolve_overrides_mode = ListMergeMode::Append;
                            },
                            cx,
                        );
                        if !read_only {
                            let _ = workspaces::mutate_workspace_shared_defaults(
                                target_id,
                                |d| {
                                    d.resolve_overrides = None;
                                    d.resolve_overrides_mode = ListMergeMode::Append;
                                },
                                cx,
                            );
                        }
                    },
                    Some(Rc::new(move |next_storage, cx| {
                        let (sh, lo) = read_ws_state(target_id, cx);
                        let (rows, mode) = if let Some(r) = lo.resolve_overrides {
                            (r, lo.resolve_overrides_mode)
                        } else {
                            (
                                sh.resolve_overrides.unwrap_or_default(),
                                sh.resolve_overrides_mode,
                            )
                        };
                        match next_storage {
                            WsStorage::Shared => {
                                if workspaces::mutate_workspace_shared_defaults(
                                    target_id,
                                    |d| {
                                        d.resolve_overrides = Some(rows);
                                        d.resolve_overrides_mode = mode;
                                    },
                                    cx,
                                )
                                .is_ok()
                                {
                                    workspaces::update_workspace_overrides(
                                        target_id,
                                        |o| {
                                            o.resolve_overrides = None;
                                            o.resolve_overrides_mode = ListMergeMode::Append;
                                        },
                                        cx,
                                    );
                                }
                            }
                            WsStorage::Local => {
                                workspaces::update_workspace_overrides(
                                    target_id,
                                    |o| {
                                        o.resolve_overrides = Some(rows);
                                        o.resolve_overrides_mode = mode;
                                    },
                                    cx,
                                );
                                let _ = workspaces::mutate_workspace_shared_defaults(
                                    target_id,
                                    |d| {
                                        d.resolve_overrides = None;
                                        d.resolve_overrides_mode = ListMergeMode::Append;
                                    },
                                    cx,
                                );
                            }
                        }
                    })),
                    cx,
                ))
                .child(hosts_body),
            cx,
        );

        // Card 3: Proxy (local-only security policy; reuses ProxyConfigEditor!)
        let proxy_source = eff.sources.proxy;
        let proxy_overridden = proxy_source == SettingSource::WorkspaceLocal;
        let global_proxy_seed = app.request.proxy.clone();
        let initial_ws_proxy = eff.request.proxy.clone();
        let proxy_editor =
            window.use_keyed_state(("ws-proxy-editor", target_key), cx, |window, cx| {
                ProxyConfigEditor::new(
                    "ws-proxy",
                    initial_ws_proxy,
                    move |cx| {
                        let (_, lo) = read_ws_state(target_id, cx);
                        lo.proxy
                            .unwrap_or_else(|| settings::current(cx).request.proxy.clone())
                    },
                    move |proxy, cx| {
                        workspaces::update_workspace_overrides(
                            target_id,
                            |o| o.proxy = Some(proxy),
                            cx,
                        );
                    },
                    window,
                    cx,
                )
            });

        let proxy_card = scoped_card_with_body(
            proxy_overridden.then_some(SettingSource::WorkspaceLocal),
            v_flex()
                .gap_2p5()
                .child(complex_card_header(
                    "ws-proxy-hdr",
                    tr!("settings.proxy"),
                    tr!("settings.proxy_mode_desc"),
                    proxy_source,
                    false,
                    read_only,
                    move |cx| {
                        let seed = global_proxy_seed.clone();
                        workspaces::update_workspace_overrides(
                            target_id,
                            |o| o.proxy = Some(seed),
                            cx,
                        );
                    },
                    move |cx| {
                        workspaces::update_workspace_overrides(target_id, |o| o.proxy = None, cx);
                    },
                    None,
                    cx,
                ))
                .child(if proxy_overridden {
                    proxy_editor.into_any_element()
                } else {
                    render_proxy_preview(&eff.request.proxy, cx)
                }),
            cx,
        );

        v_flex()
            .w_full()
            .gap_3()
            .pb_3()
            .child(header_bar)
            .child(summary_banner)
            .child(dns_card)
            .child(hosts_card)
            .child(proxy_card)
            .into_any_element()
    }

    /// Subpage ③: Workspace Request overrides — identical group order & names to Global Request:
    /// 1. Protocol & Security (HTTP / TLS / Verify TLS / Disable PQ + Client Certs + Custom CA)
    /// 2. Timeouts & Redirects (Timeout / Follow Redirects / Max Redirects)
    /// 3. Cookies & Behavior (Cookies + Shared Global Headers summary)
    /// 4. LLM Response Display (Content Mode / View Mode / Parse Think Tags)
    pub(super) fn render_detail_request(
        &self,
        info: &WorkspaceDetailInfo,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let target_id = info.snapshot.entry.local_state_id;
        let read_only = info.snapshot.entry.read_only;
        let app = settings::current(cx).clone();
        let shared = info
            .snapshot
            .meta
            .as_ref()
            .map(|m| m.default_request.clone())
            .unwrap_or_default();
        let local = info.snapshot.overrides.clone();
        let eff = EffectiveRequestConfig::resolve_workspace(&app, Some(&shared), &local);
        let muted = cx.theme().muted_foreground;

        let has_any_req_override = eff.sources.http_version != SettingSource::Global
            || eff.sources.tls_version != SettingSource::Global
            || eff.sources.verify_tls != SettingSource::Global
            || eff.sources.disable_post_quantum != SettingSource::Global
            || eff.sources.client_certs != SettingSource::Global
            || eff.sources.custom_ca_certs != SettingSource::Global
            || eff.sources.timeout_secs != SettingSource::Global
            || eff.sources.follow_redirects != SettingSource::Global
            || eff.sources.max_redirects != SettingSource::Global
            || eff.sources.cookies_enabled != SettingSource::Global
            || eff.sources.llm_content_mode != SettingSource::Global
            || eff.sources.llm_view_mode != SettingSource::Global
            || eff.sources.llm_parse_think_tags != SettingSource::Global;

        let header_bar = h_flex()
            .w_full()
            .items_center()
            .justify_between()
            .gap_3()
            .child(
                v_flex()
                    .min_w_0()
                    .gap_0p5()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(tr!("settings.request")),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child(tr!("scope_settings.ws_request_subtitle")),
                    ),
            )
            .child(
                Button::new("ws-req-reset-all")
                    .ghost()
                    .xsmall()
                    .disabled(!has_any_req_override)
                    .label(tr!("scope_settings.ws_reset_all_request"))
                    .on_click(move |_, _, cx| {
                        workspaces::update_workspace_overrides(
                            target_id,
                            |o| {
                                o.http_version = None;
                                o.tls_version = None;
                                o.verify_tls = None;
                                o.disable_post_quantum = None;
                                o.client_certs = None;
                                o.client_certs_mode = ListMergeMode::Append;
                                o.custom_ca_certs = None;
                                o.custom_ca_certs_mode = ListMergeMode::Append;
                                o.timeout_secs = None;
                                o.follow_redirects = None;
                                o.max_redirects = None;
                                o.cookies_enabled = None;
                                o.llm_content_mode = None;
                                o.llm_view_mode = None;
                                o.llm_parse_think_tags = None;
                            },
                            cx,
                        );
                        if !read_only {
                            let _ = workspaces::mutate_workspace_shared_defaults(
                                target_id,
                                |d| {
                                    d.http_version = None;
                                    d.tls_version = None;
                                    d.disable_post_quantum = None;
                                    d.timeout_secs = None;
                                    d.follow_redirects = None;
                                    d.max_redirects = None;
                                    d.cookies_enabled = None;
                                    d.llm_content_mode = None;
                                    d.llm_view_mode = None;
                                    d.llm_parse_think_tags = None;
                                },
                                cx,
                            );
                        }
                    }),
            );

        let req_summary_banner = h_flex()
            .w_full()
            .px_3()
            .py_2()
            .gap_2()
            .items_center()
            .flex_wrap()
            .rounded(cx.theme().radius)
            .border_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().secondary.opacity(0.35))
            .child(
                div()
                    .text_xs()
                    .text_color(muted)
                    .child(tr!("workspaces.effective_summary_prefix")),
            )
            .child(Tag::secondary().xsmall().child(format!(
                "HTTP: {} ({})",
                http_version_label(eff.request.http_version),
                source_label(eff.sources.http_version)
            )))
            .child(Tag::secondary().xsmall().child(format!(
                "TLS: {} ({})",
                if eff.request.verify_tls { "ON" } else { "OFF" },
                source_label(eff.sources.verify_tls)
            )))
            .child(Tag::secondary().xsmall().child(format!(
                "Timeout: {} ({})",
                if eff.request.timeout_secs == 0 {
                    tr!("workspaces.overview_timeout_unlimited")
                } else {
                    format!("{}s", eff.request.timeout_secs).into()
                },
                source_label(eff.sources.timeout_secs)
            )))
            .child(Tag::secondary().xsmall().child(format!(
                "Cookies: {} ({})",
                if eff.request.cookies_enabled {
                    "ON"
                } else {
                    "OFF"
                },
                source_label(eff.sources.cookies_enabled)
            )));

        // --- Group 1: Protocol & Security ---
        let default_ws_storage = if read_only {
            WsStorage::Local
        } else {
            WsStorage::Shared
        };

        let http_src = eff.sources.http_version;
        let http_ctrl = div()
            .id("ws-req-http-ver")
            .role(Role::Group)
            .aria_label(tr!("settings.http_version"))
            .child(
                TabBar::new("ws-req-http-ver-tabs")
                    .segmented()
                    .xsmall()
                    .selected_index(
                        HttpVersionPref::ALL
                            .iter()
                            .position(|p| *p == eff.request.http_version)
                            .unwrap_or(0),
                    )
                    .on_click(move |ix: &usize, _, cx| {
                        let Some(pref) = HttpVersionPref::ALL.get(*ix).copied() else {
                            return;
                        };
                        match WsStorage::from_source(http_src).unwrap_or(default_ws_storage) {
                            WsStorage::Shared => {
                                let _ = workspaces::mutate_workspace_shared_defaults(
                                    target_id,
                                    |d| d.http_version = Some(pref),
                                    cx,
                                );
                            }
                            WsStorage::Local => {
                                workspaces::update_workspace_overrides(
                                    target_id,
                                    |o| o.http_version = Some(pref),
                                    cx,
                                );
                            }
                        }
                    })
                    .children(
                        HttpVersionPref::ALL
                            .iter()
                            .map(|p| Tab::new().label(http_version_label(*p))),
                    ),
            )
            .into_any_element();

        let tls_src = eff.sources.tls_version;
        let tls_ctrl = div()
            .id("ws-req-tls-ver")
            .role(Role::Group)
            .aria_label(tr!("settings.tls_version"))
            .child(
                TabBar::new("ws-req-tls-ver-tabs")
                    .segmented()
                    .xsmall()
                    .selected_index(
                        TlsVersionPref::ALL
                            .iter()
                            .position(|p| *p == eff.request.tls_version)
                            .unwrap_or(0),
                    )
                    .on_click(move |ix: &usize, _, cx| {
                        let Some(pref) = TlsVersionPref::ALL.get(*ix).copied() else {
                            return;
                        };
                        match WsStorage::from_source(tls_src).unwrap_or(default_ws_storage) {
                            WsStorage::Shared => {
                                let _ = workspaces::mutate_workspace_shared_defaults(
                                    target_id,
                                    |d| d.tls_version = Some(pref),
                                    cx,
                                );
                            }
                            WsStorage::Local => {
                                workspaces::update_workspace_overrides(
                                    target_id,
                                    |o| o.tls_version = Some(pref),
                                    cx,
                                );
                            }
                        }
                    })
                    .children(
                        TlsVersionPref::ALL
                            .iter()
                            .map(|p| Tab::new().label(tls_version_label(*p))),
                    ),
            )
            .into_any_element();

        let verify_tls_ctrl = div()
            .id("ws-req-verify-tls")
            .role(Role::Group)
            .aria_label(tr!("settings.verify_tls"))
            .child(
                TabBar::new("ws-req-verify-tls-tabs")
                    .segmented()
                    .xsmall()
                    .selected_index(usize::from(!eff.request.verify_tls))
                    .on_click(move |ix: &usize, _, cx| {
                        let val = *ix == 0;
                        workspaces::update_workspace_overrides(
                            target_id,
                            |o| o.verify_tls = Some(val),
                            cx,
                        );
                    })
                    .child(Tab::new().label(tr!("request_settings.on")))
                    .child(Tab::new().label(tr!("request_settings.off"))),
            )
            .into_any_element();

        let pq_src = eff.sources.disable_post_quantum;
        let pq_ctrl = div()
            .id("ws-req-disable-pq")
            .role(Role::Group)
            .aria_label(tr!("settings.disable_pq"))
            .child(
                TabBar::new("ws-req-disable-pq-tabs")
                    .segmented()
                    .xsmall()
                    .selected_index(usize::from(!eff.request.disable_post_quantum))
                    .on_click(move |ix: &usize, _, cx| {
                        let val = *ix == 0;
                        match WsStorage::from_source(pq_src).unwrap_or(default_ws_storage) {
                            WsStorage::Shared => {
                                let _ = workspaces::mutate_workspace_shared_defaults(
                                    target_id,
                                    |d| d.disable_post_quantum = Some(val),
                                    cx,
                                );
                            }
                            WsStorage::Local => {
                                workspaces::update_workspace_overrides(
                                    target_id,
                                    |o| o.disable_post_quantum = Some(val),
                                    cx,
                                );
                            }
                        }
                    })
                    .child(Tab::new().label(tr!("request_settings.on")))
                    .child(Tab::new().label(tr!("request_settings.off"))),
            )
            .into_any_element();

        let protocol_group = group_shell(
            tr!("scope_settings.group_protocol"),
            vec![
                scalar_row(
                    "ws-row-http",
                    tr!("settings.http_version"),
                    tr!("settings.http_version_desc"),
                    http_src,
                    true,
                    read_only,
                    http_ctrl,
                    move |cx| {
                        workspaces::update_workspace_overrides(
                            target_id,
                            |o| o.http_version = None,
                            cx,
                        );
                        if !read_only {
                            let _ = workspaces::mutate_workspace_shared_defaults(
                                target_id,
                                |d| d.http_version = None,
                                cx,
                            );
                        }
                    },
                    Some(Rc::new(move |next_st, cx| {
                        let (sh, lo) = read_ws_state(target_id, cx);
                        let val = lo
                            .http_version
                            .or(sh.http_version)
                            .unwrap_or(settings::current(cx).request.http_version);
                        match next_st {
                            WsStorage::Shared => {
                                if workspaces::mutate_workspace_shared_defaults(
                                    target_id,
                                    |d| d.http_version = Some(val),
                                    cx,
                                )
                                .is_ok()
                                {
                                    workspaces::update_workspace_overrides(
                                        target_id,
                                        |o| o.http_version = None,
                                        cx,
                                    );
                                }
                            }
                            WsStorage::Local => {
                                workspaces::update_workspace_overrides(
                                    target_id,
                                    |o| o.http_version = Some(val),
                                    cx,
                                );
                                let _ = workspaces::mutate_workspace_shared_defaults(
                                    target_id,
                                    |d| d.http_version = None,
                                    cx,
                                );
                            }
                        }
                    })),
                    cx,
                ),
                scalar_row(
                    "ws-row-tls",
                    tr!("settings.tls_version"),
                    tr!("settings.tls_version_desc"),
                    tls_src,
                    true,
                    read_only,
                    tls_ctrl,
                    move |cx| {
                        workspaces::update_workspace_overrides(
                            target_id,
                            |o| o.tls_version = None,
                            cx,
                        );
                        if !read_only {
                            let _ = workspaces::mutate_workspace_shared_defaults(
                                target_id,
                                |d| d.tls_version = None,
                                cx,
                            );
                        }
                    },
                    Some(Rc::new(move |next_st, cx| {
                        let (sh, lo) = read_ws_state(target_id, cx);
                        let val = lo
                            .tls_version
                            .or(sh.tls_version)
                            .unwrap_or(settings::current(cx).request.tls_version);
                        match next_st {
                            WsStorage::Shared => {
                                if workspaces::mutate_workspace_shared_defaults(
                                    target_id,
                                    |d| d.tls_version = Some(val),
                                    cx,
                                )
                                .is_ok()
                                {
                                    workspaces::update_workspace_overrides(
                                        target_id,
                                        |o| o.tls_version = None,
                                        cx,
                                    );
                                }
                            }
                            WsStorage::Local => {
                                workspaces::update_workspace_overrides(
                                    target_id,
                                    |o| o.tls_version = Some(val),
                                    cx,
                                );
                                let _ = workspaces::mutate_workspace_shared_defaults(
                                    target_id,
                                    |d| d.tls_version = None,
                                    cx,
                                );
                            }
                        }
                    })),
                    cx,
                ),
                scalar_row(
                    "ws-row-verify-tls",
                    tr!("settings.verify_tls"),
                    tr!("settings.verify_tls_desc"),
                    eff.sources.verify_tls,
                    false,
                    read_only,
                    verify_tls_ctrl,
                    move |cx| {
                        workspaces::update_workspace_overrides(
                            target_id,
                            |o| o.verify_tls = None,
                            cx,
                        );
                    },
                    None,
                    cx,
                ),
                scalar_row(
                    "ws-row-pq",
                    tr!("settings.disable_pq"),
                    tr!("settings.disable_pq_desc"),
                    pq_src,
                    true,
                    read_only,
                    pq_ctrl,
                    move |cx| {
                        workspaces::update_workspace_overrides(
                            target_id,
                            |o| o.disable_post_quantum = None,
                            cx,
                        );
                        if !read_only {
                            let _ = workspaces::mutate_workspace_shared_defaults(
                                target_id,
                                |d| d.disable_post_quantum = None,
                                cx,
                            );
                        }
                    },
                    Some(Rc::new(move |next_st, cx| {
                        let (sh, lo) = read_ws_state(target_id, cx);
                        let val = lo
                            .disable_post_quantum
                            .or(sh.disable_post_quantum)
                            .unwrap_or(settings::current(cx).request.disable_post_quantum);
                        match next_st {
                            WsStorage::Shared => {
                                if workspaces::mutate_workspace_shared_defaults(
                                    target_id,
                                    |d| d.disable_post_quantum = Some(val),
                                    cx,
                                )
                                .is_ok()
                                {
                                    workspaces::update_workspace_overrides(
                                        target_id,
                                        |o| o.disable_post_quantum = None,
                                        cx,
                                    );
                                }
                            }
                            WsStorage::Local => {
                                workspaces::update_workspace_overrides(
                                    target_id,
                                    |o| o.disable_post_quantum = Some(val),
                                    cx,
                                );
                                let _ = workspaces::mutate_workspace_shared_defaults(
                                    target_id,
                                    |d| d.disable_post_quantum = None,
                                    cx,
                                );
                            }
                        }
                    })),
                    cx,
                ),
            ],
            cx,
        );

        // Client Certs Card (local-only, reuses ClientCertsEditor!)
        let certs_overridden = eff.sources.client_certs == SettingSource::WorkspaceLocal;
        let target_key = ulid_key(target_id);
        let certs_editor =
            window.use_keyed_state(("ws-client-certs-editor", target_key), cx, |window, cx| {
                ClientCertsEditor::new_with(
                    "ws-client-cert",
                    move |cx| {
                        read_ws_state(target_id, cx)
                            .1
                            .client_certs
                            .unwrap_or_default()
                    },
                    move |certs, cx| {
                        workspaces::update_workspace_overrides(
                            target_id,
                            |o| o.client_certs = Some(certs),
                            cx,
                        );
                    },
                    window,
                    cx,
                )
            });
        let certs_card = scoped_card_with_body(
            certs_overridden.then_some(SettingSource::WorkspaceLocal),
            v_flex()
                .gap_2p5()
                .child(complex_card_header(
                    "ws-certs-hdr",
                    tr!("settings.client_certs"),
                    tr!("settings.client_certs_desc"),
                    eff.sources.client_certs,
                    false,
                    read_only,
                    move |cx| {
                        workspaces::update_workspace_overrides(
                            target_id,
                            |o| {
                                o.client_certs = Some(Vec::new());
                                o.client_certs_mode = ListMergeMode::Append;
                            },
                            cx,
                        );
                    },
                    move |cx| {
                        workspaces::update_workspace_overrides(
                            target_id,
                            |o| {
                                o.client_certs = None;
                                o.client_certs_mode = ListMergeMode::Append;
                            },
                            cx,
                        );
                    },
                    None,
                    cx,
                ))
                .child(if certs_overridden {
                    v_flex()
                        .w_full()
                        .gap_2()
                        .child(render_list_merge_mode_row(
                            "ws-certs-merge",
                            local.client_certs_mode,
                            move |mode, _, cx| {
                                workspaces::update_workspace_overrides(
                                    target_id,
                                    |o| o.client_certs_mode = mode,
                                    cx,
                                );
                            },
                            cx,
                        ))
                        .child(certs_editor)
                        .into_any_element()
                } else {
                    render_client_certs_preview(&eff.request.client_certs, cx)
                }),
            cx,
        );

        // Custom Root CA Card (local-only, reuses CustomCaCertsEditor!)
        let ca_overridden = eff.sources.custom_ca_certs == SettingSource::WorkspaceLocal;
        let ca_editor = window.use_keyed_state(("ws-ca-editor", target_key), cx, |_, _| {
            CustomCaCertsEditor::new(
                "ws-ca",
                move |cx| {
                    read_ws_state(target_id, cx)
                        .1
                        .custom_ca_certs
                        .unwrap_or_default()
                },
                move |certs, cx| {
                    workspaces::update_workspace_overrides(
                        target_id,
                        |o| o.custom_ca_certs = Some(certs),
                        cx,
                    );
                },
                Some(Rc::new(move |cx| {
                    let (_, lo) = read_ws_state(target_id, cx);
                    if lo.custom_ca_certs_mode == ListMergeMode::Append {
                        settings::current(cx).request.custom_ca_certs.clone()
                    } else {
                        Vec::new()
                    }
                })),
            )
        });
        let ca_card = scoped_card_with_body(
            ca_overridden.then_some(SettingSource::WorkspaceLocal),
            v_flex()
                .gap_2p5()
                .child(complex_card_header(
                    "ws-ca-hdr",
                    tr!("docs_auth_ui.custom_ca_title"),
                    tr!("docs_auth_ui.custom_ca_desc"),
                    eff.sources.custom_ca_certs,
                    false,
                    read_only,
                    move |cx| {
                        workspaces::update_workspace_overrides(
                            target_id,
                            |o| {
                                o.custom_ca_certs = Some(Vec::new());
                                o.custom_ca_certs_mode = ListMergeMode::Append;
                            },
                            cx,
                        );
                    },
                    move |cx| {
                        workspaces::update_workspace_overrides(
                            target_id,
                            |o| {
                                o.custom_ca_certs = None;
                                o.custom_ca_certs_mode = ListMergeMode::Append;
                            },
                            cx,
                        );
                    },
                    None,
                    cx,
                ))
                .child(if ca_overridden {
                    v_flex()
                        .w_full()
                        .gap_2()
                        .child(render_list_merge_mode_row(
                            "ws-ca-merge",
                            local.custom_ca_certs_mode,
                            move |mode, _, cx| {
                                workspaces::update_workspace_overrides(
                                    target_id,
                                    |o| o.custom_ca_certs_mode = mode,
                                    cx,
                                );
                            },
                            cx,
                        ))
                        .child(ca_editor)
                        .into_any_element()
                } else {
                    render_custom_ca_preview(&eff.request.custom_ca_certs, cx)
                }),
            cx,
        );

        // --- Group 2: Timeouts & Redirects ---
        let timeout_src = eff.sources.timeout_secs;
        let timeout_input =
            window.use_keyed_state(("ws-timeout-in", target_key), cx, |window, cx| {
                let mut s =
                    InputState::new(window, cx).placeholder(app.request.timeout_secs.to_string());
                if timeout_src != SettingSource::Global {
                    s.set_value(eff.request.timeout_secs.to_string(), window, cx);
                }
                s
            });
        let expected_timeout = if timeout_src == SettingSource::Global {
            String::new()
        } else {
            eff.request.timeout_secs.to_string()
        };
        if timeout_input.read(cx).value().as_ref() != expected_timeout.as_str()
            && !timeout_input.read(cx).focus_handle(cx).is_focused(window)
        {
            let v = expected_timeout;
            timeout_input.update(cx, |s, cx| s.set_value(v, window, cx));
        }
        let _to_sub = window.use_keyed_state(("ws-timeout-sub", target_key), cx, |_, cx| {
            cx.subscribe(&timeout_input, move |_, input, ev: &InputEvent, cx| {
                if !matches!(ev, InputEvent::Blur | InputEvent::PressEnter { .. }) {
                    return;
                }
                let raw = input.read(cx).value().trim().to_string();
                let parsed = if raw.is_empty() {
                    None
                } else {
                    match raw.parse::<u64>() {
                        Ok(v) => Some(v.min(3600)),
                        Err(_) => return,
                    }
                };
                let (sh, lo) = read_ws_state(target_id, cx);
                if parsed.is_none() {
                    workspaces::update_workspace_overrides(
                        target_id,
                        |o| o.timeout_secs = None,
                        cx,
                    );
                    if !read_only {
                        let _ = workspaces::mutate_workspace_shared_defaults(
                            target_id,
                            |d| d.timeout_secs = None,
                            cx,
                        );
                    }
                } else if lo.timeout_secs.is_some() || (sh.timeout_secs.is_none() && read_only) {
                    workspaces::update_workspace_overrides(
                        target_id,
                        |o| o.timeout_secs = parsed,
                        cx,
                    );
                } else {
                    let _ = workspaces::mutate_workspace_shared_defaults(
                        target_id,
                        |d| d.timeout_secs = parsed,
                        cx,
                    );
                }
            })
        });

        let redir_src = eff.sources.follow_redirects;
        let redir_ctrl = div()
            .id("ws-req-follow-redir")
            .role(Role::Group)
            .aria_label(tr!("settings.follow_redirects"))
            .child(
                TabBar::new("ws-req-follow-redir-tabs")
                    .segmented()
                    .xsmall()
                    .selected_index(usize::from(!eff.request.follow_redirects))
                    .on_click(move |ix: &usize, _, cx| {
                        let val = *ix == 0;
                        match WsStorage::from_source(redir_src).unwrap_or(default_ws_storage) {
                            WsStorage::Shared => {
                                let _ = workspaces::mutate_workspace_shared_defaults(
                                    target_id,
                                    |d| d.follow_redirects = Some(val),
                                    cx,
                                );
                            }
                            WsStorage::Local => {
                                workspaces::update_workspace_overrides(
                                    target_id,
                                    |o| o.follow_redirects = Some(val),
                                    cx,
                                );
                            }
                        }
                    })
                    .child(Tab::new().label(tr!("request_settings.on")))
                    .child(Tab::new().label(tr!("request_settings.off"))),
            )
            .into_any_element();

        let max_redir_src = eff.sources.max_redirects;
        let max_redir_input =
            window.use_keyed_state(("ws-max-redir-in", target_key), cx, |window, cx| {
                let mut s =
                    InputState::new(window, cx).placeholder(app.request.max_redirects.to_string());
                if max_redir_src != SettingSource::Global {
                    s.set_value(eff.request.max_redirects.to_string(), window, cx);
                }
                s
            });
        let expected_max = if max_redir_src == SettingSource::Global {
            String::new()
        } else {
            eff.request.max_redirects.to_string()
        };
        if max_redir_input.read(cx).value().as_ref() != expected_max.as_str()
            && !max_redir_input.read(cx).focus_handle(cx).is_focused(window)
        {
            let v = expected_max;
            max_redir_input.update(cx, |s, cx| s.set_value(v, window, cx));
        }
        let _mr_sub = window.use_keyed_state(("ws-max-redir-sub", target_key), cx, |_, cx| {
            cx.subscribe(&max_redir_input, move |_, input, ev: &InputEvent, cx| {
                if !matches!(ev, InputEvent::Blur | InputEvent::PressEnter { .. }) {
                    return;
                }
                let raw = input.read(cx).value().trim().to_string();
                let parsed = if raw.is_empty() {
                    None
                } else {
                    match raw.parse::<u32>() {
                        Ok(v) => Some(v.clamp(1, 50)),
                        Err(_) => return,
                    }
                };
                let (sh, lo) = read_ws_state(target_id, cx);
                if parsed.is_none() {
                    workspaces::update_workspace_overrides(
                        target_id,
                        |o| o.max_redirects = None,
                        cx,
                    );
                    if !read_only {
                        let _ = workspaces::mutate_workspace_shared_defaults(
                            target_id,
                            |d| d.max_redirects = None,
                            cx,
                        );
                    }
                } else if lo.max_redirects.is_some() || (sh.max_redirects.is_none() && read_only) {
                    workspaces::update_workspace_overrides(
                        target_id,
                        |o| o.max_redirects = parsed,
                        cx,
                    );
                } else {
                    let _ = workspaces::mutate_workspace_shared_defaults(
                        target_id,
                        |d| d.max_redirects = parsed,
                        cx,
                    );
                }
            })
        });

        let redirects_group = group_shell(
            tr!("scope_settings.group_redirects"),
            vec![
                scalar_row(
                    "ws-row-timeout",
                    tr!("settings.timeout_total"),
                    tr!("settings.timeout_desc"),
                    timeout_src,
                    true,
                    read_only,
                    div()
                        .w(px(84.))
                        .child(
                            Input::new(&timeout_input)
                                .small()
                                .aria_label(tr!("settings.timeout_total")),
                        )
                        .into_any_element(),
                    move |cx| {
                        workspaces::update_workspace_overrides(
                            target_id,
                            |o| o.timeout_secs = None,
                            cx,
                        );
                        if !read_only {
                            let _ = workspaces::mutate_workspace_shared_defaults(
                                target_id,
                                |d| d.timeout_secs = None,
                                cx,
                            );
                        }
                    },
                    Some(Rc::new(move |next_st, cx| {
                        let (sh, lo) = read_ws_state(target_id, cx);
                        let val = lo
                            .timeout_secs
                            .or(sh.timeout_secs)
                            .unwrap_or(settings::current(cx).request.timeout_secs);
                        match next_st {
                            WsStorage::Shared => {
                                if workspaces::mutate_workspace_shared_defaults(
                                    target_id,
                                    |d| d.timeout_secs = Some(val),
                                    cx,
                                )
                                .is_ok()
                                {
                                    workspaces::update_workspace_overrides(
                                        target_id,
                                        |o| o.timeout_secs = None,
                                        cx,
                                    );
                                }
                            }
                            WsStorage::Local => {
                                workspaces::update_workspace_overrides(
                                    target_id,
                                    |o| o.timeout_secs = Some(val),
                                    cx,
                                );
                                let _ = workspaces::mutate_workspace_shared_defaults(
                                    target_id,
                                    |d| d.timeout_secs = None,
                                    cx,
                                );
                            }
                        }
                    })),
                    cx,
                ),
                scalar_row(
                    "ws-row-follow-redir",
                    tr!("settings.follow_redirects"),
                    tr!("settings.follow_redirects_desc"),
                    redir_src,
                    true,
                    read_only,
                    redir_ctrl,
                    move |cx| {
                        workspaces::update_workspace_overrides(
                            target_id,
                            |o| o.follow_redirects = None,
                            cx,
                        );
                        if !read_only {
                            let _ = workspaces::mutate_workspace_shared_defaults(
                                target_id,
                                |d| d.follow_redirects = None,
                                cx,
                            );
                        }
                    },
                    Some(Rc::new(move |next_st, cx| {
                        let (sh, lo) = read_ws_state(target_id, cx);
                        let val = lo
                            .follow_redirects
                            .or(sh.follow_redirects)
                            .unwrap_or(settings::current(cx).request.follow_redirects);
                        match next_st {
                            WsStorage::Shared => {
                                if workspaces::mutate_workspace_shared_defaults(
                                    target_id,
                                    |d| d.follow_redirects = Some(val),
                                    cx,
                                )
                                .is_ok()
                                {
                                    workspaces::update_workspace_overrides(
                                        target_id,
                                        |o| o.follow_redirects = None,
                                        cx,
                                    );
                                }
                            }
                            WsStorage::Local => {
                                workspaces::update_workspace_overrides(
                                    target_id,
                                    |o| o.follow_redirects = Some(val),
                                    cx,
                                );
                                let _ = workspaces::mutate_workspace_shared_defaults(
                                    target_id,
                                    |d| d.follow_redirects = None,
                                    cx,
                                );
                            }
                        }
                    })),
                    cx,
                ),
                scalar_row(
                    "ws-row-max-redir",
                    tr!("settings.max_redirects"),
                    tr!(
                        "request_settings.max_redirects_desc",
                        global = app.request.max_redirects
                    ),
                    max_redir_src,
                    true,
                    read_only,
                    div()
                        .w(px(84.))
                        .child(
                            Input::new(&max_redir_input)
                                .small()
                                .aria_label(tr!("settings.max_redirects")),
                        )
                        .into_any_element(),
                    move |cx| {
                        workspaces::update_workspace_overrides(
                            target_id,
                            |o| o.max_redirects = None,
                            cx,
                        );
                        if !read_only {
                            let _ = workspaces::mutate_workspace_shared_defaults(
                                target_id,
                                |d| d.max_redirects = None,
                                cx,
                            );
                        }
                    },
                    Some(Rc::new(move |next_st, cx| {
                        let (sh, lo) = read_ws_state(target_id, cx);
                        let val = lo
                            .max_redirects
                            .or(sh.max_redirects)
                            .unwrap_or(settings::current(cx).request.max_redirects);
                        match next_st {
                            WsStorage::Shared => {
                                if workspaces::mutate_workspace_shared_defaults(
                                    target_id,
                                    |d| d.max_redirects = Some(val),
                                    cx,
                                )
                                .is_ok()
                                {
                                    workspaces::update_workspace_overrides(
                                        target_id,
                                        |o| o.max_redirects = None,
                                        cx,
                                    );
                                }
                            }
                            WsStorage::Local => {
                                workspaces::update_workspace_overrides(
                                    target_id,
                                    |o| o.max_redirects = Some(val),
                                    cx,
                                );
                                let _ = workspaces::mutate_workspace_shared_defaults(
                                    target_id,
                                    |d| d.max_redirects = None,
                                    cx,
                                );
                            }
                        }
                    })),
                    cx,
                ),
            ],
            cx,
        );

        // --- Group 3: Cookies & Behavior ---
        let ck_src = eff.sources.cookies_enabled;
        let ck_ctrl = div()
            .id("ws-req-cookies")
            .role(Role::Group)
            .aria_label(tr!("settings.cookies_enabled"))
            .child(
                TabBar::new("ws-req-cookies-tabs")
                    .segmented()
                    .xsmall()
                    .selected_index(usize::from(!eff.request.cookies_enabled))
                    .on_click(move |ix: &usize, _, cx| {
                        let val = *ix == 0;
                        match WsStorage::from_source(ck_src).unwrap_or(default_ws_storage) {
                            WsStorage::Shared => {
                                let _ = workspaces::mutate_workspace_shared_defaults(
                                    target_id,
                                    |d| d.cookies_enabled = Some(val),
                                    cx,
                                );
                            }
                            WsStorage::Local => {
                                workspaces::update_workspace_overrides(
                                    target_id,
                                    |o| o.cookies_enabled = Some(val),
                                    cx,
                                );
                            }
                        }
                    })
                    .child(Tab::new().label(tr!("request_settings.on")))
                    .child(Tab::new().label(tr!("request_settings.off"))),
            )
            .into_any_element();

        let shared_headers_count = active_global_headers(&shared.headers).len();
        let shared_headers_label: SharedString = if shared_headers_count == 0 {
            tr!("workspaces.overview_none")
        } else {
            tr!(
                "workspaces.overview_global_headers_count",
                count = shared_headers_count
            )
        };
        let headers_summary_row = h_flex()
            .w_full()
            .px_3p5()
            .py_2p5()
            .gap_3()
            .items_center()
            .justify_between()
            .child(
                v_flex()
                    .gap_0p5()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .child(tr!("workspaces.field_shared_global_headers")),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child(tr!("scope_settings.ws_shared_headers_hint")),
                    ),
            )
            .child(Tag::secondary().xsmall().child(shared_headers_label))
            .into_any_element();

        let cookies_group = group_shell(
            tr!("scope_settings.group_cookies"),
            vec![
                scalar_row(
                    "ws-row-cookies",
                    tr!("settings.cookies_enabled"),
                    tr!("settings.cookies_enabled_desc"),
                    ck_src,
                    true,
                    read_only,
                    ck_ctrl,
                    move |cx| {
                        workspaces::update_workspace_overrides(
                            target_id,
                            |o| o.cookies_enabled = None,
                            cx,
                        );
                        if !read_only {
                            let _ = workspaces::mutate_workspace_shared_defaults(
                                target_id,
                                |d| d.cookies_enabled = None,
                                cx,
                            );
                        }
                    },
                    Some(Rc::new(move |next_st, cx| {
                        let (sh, lo) = read_ws_state(target_id, cx);
                        let val = lo
                            .cookies_enabled
                            .or(sh.cookies_enabled)
                            .unwrap_or(settings::current(cx).request.cookies_enabled);
                        match next_st {
                            WsStorage::Shared => {
                                if workspaces::mutate_workspace_shared_defaults(
                                    target_id,
                                    |d| d.cookies_enabled = Some(val),
                                    cx,
                                )
                                .is_ok()
                                {
                                    workspaces::update_workspace_overrides(
                                        target_id,
                                        |o| o.cookies_enabled = None,
                                        cx,
                                    );
                                }
                            }
                            WsStorage::Local => {
                                workspaces::update_workspace_overrides(
                                    target_id,
                                    |o| o.cookies_enabled = Some(val),
                                    cx,
                                );
                                let _ = workspaces::mutate_workspace_shared_defaults(
                                    target_id,
                                    |d| d.cookies_enabled = None,
                                    cx,
                                );
                            }
                        }
                    })),
                    cx,
                ),
                headers_summary_row,
            ],
            cx,
        );

        // --- Group 4: LLM Response Display ---
        let llm_c_src = eff.sources.llm_content_mode;
        let llm_c_ctrl = div()
            .id("ws-llm-content")
            .role(Role::Group)
            .aria_label(tr!("llm_view.content_mode"))
            .child(
                TabBar::new("ws-llm-content-tabs")
                    .segmented()
                    .xsmall()
                    .selected_index(eff.llm.content_mode.index())
                    .on_click(move |ix: &usize, _, cx| {
                        let mode = LlmContentMode::from_index(*ix);
                        match WsStorage::from_source(llm_c_src).unwrap_or(default_ws_storage) {
                            WsStorage::Shared => {
                                let _ = workspaces::mutate_workspace_shared_defaults(
                                    target_id,
                                    |d| d.llm_content_mode = Some(mode),
                                    cx,
                                );
                            }
                            WsStorage::Local => {
                                workspaces::update_workspace_overrides(
                                    target_id,
                                    |o| o.llm_content_mode = Some(mode),
                                    cx,
                                );
                            }
                        }
                    })
                    .children(
                        LlmContentMode::ALL
                            .iter()
                            .map(|m| Tab::new().label(llm_content_label(*m))),
                    ),
            )
            .into_any_element();

        let llm_v_src = eff.sources.llm_view_mode;
        let llm_v_ctrl = div()
            .id("ws-llm-view")
            .role(Role::Group)
            .aria_label(tr!("llm_view.view_mode"))
            .when(eff.llm.content_mode == LlmContentMode::Raw, |d| {
                d.opacity(0.5)
            })
            .child(
                TabBar::new("ws-llm-view-tabs")
                    .segmented()
                    .xsmall()
                    .selected_index(eff.llm.view_mode.index())
                    .on_click(move |ix: &usize, _, cx| {
                        let mode = LlmViewMode::from_index(*ix);
                        match WsStorage::from_source(llm_v_src).unwrap_or(default_ws_storage) {
                            WsStorage::Shared => {
                                let _ = workspaces::mutate_workspace_shared_defaults(
                                    target_id,
                                    |d| d.llm_view_mode = Some(mode),
                                    cx,
                                );
                            }
                            WsStorage::Local => {
                                workspaces::update_workspace_overrides(
                                    target_id,
                                    |o| o.llm_view_mode = Some(mode),
                                    cx,
                                );
                            }
                        }
                    })
                    .children(
                        LlmViewMode::ALL
                            .iter()
                            .map(|m| Tab::new().label(llm_view_label(*m))),
                    ),
            )
            .into_any_element();

        let llm_t_src = eff.sources.llm_parse_think_tags;
        let llm_t_ctrl = div()
            .id("ws-llm-think")
            .role(Role::Group)
            .aria_label(tr!("llm_view.parse_think_tags"))
            .child(
                TabBar::new("ws-llm-think-tabs")
                    .segmented()
                    .xsmall()
                    .selected_index(usize::from(!eff.llm.parse_think_tags))
                    .on_click(move |ix: &usize, _, cx| {
                        let val = *ix == 0;
                        match WsStorage::from_source(llm_t_src).unwrap_or(default_ws_storage) {
                            WsStorage::Shared => {
                                let _ = workspaces::mutate_workspace_shared_defaults(
                                    target_id,
                                    |d| d.llm_parse_think_tags = Some(val),
                                    cx,
                                );
                            }
                            WsStorage::Local => {
                                workspaces::update_workspace_overrides(
                                    target_id,
                                    |o| o.llm_parse_think_tags = Some(val),
                                    cx,
                                );
                            }
                        }
                    })
                    .child(Tab::new().label(tr!("request_settings.on")))
                    .child(Tab::new().label(tr!("request_settings.off"))),
            )
            .into_any_element();

        let llm_group = group_shell(
            tr!("llm_view.settings_group"),
            vec![
                scalar_row(
                    "ws-row-llm-content",
                    tr!("llm_view.content_mode"),
                    tr!("llm_view.content_mode_desc"),
                    llm_c_src,
                    true,
                    read_only,
                    llm_c_ctrl,
                    move |cx| {
                        workspaces::update_workspace_overrides(
                            target_id,
                            |o| o.llm_content_mode = None,
                            cx,
                        );
                        if !read_only {
                            let _ = workspaces::mutate_workspace_shared_defaults(
                                target_id,
                                |d| d.llm_content_mode = None,
                                cx,
                            );
                        }
                    },
                    Some(Rc::new(move |next_st, cx| {
                        let (sh, lo) = read_ws_state(target_id, cx);
                        let val = lo
                            .llm_content_mode
                            .or(sh.llm_content_mode)
                            .unwrap_or(settings::current(cx).llm_content_mode);
                        match next_st {
                            WsStorage::Shared => {
                                if workspaces::mutate_workspace_shared_defaults(
                                    target_id,
                                    |d| d.llm_content_mode = Some(val),
                                    cx,
                                )
                                .is_ok()
                                {
                                    workspaces::update_workspace_overrides(
                                        target_id,
                                        |o| o.llm_content_mode = None,
                                        cx,
                                    );
                                }
                            }
                            WsStorage::Local => {
                                workspaces::update_workspace_overrides(
                                    target_id,
                                    |o| o.llm_content_mode = Some(val),
                                    cx,
                                );
                                let _ = workspaces::mutate_workspace_shared_defaults(
                                    target_id,
                                    |d| d.llm_content_mode = None,
                                    cx,
                                );
                            }
                        }
                    })),
                    cx,
                ),
                scalar_row(
                    "ws-row-llm-view",
                    tr!("llm_view.view_mode"),
                    tr!("llm_view.view_mode_desc"),
                    llm_v_src,
                    true,
                    read_only,
                    llm_v_ctrl,
                    move |cx| {
                        workspaces::update_workspace_overrides(
                            target_id,
                            |o| o.llm_view_mode = None,
                            cx,
                        );
                        if !read_only {
                            let _ = workspaces::mutate_workspace_shared_defaults(
                                target_id,
                                |d| d.llm_view_mode = None,
                                cx,
                            );
                        }
                    },
                    Some(Rc::new(move |next_st, cx| {
                        let (sh, lo) = read_ws_state(target_id, cx);
                        let val = lo
                            .llm_view_mode
                            .or(sh.llm_view_mode)
                            .unwrap_or(settings::current(cx).llm_view_mode);
                        match next_st {
                            WsStorage::Shared => {
                                if workspaces::mutate_workspace_shared_defaults(
                                    target_id,
                                    |d| d.llm_view_mode = Some(val),
                                    cx,
                                )
                                .is_ok()
                                {
                                    workspaces::update_workspace_overrides(
                                        target_id,
                                        |o| o.llm_view_mode = None,
                                        cx,
                                    );
                                }
                            }
                            WsStorage::Local => {
                                workspaces::update_workspace_overrides(
                                    target_id,
                                    |o| o.llm_view_mode = Some(val),
                                    cx,
                                );
                                let _ = workspaces::mutate_workspace_shared_defaults(
                                    target_id,
                                    |d| d.llm_view_mode = None,
                                    cx,
                                );
                            }
                        }
                    })),
                    cx,
                ),
                scalar_row(
                    "ws-row-llm-think",
                    tr!("llm_view.parse_think_tags"),
                    tr!("llm_view.parse_think_tags_desc"),
                    llm_t_src,
                    true,
                    read_only,
                    llm_t_ctrl,
                    move |cx| {
                        workspaces::update_workspace_overrides(
                            target_id,
                            |o| o.llm_parse_think_tags = None,
                            cx,
                        );
                        if !read_only {
                            let _ = workspaces::mutate_workspace_shared_defaults(
                                target_id,
                                |d| d.llm_parse_think_tags = None,
                                cx,
                            );
                        }
                    },
                    Some(Rc::new(move |next_st, cx| {
                        let (sh, lo) = read_ws_state(target_id, cx);
                        let val = lo
                            .llm_parse_think_tags
                            .or(sh.llm_parse_think_tags)
                            .unwrap_or(settings::current(cx).llm_parse_think_tags);
                        match next_st {
                            WsStorage::Shared => {
                                if workspaces::mutate_workspace_shared_defaults(
                                    target_id,
                                    |d| d.llm_parse_think_tags = Some(val),
                                    cx,
                                )
                                .is_ok()
                                {
                                    workspaces::update_workspace_overrides(
                                        target_id,
                                        |o| o.llm_parse_think_tags = None,
                                        cx,
                                    );
                                }
                            }
                            WsStorage::Local => {
                                workspaces::update_workspace_overrides(
                                    target_id,
                                    |o| o.llm_parse_think_tags = Some(val),
                                    cx,
                                );
                                let _ = workspaces::mutate_workspace_shared_defaults(
                                    target_id,
                                    |d| d.llm_parse_think_tags = None,
                                    cx,
                                );
                            }
                        }
                    })),
                    cx,
                ),
            ],
            cx,
        );

        v_flex()
            .w_full()
            .gap_3()
            .pb_3()
            .child(header_bar)
            .child(req_summary_banner)
            .child(protocol_group)
            .child(certs_card)
            .child(ca_card)
            .child(redirects_group)
            .child(cookies_group)
            .child(llm_group)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use getcat_core::model::{DnsMode, DnsServer, DnsSettings, ProxyMode, ProxySettings};
    use gpui_kit::component::{Theme, ThemeMode};
    use gpui_kit::{TestAppContext, WeakEntity, point, px, size};

    use super::*;
    use crate::ui::workspace_dialog::{DetailSubpage, WorkspaceDialogTab, WorkspacesDialogView};

    #[gpui_kit::test]
    fn workspace_network_and_request_pages_render_inherited_and_overridden_in_both_themes(
        cx: &mut TestAppContext,
    ) {
        cx.executor().allow_parking();
        let _locale = crate::i18n::locale_test_lock();
        let previous = rust_i18n::locale().to_string();
        rust_i18n::set_locale("zh-CN");

        let tmp = tempfile::tempdir().unwrap();
        let app_root = tmp.path().join("app");
        let initial = workspaces::open_initial(app_root, false);
        let store_res = initial.store;
        let handle = initial.handle;
        let app_settings = initial.app_settings;

        cx.update(|cx| {
            crate::i18n::init();
            gpui_kit::init(cx);
            crate::theme::install(cx);
            crate::bridge::init(cx);
            cx.set_global(handle);
            crate::state::store::install(cx, store_res);
            crate::state::settings::install(cx, app_settings);
        });

        let active_id = cx.read(|app| workspaces::active_entry(app).unwrap().local_state_id);

        // Render both pages in inherited state first, then with rich multi-protocol overrides.
        let (view, vcx) = cx.add_window_view(|window, cx| {
            WorkspacesDialogView::new(
                WeakEntity::new_invalid(),
                WorkspaceDialogTab::Network,
                window,
                cx,
            )
        });

        for overridden in [false, true] {
            if overridden {
                vcx.update(|_, cx| {
                    let _ = workspaces::mutate_workspace_shared_defaults(
                        active_id,
                        |d| {
                            d.dns = Some(DnsSettings {
                                mode: DnsMode::Custom,
                                servers: vec![
                                    DnsServer::with_bootstrap(
                                        "https://cloudflare-dns.com/dns-query",
                                        "1.1.1.1",
                                    ),
                                    DnsServer::with_bootstrap(
                                        "quic://dns.adguard-dns.com",
                                        "94.140.14.14",
                                    ),
                                ],
                                ..DnsSettings::default()
                            });
                            d.resolve_overrides =
                                Some(vec![KeyValue::new("api.local", "10.0.0.8")]);
                            d.timeout_secs = Some(20);
                            d.http_version = Some(HttpVersionPref::Http2);
                            d.tls_version = Some(TlsVersionPref::Tls12);
                            d.cookies_enabled = Some(false);
                        },
                        cx,
                    );
                    workspaces::update_workspace_overrides(
                        active_id,
                        |o| {
                            o.proxy = Some(ProxySettings {
                                mode: ProxyMode::Manual,
                                url: "http://127.0.0.1:7890".into(),
                                no_proxy: "localhost,127.0.0.1".into(),
                            });
                            o.verify_tls = Some(false);
                        },
                        cx,
                    );
                });
            }

            for page in [DetailSubpage::Network, DetailSubpage::Request] {
                vcx.update(|_, cx| {
                    view.update(cx, |v, cx| {
                        v.detail_page = page;
                        cx.notify();
                    });
                });
                for mode in [ThemeMode::Light, ThemeMode::Dark] {
                    vcx.update(|_, cx| Theme::change(mode, None, cx));
                    vcx.draw(point(px(0.), px(0.)), size(px(880.), px(600.)), |_, _| {
                        view.clone().into_any_element()
                    });
                }
            }
        }

        rust_i18n::set_locale(&previous);
    }
}
