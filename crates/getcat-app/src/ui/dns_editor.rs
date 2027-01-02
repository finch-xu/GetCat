//! Reusable multi-protocol DNS configuration editor shared identically by Global Settings,
//! Workspace Settings, and Per-Request Settings.
//!
//! Uses the same inline-editable table paradigm as the Request Headers table (`KvTable`):
//! every server row can be edited in place (address, bootstrap IP, enabled toggle, reorder,
//! remove), and an empty editable row is always kept at the bottom so adding a server never
//! requires a separate form or delete-then-readd cycle.

use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;

use getcat_core::dns::{
    DnsDetails, DnsFilterTag, DnsPresetFilterCategory, DnsPresetProtocolFilter, DnsSource,
    count_providers_in_category, filter_preset_providers, parse_dns_server, test_query,
};
use getcat_core::model::{
    DNS_TIMEOUT_MS_RANGE, DnsIpStrategy, DnsMode, DnsServer, DnsSettings, DnsStrategy,
};
use gpui_kit::component::{
    ActiveTheme, Disableable as _, Icon, IconName, Sizable as _,
    button::{Button, ButtonVariants},
    checkbox::Checkbox,
    h_flex,
    input::{Input, InputEvent, InputState},
    popover::{Popover, PopoverState},
    scroll::ScrollableElement as _,
    switch::Switch,
    tab::{Tab, TabBar},
    tag::Tag,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    Anchor, AnyElement, App, AppContext as _, Context, Entity, Focusable as _, FontWeight,
    InteractiveElement, IntoElement, ParentElement, Render, Role, SharedString,
    StatefulInteractiveElement as _, Styled, Subscription, Task, WeakEntity, Window, div, px,
};
use gpui_tokio::Tokio;

