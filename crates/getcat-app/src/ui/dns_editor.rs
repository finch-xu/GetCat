//! Reusable multi-protocol DNS configuration editor shared identically by Global Settings,
//! Workspace Settings, and Per-Request Settings.
//!
//! Uses the same inline-editable table paradigm as the Request Headers table (`KvTable`):
//! every server row can be edited in place (address, bootstrap IP, enabled toggle, reorder,
//! remove), and an empty editable row is always kept at the bottom so adding a server never
//! requires a separate form or delete-then-readd cycle.

use std::rc::Rc;

use getcat_core::dns::{DNS_PRESETS, DnsDetails, DnsSource, parse_dns_server, test_query};
use getcat_core::model::{
    DNS_TIMEOUT_MS_RANGE, DnsIpStrategy, DnsMode, DnsServer, DnsSettings, DnsStrategy,
};
use gpui_kit::component::{
    ActiveTheme, Disableable as _, IconName, Sizable as _,
    button::{Button, ButtonVariants},
    checkbox::Checkbox,
    h_flex,
    input::{Input, InputEvent, InputState},
    menu::{DropdownMenu as _, PopupMenuItem},
    switch::Switch,
    tab::{Tab, TabBar},
    tag::Tag,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    Anchor, App, AppContext as _, Context, Entity, Focusable as _, FontWeight, InteractiveElement,
    IntoElement, ParentElement, Render, Role, SharedString, StatefulInteractiveElement as _,
    Styled, Subscription, Task, Window, div, px,
};
use gpui_tokio::Tokio;

use crate::bridge;
use crate::i18n::{Locale, tr};
use crate::ui::format_duration;
use crate::ui::kv_table::{TABLE_SIZE, row_aria_label};

#[derive(Debug, Clone)]
enum DnsTestState {
    Idle,
    Running,
    Done(Result<DnsDetails, String>),
}

struct DnsRow {
    enabled: bool,
    address: Entity<InputState>,
    bootstrap_ip: Entity<InputState>,
    _subs: Vec<Subscription>,
}

type ReadDnsFn = Rc<dyn Fn(&App) -> DnsSettings>;
type ChangeDnsFn = Rc<dyn Fn(DnsSettings, &mut App)>;

/// Interactive editor for [`DnsSettings`] (inline-editable Headers-style server table with
/// presets, failover/race strategy, IP family, timeout, cache toggle, and live connectivity test).
pub(crate) struct DnsConfigEditor {
    id_prefix: &'static str,
    rows: Vec<DnsRow>,
    /// Last server list pushed to or synced from the backing store; lets `render` detect external
    /// resets or workspace storage switches without clobbering focused inline edits.
    last_synced_servers: Vec<DnsServer>,
    timeout_ms: Entity<InputState>,
    test_domain: Entity<InputState>,
    test_state: DnsTestState,
    _test_task: Option<Task<()>>,
    show_clear_cache: bool,
    read_current: ReadDnsFn,
    on_change: ChangeDnsFn,
    _subs: Vec<Subscription>,
}

impl DnsConfigEditor {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        id_prefix: &'static str,
        initial: DnsSettings,
        show_clear_cache: bool,
        read_current: impl Fn(&App) -> DnsSettings + 'static,
        on_change: impl Fn(DnsSettings, &mut App) + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let read_current: ReadDnsFn = Rc::new(read_current);
        let on_change: ChangeDnsFn = Rc::new(on_change);

        let timeout_ms = cx.new(|cx| {
            let mut s = InputState::new(window, cx).placeholder("3000");
            s.set_value(initial.clamped_timeout_ms().to_string(), window, cx);
            s
        });
        let test_domain = cx.new(|cx| {
            let mut s = InputState::new(window, cx).placeholder(tr!("dns.test_domain_placeholder"));
            s.set_value("example.com", window, cx);
            s
        });

