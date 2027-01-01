//! Reusable multi-protocol DNS configuration editor shared by global Settings and per-request
//! Request Settings.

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
use crate::state::settings;
use crate::ui::format_duration;

#[derive(Debug, Clone)]
enum DnsTestState {
    Idle,
    Running,
    Done(Result<DnsDetails, String>),
}

type ReadDnsFn = Rc<dyn Fn(&App) -> DnsSettings>;
type ChangeDnsFn = Rc<dyn Fn(DnsSettings, &mut App)>;

/// Interactive editor for [`DnsSettings`] (server list with presets, failover/race strategy,
/// IP family, timeout, cache toggle, and live connectivity test).
pub(crate) struct DnsConfigEditor {
    id_prefix: &'static str,
    address: Entity<InputState>,
    bootstrap_ip: Entity<InputState>,
    timeout_ms: Entity<InputState>,
    test_domain: Entity<InputState>,
    error: Option<SharedString>,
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

        let address =
            cx.new(|cx| InputState::new(window, cx).placeholder(tr!("dns.address_placeholder")));
        let bootstrap_ip =
            cx.new(|cx| InputState::new(window, cx).placeholder(tr!("dns.bootstrap_placeholder")));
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
            cx.subscribe_in(&address, window, |this, _, ev: &InputEvent, window, cx| {
                if matches!(ev, InputEvent::PressEnter { .. }) {
                    this.add_from_inputs(window, cx);
                }
            }),
            cx.subscribe_in(
                &bootstrap_ip,
                window,
                |this, _, ev: &InputEvent, window, cx| {
                    if matches!(ev, InputEvent::PressEnter { .. }) {
                        this.add_from_inputs(window, cx);
                    }
                },
            ),
            cx.observe_global_in::<Locale>(window, |this, window, cx| {
                this.address.update(cx, |s, cx| {
                    s.set_placeholder(tr!("dns.address_placeholder"), window, cx)
                });
                this.bootstrap_ip.update(cx, |s, cx| {
                    s.set_placeholder(tr!("dns.bootstrap_placeholder"), window, cx)
                });
                this.test_domain.update(cx, |s, cx| {
                    s.set_placeholder(tr!("dns.test_domain_placeholder"), window, cx)
                });
            }),
        ];

        Self {
            id_prefix,
            address,
            bootstrap_ip,
            timeout_ms,
            test_domain,
            error: None,
            test_state: DnsTestState::Idle,
            _test_task: None,
            show_clear_cache,
            read_current,
            on_change,
            _subs: subs,
        }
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

    pub(crate) fn add_server_entry(
        &mut self,
        address: String,
        bootstrap_ip: String,
        cx: &mut Context<Self>,
    ) -> bool {
        let server = DnsServer::with_bootstrap(address.trim(), bootstrap_ip.trim());
        if server.address.is_empty() {
            self.error = Some(tr!(
                "dns.invalid_server",
                error = "DNS server address is empty"
            ));
            cx.notify();
            return false;
        }
        // Allow `{{var}}` placeholders through; validate literal URIs immediately.
        if !server.uses_variables()
            && let Err(err) = parse_dns_server(&server)
        {
            self.error = Some(tr!("dns.invalid_server", error = err.to_string()));
            cx.notify();
            return false;
        }
        self.error = None;
        self.mutate(cx, |s| {
            s.mode = DnsMode::Custom;
            s.servers.push(server);
        });
        true
    }

    fn add_from_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let addr = self.address.read(cx).value().to_string();
        let boot = self.bootstrap_ip.read(cx).value().to_string();
        if self.add_server_entry(addr, boot, cx) {
            self.address.update(cx, |s, cx| s.set_value("", window, cx));
            self.bootstrap_ip
                .update(cx, |s, cx| s.set_value("", window, cx));
        }
    }

    fn add_preset(&mut self, address: &str, bootstrap_ip: &str, cx: &mut Context<Self>) {
        self.error = None;
        let server = DnsServer::with_bootstrap(address, bootstrap_ip);
        self.mutate(cx, |s| {
            s.mode = DnsMode::Custom;
            if !s
                .servers
                .iter()
                .any(|existing| existing.address.eq_ignore_ascii_case(&server.address))
            {
                s.servers.push(server);
            }
        });
    }

    fn toggle_server(&mut self, index: usize, enabled: bool, cx: &mut Context<Self>) {
        self.mutate(cx, |s| {
            if let Some(srv) = s.servers.get_mut(index) {
                srv.enabled = enabled;
            }
        });
    }

    fn move_server(&mut self, index: usize, delta: isize, cx: &mut Context<Self>) {
        self.mutate(cx, |s| {
            let target = index as isize + delta;
            if target >= 0 && (target as usize) < s.servers.len() {
                s.servers.swap(index, target as usize);
            }
        });
    }

    fn remove_server(&mut self, index: usize, cx: &mut Context<Self>) {
        self.mutate(cx, |s| {
            if index < s.servers.len() {
                s.servers.remove(index);
            }
        });
    }

    fn run_test(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut dns = self.current(cx);
        dns.mode = DnsMode::Custom;
        // Expand variables in server entries using current workspace variables so test matches send.
        if dns.uses_variables() {
            let ctx = crate::state::variables::variables(cx).context(&[]);
            let mut resolver = getcat_core::vars::Resolver::new(&ctx);
            for srv in &mut dns.servers {
                resolver.resolve_in(&mut srv.address);
                resolver.resolve_in(&mut srv.bootstrap_ip);
            }
        }
        let domain = self.test_domain.read(cx).value().trim().to_string();
        let custom_cas = settings::current(cx).request.custom_ca_certs.clone();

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
        let muted = cx.theme().muted_foreground;
        let mono = cx.theme().mono_font_family.clone();
        let border = cx.theme().border;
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

        let server_count = cfg.servers.len();
        let server_rows = cfg.servers.iter().enumerate().map(|(ix, srv)| {
            let enabled = srv.enabled;
            let addr_text = srv.address.clone();
            let boot_text = srv.bootstrap_ip.clone();
            let parsed = (!srv.uses_variables()).then(|| parse_dns_server(srv));
            let badge: SharedString = match &parsed {
                None => tr!("dns.variable_tag"),
                Some(Ok(p)) => p.protocol.label().into(),
                Some(Err(_)) => tr!("dns.invalid_tag"),
            };
            let is_invalid = matches!(parsed, Some(Err(_)));
            let is_encrypted = matches!(parsed, Some(Ok(ref p)) if p.protocol.is_encrypted());

            let tag = if is_invalid {
                Tag::danger().xsmall().child(badge)
            } else if is_encrypted {
                let success = cx.theme().success;
                Tag::custom(success, success, success)
                    .outline()
                    .xsmall()
                    .child(badge)
            } else {
                Tag::secondary().xsmall().child(badge)
            };

            h_flex()
                .id((prefix, 1000 + ix))
                .w_full()
                .gap_2()
                .items_center()
                .child(
                    Checkbox::new((prefix, 2000 + ix))
                        .small()
                        .checked(enabled)
                        .accessibility_label(tr!(
                            "dns.toggle_server_aria",
                            server = addr_text.clone()
                        ))
                        .on_click(cx.listener(move |this, val: &bool, _, cx| {
                            this.toggle_server(ix, *val, cx);
                        })),
                )
                .child(tag)
                .child(
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .gap_2()
                        .items_center()
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .font_family(mono.clone())
                                .text_xs()
                                .when(!enabled, |d| d.text_color(muted))
                                .child(addr_text.clone()),
                        )
                        .when(!boot_text.is_empty(), |h| {
                            h.child(
                                div()
                                    .flex_none()
                                    .text_xs()
                                    .text_color(muted)
                                    .child(tr!("dns.bootstrap_tag", ip = boot_text)),
                            )
                        }),
                )
                .when(server_count > 1, |h| {
                    h.child(
                        Button::new((prefix, 3000 + ix))
                            .ghost()
                            .xsmall()
                            .icon(IconName::ArrowUp)
                            .disabled(ix == 0)
                            .accessibility_label(tr!(
                                "dns.move_up_aria",
                                server = addr_text.clone()
                            ))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.move_server(ix, -1, cx);
                            })),
                    )
                    .child(
                        Button::new((prefix, 4000 + ix))
                            .ghost()
                            .xsmall()
                            .icon(IconName::ArrowDown)
                            .disabled(ix + 1 >= server_count)
                            .accessibility_label(tr!(
                                "dns.move_down_aria",
                                server = addr_text.clone()
                            ))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.move_server(ix, 1, cx);
                            })),
                    )
                })
                .child(
                    Button::new((prefix, 5000 + ix))
                        .ghost()
                        .xsmall()
                        .label(tr!("cookies.delete"))
                        .accessibility_label(tr!("dns.remove_server_aria", server = addr_text))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.remove_server(ix, cx);
                        })),
                )
        });

        let me_for_presets = cx.entity().downgrade();
        let presets_button = Button::new((prefix, 10usize))
            .outline()
            .small()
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
                    menu = menu.item(PopupMenuItem::new(label).on_click(move |_, _, cx| {
                        if let Some(me) = me.upgrade() {
                            me.update(cx, |this, cx| this.add_preset(addr, boot, cx));
                        }
                    }));
                }
                menu
            });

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
            // Server list
            .child(
                v_flex()
                    .w_full()
                    .gap_1p5()
                    .when(cfg.servers.is_empty(), |v| {
                        v.child(
                            div()
                                .text_xs()
                                .text_color(muted)
                                .child(tr!("dns.servers_empty")),
                        )
                    })
                    .children(server_rows),
            )
            // Add server row + optional bootstrap IP + presets
            .child(
                v_flex()
                    .w_full()
                    .gap_2()
                    .p_2p5()
                    .rounded(radius)
                    .border_1()
                    .border_color(border)
                    .child(
                        h_flex()
                            .w_full()
                            .gap_2()
                            .items_center()
                            .child(
                                div().flex_1().min_w_0().child(
                                    Input::new(&self.address)
                                        .small()
                                        .aria_label(tr!("dns.address_aria")),
                                ),
                            )
                            .child(
                                Button::new((prefix, 11usize))
                                    .outline()
                                    .small()
                                    .label(tr!("dns.add_server"))
                                    .accessibility_label(tr!("dns.add_server"))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.add_from_inputs(window, cx);
                                    })),
                            )
                            .child(presets_button),
                    )
                    .child(
                        h_flex()
                            .w_full()
                            .gap_2()
                            .items_center()
                            .flex_wrap()
                            .child(
                                div().w(px(200.)).flex_none().child(
                                    Input::new(&self.bootstrap_ip)
                                        .small()
                                        .aria_label(tr!("dns.bootstrap_aria")),
                                ),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_xs()
                                    .text_color(muted)
                                    .child(tr!("dns.bootstrap_hint")),
                            ),
                    )
                    .when_some(self.error.clone(), |v, error| {
                        v.child(div().text_xs().text_color(cx.theme().danger).child(error))
                    }),
            )
            // Strategy + IP family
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