use crate::bridge;
use crate::i18n::{Locale, tr};
use crate::ui::kv_table::{TABLE_SIZE, row_aria_label};
use crate::ui::{format_duration, tint_bg};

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
    preset_search: Entity<InputState>,
    preset_category: DnsPresetFilterCategory,
    preset_proto_filter: DnsPresetProtocolFilter,
    active_preset_popover: RefCell<Option<WeakEntity<PopoverState>>>,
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
        let preset_search = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr!("dns.preset_search_placeholder"))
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
            cx.subscribe_in(&preset_search, window, |this, _, ev: &InputEvent, _, cx| {
                if matches!(ev, InputEvent::Change) {
                    this.notify_preset_popover(cx);
                    cx.notify();
                }
            }),
            cx.observe_global_in::<Locale>(window, |this, window, cx| {
                this.refresh_placeholders(window, cx);
                this.notify_preset_popover(cx);
            }),
        ];

        let mut editor = Self {
            id_prefix,
            rows: Vec::new(),
            last_synced_servers: initial.servers.clone(),
            timeout_ms,
            test_domain,
            preset_search,
            preset_category: DnsPresetFilterCategory::Popular,
            preset_proto_filter: DnsPresetProtocolFilter::All,
            active_preset_popover: RefCell::new(None),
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
        self.preset_search.update(cx, |s, cx| {
            s.set_placeholder(tr!("dns.preset_search_placeholder"), window, cx)
        });
    }

    fn notify_preset_popover(&self, cx: &mut App) {
        if let Some(pop) = self
            .active_preset_popover
            .borrow()
            .as_ref()
            .and_then(WeakEntity::upgrade)
        {
            pop.update(cx, |_, cx| cx.notify());
        }
    }

    fn set_preset_category(
        &mut self,
        category: DnsPresetFilterCategory,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.preset_category = category;
        if !self.preset_search.read(cx).value().is_empty() {
            self.preset_search
                .update(cx, |s, cx| s.set_value("", window, cx));
        }
        self.notify_preset_popover(cx);
        cx.notify();
    }

    fn set_preset_proto_filter(&mut self, proto: DnsPresetProtocolFilter, cx: &mut Context<Self>) {
        self.preset_proto_filter = proto;
        self.notify_preset_popover(cx);
        cx.notify();
    }

    fn toggle_preset(
        &mut self,
        address: &str,
        bootstrap_ip: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let existing_ix = self.rows.iter().position(|r| {
            r.address
                .read(cx)
                .value()
                .trim()
                .eq_ignore_ascii_case(address)
        });
        if let Some(ix) = existing_ix {
            self.remove_row(ix, window, cx);
        } else {
            self.add_preset(address, bootstrap_ip, window, cx);
        }
        self.notify_preset_popover(cx);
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
        let me_for_open = me_for_presets.clone();
        let presets_button = Popover::new((prefix, 10usize))
            .anchor(Anchor::TopRight)
            .offset(px(6.))
            .p_0()
            .overflow_hidden()
            .on_open_change(move |open, window, cx| {
                if *open && let Some(me) = me_for_open.upgrade() {
                    let search = me.read(cx).preset_search.clone();
                    search.update(cx, |s, cx| s.focus(window, cx));
                }
            })
            .trigger(
                Button::new((prefix, 12usize))
                    .outline()
                    .xsmall()
                    .icon(IconName::Plus)
                    .label(tr!("dns.presets"))
                    .dropdown_caret(true)
                    .accessibility_label(tr!("dns.presets_aria")),
            )
            .content(move |_, window, cx| {
                let popover = cx.entity().downgrade();
                render_preset_popover_panel(me_for_presets.clone(), popover, window, cx)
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

fn preset_category_label(category: DnsPresetFilterCategory) -> SharedString {
    match category {
        DnsPresetFilterCategory::Popular => tr!("dns.preset_cat_popular"),
        DnsPresetFilterCategory::China => tr!("dns.preset_cat_china"),
        DnsPresetFilterCategory::Anycast => tr!("dns.preset_cat_anycast"),
        DnsPresetFilterCategory::Regional => tr!("dns.preset_cat_regional"),
        DnsPresetFilterCategory::Personal => tr!("dns.preset_cat_personal"),
        DnsPresetFilterCategory::All => tr!("dns.preset_cat_all"),
    }
}

fn preset_proto_filter_label(proto: DnsPresetProtocolFilter) -> SharedString {
    match proto {
        DnsPresetProtocolFilter::All => tr!("dns.preset_proto_all"),
        DnsPresetProtocolFilter::Encrypted => tr!("dns.preset_proto_encrypted"),
        DnsPresetProtocolFilter::Doh => "DoH".into(),
        DnsPresetProtocolFilter::Doh3 => "DoH3".into(),
        DnsPresetProtocolFilter::Doq => "DoQ".into(),
        DnsPresetProtocolFilter::Dot => "DoT".into(),
        DnsPresetProtocolFilter::Udp => "UDP".into(),
    }
}

fn preset_tag_badge(tag: DnsFilterTag, cx: &App) -> AnyElement {
    let theme = cx.theme();
    match tag {
        DnsFilterTag::Unfiltered => Tag::secondary()
            .xsmall()
            .child(tr!("dns.preset_tag_unfiltered"))
            .into_any_element(),
        DnsFilterTag::AdBlock => Tag::custom(theme.info, theme.info, theme.info)
            .outline()
            .xsmall()
            .child(tr!("dns.preset_tag_adblock"))
            .into_any_element(),
        DnsFilterTag::Security => Tag::custom(theme.warning, theme.warning, theme.warning)
            .outline()
            .xsmall()
            .child(tr!("dns.preset_tag_security"))
            .into_any_element(),
        DnsFilterTag::Family => Tag::custom(theme.danger, theme.danger, theme.danger)
            .outline()
            .xsmall()
            .child(tr!("dns.preset_tag_family"))
            .into_any_element(),
        DnsFilterTag::Privacy => Tag::custom(theme.success, theme.success, theme.success)
            .outline()
            .xsmall()
            .child(tr!("dns.preset_tag_privacy"))
            .into_any_element(),
    }
}

fn effective_preset_query(raw_query: &str) -> String {
    let q = raw_query.trim();
    if q.is_empty() || q.is_ascii() {
        return q.to_string();
    }
    let q_lower = q.to_lowercase();
    let localized_aliases = [
        (tr!("dns.preset_tag_unfiltered"), "unfiltered"),
        (tr!("dns.preset_tag_adblock"), "adblock"),
        (tr!("dns.preset_tag_security"), "security"),
        (tr!("dns.preset_tag_family"), "family"),
        (tr!("dns.preset_tag_privacy"), "privacy"),
        (tr!("dns.preset_cat_china"), "china"),
        (tr!("dns.preset_cat_anycast"), "anycast"),
    ];
    for (label, canonical) in localized_aliases {
        if label.to_lowercase().contains(&q_lower) {
            return canonical.to_string();
        }
    }
    q.to_string()
}

fn render_preset_popover_panel(
    editor_weak: WeakEntity<DnsConfigEditor>,
    popover: WeakEntity<PopoverState>,
    window: &Window,
    cx: &App,
) -> AnyElement {
    let Some(editor) = editor_weak.upgrade() else {
        return div().into_any_element();
    };

    let (prefix, search_input, active_category, proto_filter, selected_addrs) = {
        let ed = editor.read(cx);
        *ed.active_preset_popover.borrow_mut() = Some(popover);
        let addrs: HashSet<String> = ed
            .rows
            .iter()
            .filter_map(|r| {
                let v = r.address.read(cx).value().trim().to_ascii_lowercase();
                (!v.is_empty()).then_some(v)
            })
            .collect();
        (
            ed.id_prefix,
            ed.preset_search.clone(),
            ed.preset_category,
            ed.preset_proto_filter,
            addrs,
        )
    };

    let query = search_input.read(cx).value().trim().to_string();
    let has_query = !query.is_empty();
    let effective_query = effective_preset_query(&query);
    let filtered = filter_preset_providers(active_category, proto_filter, &effective_query);
    let total_providers = filtered.len();
    let total_endpoints: usize = filtered
        .iter()
        .map(|p| p.variants.iter().map(|v| v.endpoints.len()).sum::<usize>())
        .sum();
    let selected_count = selected_addrs.len();

    let viewport = window.viewport_size();
    let panel_width = (f32::from(viewport.width) - 48.).clamp(380., 580.);
    let panel_height = (f32::from(viewport.height) - 140.).clamp(300., 400.);

    let border = cx.theme().border;
    let row_border = cx.theme().table_row_border;
    let muted = cx.theme().muted_foreground;
    let fg = cx.theme().foreground;
    let group_box = cx.theme().group_box;
    let sidebar_bg = cx.theme().sidebar;
    let bg = cx.theme().background;
    let secondary = cx.theme().secondary;
    let list_hover = cx.theme().list_hover;
    let list_active = cx.theme().list_active;
    let primary = cx.theme().primary;
    let primary_fg = cx.theme().primary_foreground;
    let success = cx.theme().success;
    let mono = cx.theme().mono_font_family.clone();
    let radius = cx.theme().radius;

    // Protocol filter pills row
    let proto_pills = h_flex()
        .w_full()
        .items_center()
        .gap_1()
        .flex_wrap()
        .child(
            div()
                .text_xs()
                .text_color(muted)
                .pr_0p5()
                .child(tr!("dns.preset_proto_label")),
        )
        .children(
            DnsPresetProtocolFilter::ALL
                .into_iter()
                .enumerate()
                .map(|(ix, pf)| {
                    let is_active = pf == proto_filter;
                    let is_enc_pill = pf == DnsPresetProtocolFilter::Encrypted;
                    let label = preset_proto_filter_label(pf);
                    let ed_ref = editor_weak.clone();

                    let (pill_bg, pill_fg, pill_border) = if is_active && is_enc_pill {
                        (success, cx.theme().success_foreground, success)
                    } else if is_active {
                        (primary, primary_fg, primary)
                    } else {
                        (bg, muted, border)
                    };

                    div()
                        .id((prefix, 7000 + ix))
                        .role(Role::Button)
                        .aria_label(label.clone())
                        .px_2()
                        .py(px(2.))
                        .rounded_full()
                        .border_1()
                        .border_color(pill_border)
                        .bg(pill_bg)
                        .text_xs()
                        .font_weight(if is_active {
                            FontWeight::SEMIBOLD
                        } else {
                            FontWeight::MEDIUM
                        })
                        .text_color(pill_fg)
                        .cursor_pointer()
                        .when(!is_active, |d| d.hover(|s| s.bg(list_hover).text_color(fg)))
                        .on_click(move |_, _, cx| {
                            if let Some(ed) = ed_ref.upgrade() {
                                ed.update(cx, |this, cx| this.set_preset_proto_filter(pf, cx));
                            }
                        })
                        .child(label)
                }),
        );

    // Left category rail
    let build_cat_item = |ix: usize, cat: DnsPresetFilterCategory| {
        let count = count_providers_in_category(cat, proto_filter);
        let is_active = !has_query && cat == active_category;
        let label = preset_category_label(cat);
        let ed_ref = editor_weak.clone();

        h_flex()
            .id((prefix, 7100 + ix))
            .role(Role::Button)
            .aria_label(label.clone())
            .w_full()
            .flex_none()
            .items_center()
            .justify_between()
            .gap_1p5()
            .px_2()
            .py_1()
            .rounded(radius)
            .cursor_pointer()
            .bg(if is_active {
                list_active
            } else {
                cx.theme().transparent
            })
            .text_color(if is_active { fg } else { muted })
            .font_weight(if is_active {
                FontWeight::SEMIBOLD
            } else {
                FontWeight::NORMAL
            })
            .hover(|s| s.bg(list_hover).text_color(fg))
            .on_click(move |_, window, cx| {
                if let Some(ed) = ed_ref.upgrade() {
                    ed.update(cx, |this, cx| this.set_preset_category(cat, window, cx));
                }
            })
            .child(div().flex_1().min_w_0().truncate().text_xs().child(label))
            .child(
                div()
                    .flex_none()
                    .px_1p5()
                    .rounded_full()
                    .bg(if is_active { primary } else { secondary })
                    .text_color(if is_active { primary_fg } else { muted })
                    .text_xs()
                    .font_family(mono.clone())
                    .child(count.to_string()),
            )
    };

    let cat_rail = v_flex()
        .id((prefix, 7200usize))
        .w(px(148.))
        .flex_none()
        .h_full()
        .bg(sidebar_bg)
        .border_r_1()
        .border_color(border)
        .p_1p5()
        .gap_0p5()
        .overflow_y_scrollbar()
        .child(
            div()
                .flex_none()
                .px_2()
                .pt_0p5()
                .pb_1()
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(muted)
                .opacity(0.78)
                .child(tr!("dns.preset_group_quick")),
        )
        .child(build_cat_item(0, DnsPresetFilterCategory::Popular))
        .child(build_cat_item(1, DnsPresetFilterCategory::China))
        .child(
            div()
                .flex_none()
                .px_2()
                .pt_2()
                .pb_1()
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(muted)
                .opacity(0.78)
                .child(tr!("dns.preset_group_arch")),
        )
        .child(build_cat_item(2, DnsPresetFilterCategory::Anycast))
        .child(build_cat_item(3, DnsPresetFilterCategory::Regional))
        .child(build_cat_item(4, DnsPresetFilterCategory::Personal))
        .child(build_cat_item(5, DnsPresetFilterCategory::All));

    // Right provider cards list
    let mut row_uid = 8000usize;
    let provider_cards: Vec<AnyElement> = filtered
        .into_iter()
        .map(|fp| {
            let provider = fp.provider;
            let show_variant_header = fp.variants.len() > 1
                || fp
                    .variants
                    .first()
                    .is_some_and(|v| !v.variant.name.is_empty() || !v.variant.tags.is_empty());

            let variant_sections: Vec<AnyElement> = fp
                .variants
                .into_iter()
                .enumerate()
                .map(|(v_ix, fv)| {
                    let variant = fv.variant;
                    let variant_title: SharedString = if variant.name.is_empty() {
                        tr!("dns.preset_variant_default")
                    } else {
                        variant.name.into()
                    };

                    let ep_rows: Vec<AnyElement> = fv
                        .endpoints
                        .into_iter()
                        .map(|ep| {
                            let id = row_uid;
                            row_uid += 1;
                            let is_added =
                                selected_addrs.contains(&ep.address.to_ascii_lowercase());
                            let proto_label: SharedString = if ep.is_ipv6 {
                                tr!("dns.preset_udp_v6")
                            } else {
                                ep.protocol.label().into()
                            };
                            let proto_badge = if ep.protocol.is_encrypted() {
                                Tag::custom(success, success, success)
                                    .outline()
                                    .xsmall()
                                    .child(proto_label)
                                    .into_any_element()
                            } else {
                                Tag::secondary()
                                    .xsmall()
                                    .child(proto_label)
                                    .into_any_element()
                            };

                            let addr = ep.address;
                            let boot = ep.bootstrap_ip;
                            let ed_ref = editor_weak.clone();
                            let action_badge = if is_added {
                                h_flex()
                                    .flex_none()
                                    .items_center()
                                    .gap_1()
                                    .px_1p5()
                                    .py(px(2.))
                                    .rounded(px(5.))
                                    .border_1()
                                    .border_color(success.opacity(0.45))
                                    .bg(tint_bg(success, 0.13, bg, cx))
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(success)
                                    .child(Icon::new(IconName::Check).size_3())
                                    .child(tr!("dns.preset_added"))
                            } else {
                                h_flex()
                                    .flex_none()
                                    .items_center()
                                    .gap_0p5()
                                    .px_1p5()
                                    .py(px(2.))
                                    .rounded(px(5.))
                                    .border_1()
                                    .border_color(border)
                                    .bg(cx.theme().background)
                                    .text_xs()
                                    .text_color(muted)
                                    .child(Icon::new(IconName::Plus).size_3())
                                    .child(tr!("dns.preset_add"))
                            };

                            h_flex()
                                .id((prefix, id))
                                .role(Role::Button)
                                .aria_label(tr!("dns.preset_toggle_aria", server = addr))
                                .w_full()
                                .flex_none()
                                .items_center()
                                .gap_2()
                                .px_2p5()
                                .py_1()
                                .cursor_pointer()
                                .bg(if is_added {
                                    list_active
                                } else {
                                    cx.theme().transparent
                                })
                                .hover(|s| s.bg(list_hover))
                                .on_click(move |_, window, cx| {
                                    if let Some(ed) = ed_ref.upgrade() {
                                        ed.update(cx, |this, cx| {
                                            this.toggle_preset(addr, boot, window, cx);
                                        });
                                    }
                                })
                                .child(
                                    div()
                                        .w(px(52.))
                                        .flex_none()
                                        .flex()
                                        .items_center()
                                        .child(proto_badge),
                                )
                                .child(
                                    v_flex()
                                        .flex_1()
                                        .min_w_0()
                                        .child(
                                            div()
                                                .w_full()
                                                .truncate()
                                                .text_xs()
                                                .font_family(mono.clone())
                                                .text_color(fg)
                                                .child(addr),
                                        )
                                        .when(!boot.is_empty(), |v| {
                                            v.child(
                                                div()
                                                    .w_full()
                                                    .truncate()
                                                    .text_xs()
                                                    .font_family(mono.clone())
                                                    .text_color(muted)
                                                    .opacity(0.85)
                                                    .child(tr!("dns.bootstrap_tag", ip = boot)),
                                            )
                                        }),
                                )
                                .child(action_badge)
                                .into_any_element()
                        })
                        .collect();

                    v_flex()
                        .w_full()
                        .flex_none()
                        .when(v_ix > 0, |v| v.border_t_1().border_color(row_border))
                        .when(show_variant_header, |v| {
                            v.child(
                                h_flex()
                                    .w_full()
                                    .items_center()
                                    .justify_between()
                                    .gap_2()
                                    .px_2p5()
                                    .pt_1p5()
                                    .pb_0p5()
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .text_xs()
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(muted)
                                            .child(variant_title),
                                    )
                                    .when(!variant.tags.is_empty(), |h| {
                                        h.child(
                                            h_flex().flex_none().gap_1().items_center().children(
                                                variant
                                                    .tags
                                                    .iter()
                                                    .take(2)
                                                    .map(|t| preset_tag_badge(*t, cx)),
                                            ),
                                        )
                                    }),
                            )
                        })
                        .children(ep_rows)
                        .into_any_element()
                })
                .collect();

            v_flex()
                .w_full()
                .flex_none()
                .rounded(radius)
                .border_1()
                .border_color(border)
                .bg(bg)
                .overflow_hidden()
                .child(
                    h_flex()
                        .w_full()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .px_2p5()
                        .py_1p5()
                        .bg(group_box)
                        .border_b_1()
                        .border_color(row_border)
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(fg)
                                .child(provider.name),
                        )
                        .child(
                            div()
                                .flex_none()
                                .px_1p5()
                                .py(px(1.))
                                .rounded(px(4.))
                                .border_1()
                                .border_color(border)
                                .bg(secondary)
                                .text_xs()
                                .font_family(mono.clone())
                                .text_color(muted)
                                .child(provider.region),
                        ),
                )
                .children(variant_sections)
                .into_any_element()
        })
        .collect();

    let list_pane = v_flex()
        .id((prefix, 7300usize))
        .flex_1()
        .min_w_0()
        .h_full()
        .p_2()
        .gap_2()
        .overflow_y_scrollbar()
        .when(provider_cards.is_empty(), |v| {
            v.items_center().justify_center().child(
                div()
                    .px_4()
                    .py_8()
                    .text_xs()
                    .text_color(muted)
                    .child(tr!("dns.preset_empty")),
            )
        })
        .children(provider_cards);

    let scope_label: SharedString = if has_query {
        tr!("dns.preset_footer_search_scope", query = query)
    } else {
        preset_category_label(active_category)
    };
    let footer_summary = tr!(
        "dns.preset_footer_summary",
        scope = scope_label,
        providers = total_providers.to_string(),
        endpoints = total_endpoints.to_string(),
        selected = selected_count.to_string()
    );

    v_flex()
        .id((prefix, 7400usize))
        .w(px(panel_width))
        .h(px(panel_height))
        .overflow_hidden()
        // Top bar: Search input + Protocol filter pills
        .child(
            v_flex()
                .w_full()
                .flex_none()
                .p_2p5()
                .gap_2()
                .bg(group_box)
                .border_b_1()
                .border_color(border)
                .child(
                    Input::new(&search_input)
                        .small()
                        .cleanable(true)
                        .prefix(Icon::new(IconName::Search).size_3p5().text_color(muted))
                        .aria_label(tr!("dns.preset_search_aria")),
                )
                .child(proto_pills),
        )
        // Split body: Left category rail + Right provider list
        .child(
            h_flex()
                .w_full()
                .flex_1()
                .min_h_0()
                .child(cat_rail)
                .child(list_pane),
        )
        // Footer bar
        .child(
            h_flex()
                .w_full()
                .flex_none()
                .items_center()
                .justify_between()
                .gap_2()
                .px_3()
                .py_1p5()
                .bg(group_box)
                .border_t_1()
                .border_color(border)
                .text_xs()
                .text_color(muted)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .font_family(mono)
                        .child(footer_summary),
                )
                .child(div().flex_none().child(tr!("dns.preset_footer_hint"))),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use gpui_kit::TestAppContext;
    use gpui_kit::component::ThemeMode;

    use super::*;
    use crate::state::settings;

    #[gpui_kit::test]
    fn dns_preset_popover_toggles_filters_and_renders_both_themes(cx: &mut TestAppContext) {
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
                "test-dns-presets",
                initial,
                false,
                |cx| settings::current(cx).request.dns.clone(),
                |next, cx| settings::update(cx, |s| s.request.dns = next),
                window,
                cx,
            )
        });

        // Default category is Popular and protocol filter is All.
        vcx.read(|app| {
            let ed = editor.read(app);
            assert_eq!(ed.preset_category, DnsPresetFilterCategory::Popular);
            assert_eq!(ed.preset_proto_filter, DnsPresetProtocolFilter::All);
        });

        // Toggle a preset on, then toggle a second preset on (multi-select), then toggle first off.
        vcx.update(|window, cx| {
            editor.update(cx, |ed, cx| {
                ed.toggle_preset("https://dns.alidns.com/dns-query", "223.5.5.5", window, cx);
                ed.toggle_preset("quic://dns.adguard-dns.com", "94.140.14.14", window, cx);
            });
        });
        vcx.read(|app| {
            let servers = &settings::current(app).request.dns.servers;
            assert_eq!(servers.len(), 2);
            assert_eq!(servers[0].address, "https://dns.alidns.com/dns-query");
            assert_eq!(servers[0].bootstrap_ip, "223.5.5.5");
            assert_eq!(servers[1].address, "quic://dns.adguard-dns.com");
        });

        vcx.update(|window, cx| {
            editor.update(cx, |ed, cx| {
                ed.toggle_preset("https://dns.alidns.com/dns-query", "223.5.5.5", window, cx);
            });
        });
        vcx.read(|app| {
            let servers = &settings::current(app).request.dns.servers;
            assert_eq!(servers.len(), 1);
            assert_eq!(servers[0].address, "quic://dns.adguard-dns.com");
        });

        // Switching category clears active search query, and protocol filter updates cleanly.
        let search = vcx.read(|app| editor.read(app).preset_search.clone());
        vcx.update(|window, cx| {
            search.update(cx, |s, cx| s.insert("quad101", window, cx));
            editor.update(cx, |ed, cx| {
                ed.set_preset_proto_filter(DnsPresetProtocolFilter::Doq, cx);
                ed.set_preset_category(DnsPresetFilterCategory::China, window, cx);
            });
        });
        vcx.read(|app| {
            let ed = editor.read(app);
            assert_eq!(ed.preset_category, DnsPresetFilterCategory::China);
            assert_eq!(ed.preset_proto_filter, DnsPresetProtocolFilter::Doq);
            assert!(ed.preset_search.read(app).value().is_empty());
        });

        // Render the categorized preset popover panel in both Dark and Light themes.
        let popover = vcx.update(|_, cx| cx.new(|cx| PopoverState::new(true, cx)));
        for mode in [ThemeMode::Dark, ThemeMode::Light] {
            vcx.update(|window, cx| {
                gpui_kit::component::Theme::change(mode, Some(window), cx);
                let _panel = render_preset_popover_panel(
                    editor.downgrade(),
                    popover.downgrade(),
                    window,
                    cx,
                );
            });
        }

        rust_i18n::set_locale(&previous);
    }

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