        let subs = vec![
            cx.subscribe_in(
                &timeout_ms,
                window,
                |this, input, ev: &InputEvent, _, cx| {
                    if matches!(ev, InputEvent::Blur | InputEvent::PressEnter { .. }) {
                        let raw = input.read(cx).value().trim().to_string();
                        if let Ok(ms) = raw.parse::<u64>() {
                            let clamped = ms
                                .clamp(*DNS_TIMEOUT_MS_RANGE.start(), *DNS_TIMEOUT_MS_RANGE.end());
                            this.mutate(cx, |s| s.timeout_ms = clamped);
                        }
                    }
                },
            ),
            cx.observe_global_in::<Locale>(window, |this, window, cx| {
                this.refresh_placeholders(window, cx);
            }),
        ];

        let mut editor = Self {
            id_prefix,
            rows: Vec::new(),
            last_synced_servers: initial.servers.clone(),
            timeout_ms,
            test_domain,
            test_state: DnsTestState::Idle,
            _test_task: None,
            show_clear_cache,
            read_current,
            on_change,
            _subs: subs,
        };
        editor.rebuild_rows(&initial.servers, window, cx);
        editor
    }

    fn current(&self, cx: &App) -> DnsSettings {
        (self.read_current)(cx)
    }

    fn mutate(&mut self, cx: &mut Context<Self>, f: impl FnOnce(&mut DnsSettings)) {
        let mut next = self.current(cx);
        f(&mut next);
        (self.on_change)(next, cx);
        cx.notify();
    }

    fn refresh_placeholders(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let addr_ph = tr!("dns.address_placeholder");
        let boot_ph = tr!("dns.bootstrap_placeholder");
        for row in &self.rows {
            row.address
                .update(cx, |s, cx| s.set_placeholder(addr_ph.clone(), window, cx));
            row.bootstrap_ip
                .update(cx, |s, cx| s.set_placeholder(boot_ph.clone(), window, cx));
        }
        self.test_domain.update(cx, |s, cx| {
            s.set_placeholder(tr!("dns.test_domain_placeholder"), window, cx)
        });
    }

    fn push_row(
        &mut self,
        enabled: bool,
        address: &str,
        bootstrap_ip: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let addr_state = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(tr!("dns.address_placeholder"))
                .default_value(address.to_string())
        });
        let boot_state = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(tr!("dns.bootstrap_placeholder"))
                .default_value(bootstrap_ip.to_string())
        });
        let subs = vec![
            cx.subscribe_in(&addr_state, window, Self::on_row_input_event),
            cx.subscribe_in(&boot_state, window, Self::on_row_input_event),
        ];
        self.rows.push(DnsRow {
            enabled,
            address: addr_state,
            bootstrap_ip: boot_state,
            _subs: subs,
        });
    }

    fn rebuild_rows(&mut self, servers: &[DnsServer], window: &mut Window, cx: &mut Context<Self>) {
        self.rows.clear();
        for srv in servers {
            self.push_row(srv.enabled, &srv.address, &srv.bootstrap_ip, window, cx);
        }
        self.push_row(true, "", "", window, cx);
        self.last_synced_servers = servers.to_vec();
    }

    fn row_is_empty(row: &DnsRow, cx: &App) -> bool {
        row.address.read(cx).value().trim().is_empty()
            && row.bootstrap_ip.read(cx).value().trim().is_empty()
    }

    fn ensure_trailing_empty_row(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let last_empty = self.rows.last().is_some_and(|r| Self::row_is_empty(r, cx));
        if !last_empty {
            self.push_row(true, "", "", window, cx);
        }
    }

    fn collect_servers(&self, cx: &App) -> Vec<DnsServer> {
        self.rows
            .iter()
            .filter(|r| !Self::row_is_empty(r, cx))
            .map(|r| DnsServer {
                enabled: r.enabled,
                address: r.address.read(cx).value().trim().to_string(),
                bootstrap_ip: r.bootstrap_ip.read(cx).value().trim().to_string(),
            })
            .collect()
    }

    fn sync_rows_to_model(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.ensure_trailing_empty_row(window, cx);
        let servers = self.collect_servers(cx);
        self.last_synced_servers = servers.clone();
        self.mutate(cx, |s| {
            s.mode = DnsMode::Custom;
            s.servers = servers;
        });
    }

    fn on_row_input_event(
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

    /// Appends and focuses an empty editable row at the bottom (or focuses the existing trailing
    /// empty row), matching the Headers table workflow.
    fn add_empty_row_and_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.ensure_trailing_empty_row(window, cx);
        if let Some(last) = self.rows.last() {
            last.address.update(cx, |s, cx| s.focus(window, cx));
        }
        cx.notify();
    }

    /// Programmatic server insertion (used by tests); validates literal URIs immediately.
    #[cfg(test)]
    pub(crate) fn add_server_entry(
        &mut self,
        address: String,
        bootstrap_ip: String,
        cx: &mut Context<Self>,
    ) -> bool {
        let server = DnsServer::with_bootstrap(address.trim(), bootstrap_ip.trim());
        if server.address.is_empty() {
            return false;
        }
        if !server.uses_variables() && parse_dns_server(&server).is_err() {
            return false;
        }
        self.mutate(cx, |s| {
            s.mode = DnsMode::Custom;
            s.servers.push(server);
        });
        true
    }

    fn add_preset(
        &mut self,
        address: &str,
        bootstrap_ip: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let already = self.rows.iter().any(|r| {
            r.address
                .read(cx)
                .value()
                .trim()
                .eq_ignore_ascii_case(address)
        });
        if already {
            return;
        }
        // Insert immediately before the trailing empty row so the blank row stays at the bottom.
        let trailing_empty = self.rows.last().is_some_and(|r| Self::row_is_empty(r, cx));
        let popped = trailing_empty.then(|| self.rows.pop()).flatten();
        self.push_row(true, address, bootstrap_ip, window, cx);
        if let Some(blank) = popped {
            self.rows.push(blank);
        }
        self.sync_rows_to_model(window, cx);
    }

    fn toggle_row(
        &mut self,
        index: usize,
        enabled: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(row) = self.rows.get_mut(index) {
            row.enabled = enabled;
            self.sync_rows_to_model(window, cx);
        }
    }

    fn move_row(
        &mut self,
        index: usize,
        delta: isize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let non_empty_len = self
            .rows
            .iter()
            .rposition(|r| !Self::row_is_empty(r, cx))
            .map(|i| i + 1)
            .unwrap_or(0);
        let target = index as isize + delta;
        if index < non_empty_len && target >= 0 && (target as usize) < non_empty_len {
            self.rows.swap(index, target as usize);
            self.sync_rows_to_model(window, cx);
        }
    }

    fn remove_row(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if index < self.rows.len() {
            self.rows.remove(index);
        }
        self.sync_rows_to_model(window, cx);
    }

    fn run_test(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut dns = self.current(cx);
        dns.mode = DnsMode::Custom;
        if dns.uses_variables() {
            let ctx = crate::state::variables::variables(cx).context(&[]);
            let mut resolver = getcat_core::vars::Resolver::new(&ctx);
            for srv in &mut dns.servers {
                resolver.resolve_in(&mut srv.address);
                resolver.resolve_in(&mut srv.bootstrap_ip);
            }
        }
        let domain = self.test_domain.read(cx).value().trim().to_string();
        let custom_cas = crate::state::workspaces::effective_request_settings(cx).custom_ca_certs;

        self.test_state = DnsTestState::Running;
        cx.notify();

        let fut = Tokio::spawn_result(cx, async move {
            Ok(test_query(&dns, &domain, &custom_cas).await)
        });
        self._test_task = Some(cx.spawn_in(window, async move |this, cx| {
            let outcome = match fut.await {
                Ok(res) => res,
                Err(err) => Err(err.to_string()),
            };
            let _ = this.update(cx, |this, cx| {
                this.test_state = DnsTestState::Done(outcome);
                cx.notify();
            });
        }));
    }
}

fn ip_strategy_label(strategy: DnsIpStrategy) -> SharedString {
    match strategy {
        DnsIpStrategy::DualStack => tr!("dns.ip_dual"),
        DnsIpStrategy::Ipv4Only => tr!("dns.ip_v4_only"),
        DnsIpStrategy::Ipv6Only => tr!("dns.ip_v6_only"),
        DnsIpStrategy::Ipv4First => tr!("dns.ip_v4_first"),
        DnsIpStrategy::Ipv6First => tr!("dns.ip_v6_first"),
    }
}

fn strategy_label(strategy: DnsStrategy) -> SharedString {
    match strategy {
        DnsStrategy::Sequential => tr!("dns.strategy_sequential"),
        DnsStrategy::Concurrent => tr!("dns.strategy_concurrent"),
    }
}

impl Render for DnsConfigEditor {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let cfg = self.current(cx);

        // Reconcile if the backing server list was changed externally (e.g., Reset, storage switch,
        // or programmatic test mutation).
        if cfg.servers != self.last_synced_servers {
            self.rebuild_rows(&cfg.servers, window, cx);
        } else if self.rows.is_empty() {
            self.push_row(true, "", "", window, cx);
        }

        let muted = cx.theme().muted_foreground;
        let mono = cx.theme().mono_font_family.clone();
        let border = cx.theme().border;
        let row_border = cx.theme().table_row_border;
        let hover_bg = cx.theme().table_hover;
        let radius = cx.theme().radius;
        let prefix = self.id_prefix;

        // Keep timeout input synchronized if external reset occurred (only when not focused).
        let expected_timeout = cfg.clamped_timeout_ms().to_string();
        if self.timeout_ms.read(cx).value().as_ref() != expected_timeout.as_str()
            && !self.timeout_ms.read(cx).focus_handle(cx).is_focused(window)
        {
            self.timeout_ms
                .update(cx, |s, cx| s.set_value(expected_timeout, window, cx));
        }

        let total_rows = self.rows.len();
        let non_empty_count = self
            .rows
            .iter()
            .filter(|r| !Self::row_is_empty(r, cx))
            .count();

        // Collect first invalid server error for a subtle validation hint beneath the table.
        let mut first_invalid: Option<SharedString> = None;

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
                    .w(px(62.))
                    .flex_none()
                    .h_full()
                    .flex()
                    .items_center()
                    .px_2()
                    .border_r_1()
                    .border_color(row_border)
                    .child(tr!("dns.col_protocol")),
            )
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
                    .child(tr!("dns.col_server")),
            )
            .child(
                div()
                    .w(px(140.))
                    .flex_none()
                    .h_full()
                    .flex()
                    .items_center()
                    .px_2()
                    .border_r_1()
                    .border_color(row_border)
                    .child(tr!("dns.col_bootstrap")),
            )
            .child(div().w(px(74.)).flex_none());

        let row_elements: Vec<_> = self
            .rows
            .iter()
            .enumerate()
            .map(|(ix, row)| {
                let is_empty = Self::row_is_empty(row, cx);
                let is_last = ix + 1 == total_rows;
                let enabled = row.enabled;
                let addr_str = row.address.read(cx).value().trim().to_string();
                let boot_str = row.bootstrap_ip.read(cx).value().trim().to_string();

                let proto_cell = if is_empty {
                    div()
                        .text_xs()
                        .text_color(muted)
                        .opacity(0.5)
                        .child("—")
                        .into_any_element()
                } else {
                    let srv = DnsServer::with_bootstrap(addr_str.clone(), boot_str);
                    let parsed = (!srv.uses_variables()).then(|| parse_dns_server(&srv));
                    let badge: SharedString = match &parsed {
                        None => tr!("dns.variable_tag"),
                        Some(Ok(p)) => p.protocol.label().into(),
                        Some(Err(err)) => {
                            if first_invalid.is_none() {
                                first_invalid =
                                    Some(tr!("dns.invalid_server", error = err.to_string()));
                            }
                            tr!("dns.invalid_tag")
                        }
                    };
                    let is_invalid = matches!(parsed, Some(Err(_)));
                    let is_encrypted =
                        matches!(parsed, Some(Ok(ref p)) if p.protocol.is_encrypted());
                    if is_invalid {
                        Tag::danger().xsmall().child(badge).into_any_element()
                    } else if is_encrypted {
                        let success = cx.theme().success;
                        Tag::custom(success, success, success)
                            .outline()
                            .xsmall()
                            .child(badge)
                            .into_any_element()
                    } else {
                        Tag::secondary().xsmall().child(badge).into_any_element()
                    }
                };

                let addr_aria = row_aria_label(ix, &tr!("dns.address_aria"));
                let boot_aria = row_aria_label(ix, &tr!("dns.bootstrap_aria"));
                let toggle_aria = row_aria_label(ix, &tr!("kv.enabled"));
                let remove_aria = row_aria_label(ix, &tr!("kv.remove"));

                h_flex()
                    .id((prefix, 1000 + ix))
                    .w_full()
                    .h(TABLE_SIZE.table_row_height())
                    .flex_none()
                    .when(!is_last, |h| h.border_b_1().border_color(row_border))
                    .hover(|d| d.bg(hover_bg))
                    // Enabled checkbox column (matching KvTable)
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
                                        this.toggle_row(ix, *val, window, cx);
                                    })),
                            ),
                    )
                    // Protocol auto-detected badge column
                    .child(
                        div()
                            .w(px(62.))
                            .flex_none()
                            .h_full()
                            .flex()
                            .items_center()
                            .justify_center()
                            .px_1()
                            .border_r_1()
                            .border_color(row_border)
                            .child(proto_cell),
                    )
                    // Inline editable DNS address cell (borderless Input, exact KvTable feel)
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
                                Input::new(&row.address)
                                    .small()
                                    .appearance(false)
                                    .w_full()
                                    .aria_label(addr_aria),
                            ),
                    )
                    // Inline editable Bootstrap IP cell
                    .child(
                        div()
                            .w(px(140.))
                            .flex_none()
                            .h_full()
                            .flex()
                            .items_center()
                            .border_r_1()
                            .border_color(row_border)
                            .when(!enabled && !is_empty, |d| d.opacity(0.55))
                            .child(
                                Input::new(&row.bootstrap_ip)
                                    .small()
                                    .appearance(false)
                                    .w_full()
                                    .aria_label(boot_aria),
                            ),
                    )
                    // Row actions: ↑ ↓ reorder (when multiple non-empty rows) + × remove
                    .child(
                        h_flex()
                            .w(px(74.))
                            .flex_none()
                            .h_full()
                            .items_center()
                            .justify_end()
                            .pr_1()
                            .gap_0p5()
                            .when(!is_empty && non_empty_count > 1, |h| {
                                h.child(
                                    Button::new((prefix, 3000 + ix))
                                        .ghost()
                                        .xsmall()
                                        .icon(IconName::ArrowUp)
                                        .disabled(ix == 0)
                                        .accessibility_label(tr!(
                                            "dns.move_up_aria",
                                            server = addr_str.clone()
                                        ))
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.move_row(ix, -1, window, cx);
                                        })),
                                )
                                .child(
                                    Button::new((prefix, 4000 + ix))
                                        .ghost()
                                        .xsmall()
                                        .icon(IconName::ArrowDown)
                                        .disabled(ix + 1 >= non_empty_count)
                                        .accessibility_label(tr!(
                                            "dns.move_down_aria",
                                            server = addr_str.clone()
                                        ))
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.move_row(ix, 1, window, cx);
                                        })),
                                )
                            })
                            .when(!is_empty, |h| {
                                h.child(
                                    Button::new((prefix, 5000 + ix))
                                        .ghost()
                                        .xsmall()
                                        .icon(IconName::Close)
                                        .accessibility_label(remove_aria.clone())
                                        .tooltip(remove_aria)
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.remove_row(ix, window, cx);
                                        })),
                                )
                            }),
                    )
            })
            .collect();

        let me_for_presets = cx.entity().downgrade();
        let presets_button = Button::new((prefix, 10usize))
            .outline()
            .xsmall()
            .icon(IconName::Plus)
            .label(tr!("dns.presets"))
            .dropdown_caret(true)
            .accessibility_label(tr!("dns.presets_aria"))
            .dropdown_menu_with_anchor(Anchor::TopRight, move |mut menu, _, _| {
                for preset in DNS_PRESETS {
                    let me = me_for_presets.clone();
                    let label = format!("{} ({})", preset.label, preset.address);
                    let addr = preset.address;
                    let boot = preset.bootstrap_ip;
                    menu = menu.item(PopupMenuItem::new(label).on_click(move |_, window, cx| {
                        if let Some(me) = me.upgrade() {
                            me.update(cx, |this, cx| this.add_preset(addr, boot, window, cx));
                        }
                    }));
                }
                menu
            });

        let add_row_button = Button::new((prefix, 11usize))
            .outline()
            .xsmall()
            .icon(IconName::Plus)
            .label(tr!("dns.add_server"))
            .accessibility_label(tr!("dns.add_server"))
            .on_click(cx.listener(|this, _, window, cx| {
                this.add_empty_row_and_focus(window, cx);
            }));

        let strategy_tabs = div()
            .id((prefix, 20usize))
            .role(Role::Group)
            .aria_label(tr!("dns.strategy"))
            .child(
                TabBar::new((prefix, 21usize))
                    .segmented()
                    .xsmall()
                    .selected_index(cfg.strategy.index())
                    .on_click(cx.listener(|this, ix: &usize, _, cx| {
                        let next = DnsStrategy::from_index(*ix);
                        this.mutate(cx, |s| s.strategy = next);
                    }))
                    .children(
                        DnsStrategy::ALL
                            .iter()
                            .map(|s| Tab::new().label(strategy_label(*s))),
                    ),
            );

        let ip_tabs = div()
            .id((prefix, 30usize))
            .role(Role::Group)
            .aria_label(tr!("dns.ip_family"))
            .child(
                TabBar::new((prefix, 31usize))
                    .segmented()
                    .xsmall()
                    .selected_index(cfg.ip_strategy.index())
                    .on_click(cx.listener(|this, ix: &usize, _, cx| {
                        let next = DnsIpStrategy::from_index(*ix);
                        this.mutate(cx, |s| s.ip_strategy = next);
                    }))
                    .children(
                        DnsIpStrategy::ALL
                            .iter()
                            .map(|s| Tab::new().label(ip_strategy_label(*s))),
                    ),
            );

        let test_banner = match &self.test_state {
            DnsTestState::Idle => None,
            DnsTestState::Running => Some(
                div()
                    .text_xs()
                    .text_color(muted)
                    .child(tr!("dns.test_running"))
                    .into_any_element(),
            ),
            DnsTestState::Done(Ok(details)) => {
                let (proto, server) = match &details.source {
                    DnsSource::Custom {
                        protocol, server, ..
                    } => (protocol.label(), server.as_str()),
                    _ => ("DNS", details.query_host.as_str()),
                };
                let ips = details.resolved_ips.join(", ");
                let ms = format_duration(details.duration);
                let msg = match details.ttl_secs {
                    Some(ttl) => tr!(
                        "dns.test_ok_ttl",
                        proto = proto,
                        server = server,
                        ips = ips,
                        ms = ms,
                        ttl = ttl.to_string()
                    ),
                    None => tr!(
                        "dns.test_ok",
                        proto = proto,
                        server = server,
                        ips = ips,
                        ms = ms
                    ),
                };
                Some(
                    div()
                        .text_xs()
                        .font_family(mono.clone())
                        .text_color(cx.theme().success)
                        .child(msg)
                        .into_any_element(),
                )
            }
            DnsTestState::Done(Err(err)) => Some(
                div()
                    .text_xs()
                    .text_color(cx.theme().danger)
                    .child(tr!("dns.test_failed", error = err.clone()))
                    .into_any_element(),
            ),
        };

        v_flex()
            .id((prefix, 0usize))
            .w_full()
            .gap_3()
            // Compact table toolbar + inline-editable Headers-style server table
            .child(
                v_flex()
                    .w_full()
                    .gap_1p5()
                    .child(
                        h_flex()
                            .w_full()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .flex_wrap()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(muted)
                                    .child(tr!("dns.bootstrap_hint")),
                            )
                            .child(
                                h_flex()
                                    .flex_none()
                                    .gap_1p5()
                                    .items_center()
                                    .child(add_row_button)
                                    .child(presets_button),
                            ),
                    )
                    .child(
                        v_flex()
                            .w_full()
                            .rounded(radius)
                            .border_1()
                            .border_color(border)
                            .bg(cx.theme().table)
                            .overflow_hidden()
                            .child(table_header)
                            .children(row_elements),
                    )
                    .when_some(first_invalid, |v, error| {
                        v.child(div().text_xs().text_color(cx.theme().danger).child(error))
                    }),
            )
            // Strategy + IP family + Timeout + Cache
            .child(
                v_flex()
                    .w_full()
                    .gap_2()
                    .child(
                        h_flex()
                            .w_full()
                            .justify_between()
                            .items_center()
                            .gap_3()
                            .flex_wrap()
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .child(tr!("dns.strategy")),
                            )
                            .child(strategy_tabs),
                    )
                    .child(
                        h_flex()
                            .w_full()
                            .justify_between()
                            .items_center()
                            .gap_3()
                            .flex_wrap()
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .child(tr!("dns.ip_family")),
                            )
                            .child(ip_tabs),
                    )
                    .child(
                        h_flex()
                            .w_full()
                            .justify_between()
                            .items_center()
                            .gap_3()
                            .flex_wrap()
                            .child(
                                h_flex()
                                    .gap_2()
                                    .items_center()
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_weight(FontWeight::MEDIUM)
                                            .child(tr!("dns.timeout_ms")),
                                    )
                                    .child(
                                        div().w(px(84.)).child(
                                            Input::new(&self.timeout_ms)
                                                .small()
                                                .aria_label(tr!("dns.timeout_ms")),
                                        ),
                                    ),
                            )
                            .child(
                                h_flex()
                                    .gap_2()
                                    .items_center()
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_weight(FontWeight::MEDIUM)
                                            .child(tr!("dns.cache_enabled")),
                                    )
                                    .child(
                                        Switch::new((prefix, 40usize))
                                            .small()
                                            .checked(cfg.cache_enabled)
                                            .accessibility_label(tr!("dns.cache_enabled"))
                                            .on_click(cx.listener(|this, val: &bool, _, cx| {
                                                let enabled = *val;
                                                this.mutate(cx, |s| s.cache_enabled = enabled);
                                            })),
                                    )
                                    .when(self.show_clear_cache, |h| {
                                        h.child(
                                            Button::new((prefix, 41usize))
                                                .ghost()
                                                .xsmall()
                                                .label(tr!("dns.clear_cache"))
                                                .accessibility_label(tr!("dns.clear_cache_aria"))
                                                .on_click(|_, _, cx| {
                                                    bridge::clear_dns_cache(cx);
                                                }),
                                        )
                                    }),
                            ),
                    ),
            )
            // Live DNS test bar
            .child(
                v_flex()
                    .w_full()
                    .gap_1p5()
                    .child(
                        h_flex()
                            .w_full()
                            .gap_2()
                            .items_center()
                            .child(
                                div().flex_1().min_w_0().child(
                                    Input::new(&self.test_domain)
                                        .small()
                                        .aria_label(tr!("dns.test_domain_aria")),
                                ),
                            )
                            .child(
                                Button::new((prefix, 50usize))
                                    .outline()
                                    .small()
                                    .disabled(
                                        cfg.servers.iter().all(|s| !s.enabled)
                                            || matches!(self.test_state, DnsTestState::Running),
                                    )
                                    .label(tr!("dns.test_button"))
                                    .accessibility_label(tr!("dns.test_button"))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.run_test(window, cx);
                                    })),
                            ),
                    )
                    .when_some(test_banner, |v, banner| v.child(banner)),
            )
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::TestAppContext;

    use super::*;
    use crate::state::settings;

    #[gpui_kit::test]
    fn dns_table_inline_edits_auto_appends_empty_row_and_inserts_presets(cx: &mut TestAppContext) {
        let _locale = crate::i18n::locale_test_lock();
        let previous = rust_i18n::locale().to_string();
        rust_i18n::set_locale("en");

        cx.update(|cx| {
            crate::i18n::init();
            gpui_kit::init(cx);
            crate::theme::install(cx);
            crate::bridge::init(cx);
            settings::install(cx, None);
        });

        let (editor, vcx) = cx.add_window_view(|window, cx| {
            let initial = settings::current(cx).request.dns.clone();
            DnsConfigEditor::new(
                "test-dns-inline",
                initial,
                false,
                |cx| settings::current(cx).request.dns.clone(),
                |next, cx| settings::update(cx, |s| s.request.dns = next),
                window,
                cx,
            )
        });

        // Starts with 1 empty trailing row.
        vcx.read(|app| assert_eq!(editor.read(app).rows.len(), 1));

        // Typing into row 0 auto-appends a trailing blank row and persists to DnsSettings.
        let addr0 = vcx.read(|app| editor.read(app).rows[0].address.clone());
        vcx.update(|window, cx| addr0.update(cx, |s, cx| s.insert("1.1.1.1", window, cx)));
        vcx.read(|app| {
            let ed = editor.read(app);
            assert_eq!(ed.rows.len(), 2);
            let dns = &settings::current(app).request.dns;
            assert_eq!(dns.mode, DnsMode::Custom);
            assert_eq!(dns.servers.len(), 1);
            assert_eq!(dns.servers[0].address, "1.1.1.1");
        });

        // Editing row 0 in place updates the existing entry without delete-and-readd.
        let (addr0, boot0) = vcx.read(|app| {
            let r = &editor.read(app).rows[0];
            (r.address.clone(), r.bootstrap_ip.clone())
        });
        vcx.update(|window, cx| {
            addr0.update(cx, |s, cx| {
                s.set_value("", window, cx);
                s.insert("https://dns.google/dns-query", window, cx);
            });
            boot0.update(cx, |s, cx| s.insert("8.8.8.8", window, cx));
        });
        vcx.read(|app| {
            let dns = &settings::current(app).request.dns;
            assert_eq!(dns.servers.len(), 1);
            assert_eq!(dns.servers[0].address, "https://dns.google/dns-query");
            assert_eq!(dns.servers[0].bootstrap_ip, "8.8.8.8");
        });

        // Adding a preset inserts before the trailing blank row.
        vcx.update(|window, cx| {
            editor.update(cx, |ed, cx| {
                ed.add_preset("quic://dns.adguard-dns.com", "94.140.14.14", window, cx);
            });
        });
        vcx.read(|app| {
            let ed = editor.read(app);
            assert_eq!(ed.rows.len(), 3);
            let dns = &settings::current(app).request.dns;
            assert_eq!(dns.servers.len(), 2);
            assert_eq!(dns.servers[1].address, "quic://dns.adguard-dns.com");
        });

        // Removing row 0 keeps row 1 and the trailing blank row.
        vcx.update(|window, cx| {
            editor.update(cx, |ed, cx| ed.remove_row(0, window, cx));
        });
        vcx.read(|app| {
            let ed = editor.read(app);
            assert_eq!(ed.rows.len(), 2);
            let dns = &settings::current(app).request.dns;
            assert_eq!(dns.servers.len(), 1);
            assert_eq!(dns.servers[0].address, "quic://dns.adguard-dns.com");
        });

        rust_i18n::set_locale(&previous);
    }
}
