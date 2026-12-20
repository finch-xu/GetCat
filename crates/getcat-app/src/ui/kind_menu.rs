//! The request kind menu on the left of the URL bar: a compact horizontal Bento mega-menu
//! spanning 5 edge-to-edge rows — HTTP methods (1×7 strip), API & RPC + AI (2+1), Realtime
//! (3+2), and Network diagnostics + Easter egg (2+1).
//! Picking an entry only switches what the current tab offers; it never creates a tab.

use getcat_core::model::{Method, RequestBadge, RequestKind};
use gpui_kit::component::{
    ActiveTheme, Icon, IconName, Sizable as _,
    button::{Button, ButtonVariants},
    h_flex,
    popover::{Popover, PopoverState},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::i18n::tr;
use crate::state::request_tab::RequestTab;
use crate::ui::{badge_chip_bg, badge_color};

/// One entry of the kind menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KindPick {
    Method(Method),
    GraphQl,
    Grpc,
    WebSocket,
    /// A GET asking for `text/event-stream`; stays an HTTP request.
    Sse,
    SocketIo,
    Mqtt,
    WebRtc,
    Mcp,
    Diagnostics,
    StunTurn,
    S3,
    WebDav,
    /// Easter egg preset: `GET https://getcat.io/cat`.
    GetCat,
}

/// Visual order of all selectable entries in the kind menu:
/// row 0 (0..=6): HTTP methods GET, POST, PUT, PATCH, DELETE, HEAD, OPTIONS
/// row 1 (7..=9): API & RPC (GraphQL, gRPC) + AI (MCP)
/// row 2 (10..=12): Realtime row 1 (WebSocket, SSE, Socket.IO)
/// row 3 (13..=14): Realtime row 2 (MQTT, WebRTC)
/// row 4 (15..=17): Network (Diagnostics, STUN/TURN) + Easter egg (Get a Cat)
/// row 5 (18..=19): Files & Storage (S3, WebDAV)
const ALL_PICKS: [KindPick; 20] = [
    KindPick::Method(Method::Get),
    KindPick::Method(Method::Post),
    KindPick::Method(Method::Put),
    KindPick::Method(Method::Patch),
    KindPick::Method(Method::Delete),
    KindPick::Method(Method::Head),
    KindPick::Method(Method::Options),
    KindPick::GraphQl,
    KindPick::Grpc,
    KindPick::Mcp,
    KindPick::WebSocket,
    KindPick::Sse,
    KindPick::SocketIo,
    KindPick::Mqtt,
    KindPick::WebRtc,
    KindPick::Diagnostics,
    KindPick::StunTurn,
    KindPick::GetCat,
    KindPick::S3,
    KindPick::WebDav,
];

const MAX_PANEL_WIDTH: f32 = 780.;
const MIN_PANEL_WIDTH: f32 = 580.;
const COL_GAP: f32 = 8.;

fn panel_width_for_viewport(viewport_width: f32) -> f32 {
    (viewport_width - 44.).clamp(MIN_PANEL_WIDTH, MAX_PANEL_WIDTH)
}

/// Keyboard navigation state for an open kind menu popover.
struct KindMenuNav {
    focus_handle: FocusHandle,
    highlighted: Option<usize>,
}

impl KindMenuNav {
    fn new(cx: &mut App) -> Self {
        Self {
            focus_handle: cx.focus_handle(),
            highlighted: None,
        }
    }
}

impl RequestTab {
    pub fn apply_kind_pick(&mut self, pick: KindPick, window: &mut Window, cx: &mut Context<Self>) {
        match pick {
            KindPick::Method(m) => {
                self.set_method(m, cx);
                self.sync_url_placeholder(window, cx);
            }
            KindPick::GraphQl => self.apply_graphql_preset(window, cx),
            KindPick::Grpc => self.set_kind(RequestKind::Grpc, window, cx),
            KindPick::WebSocket => self.set_kind(RequestKind::WebSocket, window, cx),
            KindPick::Sse => self.apply_sse_preset(window, cx),
            KindPick::SocketIo => self.set_kind(RequestKind::SocketIo, window, cx),
            KindPick::Mqtt => self.set_kind(RequestKind::Mqtt, window, cx),
            KindPick::WebRtc => self.set_kind(RequestKind::WebRtc, window, cx),
            KindPick::Mcp => self.set_kind(RequestKind::Mcp, window, cx),
            KindPick::Diagnostics => self.set_kind(RequestKind::Diagnostics, window, cx),
            KindPick::StunTurn => self.set_kind(RequestKind::StunTurn, window, cx),
            KindPick::S3 => self.set_kind(RequestKind::S3, window, cx),
            KindPick::WebDav => self.set_kind(RequestKind::WebDav, window, cx),
            KindPick::GetCat => self.apply_get_cat_preset(window, cx),
        }
    }

    /// The kind button inside the URL capsule; WS and MCP get a tinted background so they read
    /// as a different kind of request.
    pub fn render_kind_button(&self, cx: &mut Context<Self>) -> AnyElement {
        KindMenuTrigger {
            tab: cx.entity().downgrade(),
            tab_id: cx.entity_id(),
            badge: self.badge(cx),
            kind: self.kind,
            method: self.method,
        }
        .into_any_element()
    }
}

#[derive(IntoElement)]
struct KindMenuTrigger {
    tab: WeakEntity<RequestTab>,
    tab_id: EntityId,
    badge: RequestBadge,
    kind: RequestKind,
    method: Method,
}

impl RenderOnce for KindMenuTrigger {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let color = badge_color(self.badge, cx);
        let chip = badge_chip_bg(self.badge, cx);
        let inner_radius = (cx.theme().radius_lg - px(1.)).max(px(0.));
        let nav_key = SharedString::from(format!("kind-menu-nav:{}", self.tab_id.as_u64()));
        let nav = window.use_keyed_state(nav_key, cx, |_, cx| KindMenuNav::new(cx));
        let focus_handle = nav.read(cx).focus_handle.clone();
        let tab = self.tab.clone();
        let current = (self.kind, self.method);

        div()
            .flex_none()
            .h_full()
            .rounded_l(inner_radius)
            .when_some(chip, |d, bg| d.bg(bg))
            .child(
                Popover::new(("kind-menu", self.tab_id.as_u64()))
                    .anchor(Anchor::TopLeft)
                    .offset(px(6.))
                    // Fill the full 40px URL capsule height so the popup anchors cleanly below it.
                    .trigger_style(StyleRefinement::default().h_full())
                    .track_focus(&focus_handle)
                    .on_open_change({
                        let nav = nav.clone();
                        move |_, _, cx| {
                            nav.update(cx, |state, cx| {
                                state.highlighted = None;
                                cx.notify();
                            });
                        }
                    })
                    .trigger(
                        Button::new("kind-select")
                            .ghost()
                            .h_full()
                            .px_3()
                            .rounded_none()
                            .rounded_l(inner_radius)
                            .dropdown_caret(true)
                            .text_color(color)
                            .font_weight(FontWeight::SEMIBOLD)
                            .label(self.badge.label())
                            .accessibility_label(tr!(
                                "url_bar.kind_aria",
                                kind = self.badge.label()
                            )),
                    )
                    .content(move |_, window, cx| {
                        let popover = cx.entity().downgrade();
                        let viewport_width = f32::from(window.viewport_size().width);
                        render_panel(
                            popover,
                            tab.clone(),
                            nav.clone(),
                            current,
                            viewport_width,
                            cx,
                        )
                    }),
            )
    }
}

fn current_index(kind: RequestKind, method: Method) -> usize {
    match kind {
        RequestKind::Http => Method::ALL.iter().position(|&m| m == method).unwrap_or(0),
        RequestKind::Grpc => 8,
        RequestKind::Mcp => 9,
        RequestKind::WebSocket => 10,
        RequestKind::SocketIo => 12,
        RequestKind::Mqtt => 13,
        RequestKind::WebRtc => 14,
        RequestKind::Diagnostics => 15,
        RequestKind::StunTurn => 16,
        RequestKind::S3 => 18,
        RequestKind::WebDav => 19,
    }
}

fn step_index(current: usize, key: &str) -> Option<usize> {
    match key {
        "down" => Some(match current {
            0 | 1 => 7,
            2..=4 => 8,
            5 | 6 => 9,
            7 => 10,
            8 => 11,
            9 => 12,
            10 | 11 => 13,
            12 => 14,
            13 => 15,
            14 => 16,
            15 => 18,
            16 | 17 => 19,
            18 => 0,
            19 => 3,
            _ => return None,
        }),
        "up" => Some(match current {
            0 | 1 => 18,
            2..=6 => 19,
            7 => 0,
            8 => 3,
            9 => 6,
            10 => 7,
            11 => 8,
            12 => 9,
            13 => 10,
            14 => 12,
            15 => 13,
            16 | 17 => 14,
            18 => 15,
            19 => 16,
            _ => return None,
        }),
        "right" => Some((current + 1) % ALL_PICKS.len()),
        "left" => Some((current + ALL_PICKS.len() - 1) % ALL_PICKS.len()),
        _ => None,
    }
}

fn apply_and_dismiss(
    pick: KindPick,
    popover: &WeakEntity<PopoverState>,
    tab: &WeakEntity<RequestTab>,
    window: &mut Window,
    cx: &mut App,
) {
    // Dismiss before focusing the URL input so PopoverState's focus restoration on close
    // does not steal focus back from the URL bar.
    if let Some(p) = popover.upgrade() {
        p.update(cx, |s, cx| s.dismiss(window, cx));
    }
    if let Some(tab) = tab.upgrade() {
        tab.update(cx, |t, cx| {
            t.apply_kind_pick(pick, window, cx);
            // Hand focus back to the URL bar so ⌘⏎ reaches the tab immediately.
            t.focus_url(window, cx);
        });
    }
}

#[cfg(test)]
pub(crate) fn render_panel_for_test(
    tab: WeakEntity<RequestTab>,
    current: (RequestKind, Method),
    viewport_width: f32,
    cx: &mut App,
) -> AnyElement {
    let nav = cx.new(|cx| KindMenuNav::new(cx));
    let popover = cx.new(|cx| PopoverState::new(false, cx));
    render_panel(popover.downgrade(), tab, nav, current, viewport_width, cx)
}

fn render_panel(
    popover: WeakEntity<PopoverState>,
    tab: WeakEntity<RequestTab>,
    nav: Entity<KindMenuNav>,
    (kind, method): (RequestKind, Method),
    viewport_width: f32,
    cx: &App,
) -> AnyElement {
    let active_idx = current_index(kind, method);
    let highlighted = nav.read(cx).highlighted;
    let focus_handle = nav.read(cx).focus_handle.clone();
    let is_dark = cx.theme().is_dark();

    let target_width = panel_width_for_viewport(viewport_width);
    let col_w = ((target_width - COL_GAP * 2.) / 3.).floor();
    let span2_w = col_w * 2. + COL_GAP;
    let panel_width = col_w * 3. + COL_GAP * 2.;

    let inactive_bg = cx.theme().muted.opacity(if is_dark { 0.35 } else { 0.45 });
    let inactive_border = cx.theme().border.opacity(if is_dark { 0.65 } else { 0.75 });
    let hover_bg = cx.theme().list_hover;
    let hover_border = cx.theme().border;
    let ring = cx.theme().ring;

    let method_cell = |idx: usize, m: Method| {
        let active = kind == RequestKind::Http && method == m;
        let kb_focused = highlighted == Some(idx);
        let color = badge_color(RequestBadge::Method(m), cx);
        let active_bg = color.opacity(if is_dark { 0.20 } else { 0.12 });
        let active_border = color.opacity(if is_dark { 0.45 } else { 0.35 });

        let (bg, border) = match (active, kb_focused) {
            (true, true) => (active_bg, ring),
            (true, false) => (active_bg, active_border),
            (false, true) => (hover_bg, ring),
            (false, false) => (inactive_bg, inactive_border),
        };

        let popover = popover.clone();
        let tab = tab.clone();
        div()
            .id(("kind-method", idx))
            .flex_1()
            .min_w_0()
            .h(rems(28. / 16.))
            .flex()
            .items_center()
            .justify_center()
            .rounded(cx.theme().radius)
            .border_1()
            .border_color(border)
            .bg(bg)
            .cursor_pointer()
            .role(Role::MenuItem)
            .aria_label(m.as_str())
            .when(!active && !kb_focused, |d| {
                d.hover(|s| s.bg(hover_bg).border_color(hover_border))
            })
            .on_click(move |_, window, cx| {
                apply_and_dismiss(KindPick::Method(m), &popover, &tab, window, cx);
            })
            .child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(color)
                    .child(m.as_str()),
            )
    };

    let gql_color = badge_color(RequestBadge::Method(Method::Post), cx);
    let grpc_color = badge_color(RequestBadge::Grpc, cx);
    let ws_color = badge_color(RequestBadge::WebSocket, cx);
    let sse_color = badge_color(RequestBadge::Method(Method::Get), cx);
    let sio_color = badge_color(RequestBadge::SocketIo, cx);
    let mqtt_color = badge_color(RequestBadge::Mqtt, cx);
    let rtc_color = badge_color(RequestBadge::WebRtc, cx);
    let mcp_color = badge_color(RequestBadge::Mcp, cx);
    let diag_color = badge_color(RequestBadge::Diagnostics, cx);
    let stun_color = badge_color(RequestBadge::StunTurn, cx);
    let s3_color = badge_color(RequestBadge::S3, cx);
    let dav_color = badge_color(RequestBadge::WebDav, cx);
    let cat_color = badge_color(RequestBadge::Method(Method::Post), cx);

    let key_nav = nav.clone();
    let key_popover = popover.clone();
    let key_tab = tab.clone();

    let http_band = v_flex()
        .w_full()
        .gap_1p5()
        .child(section_header(tr!("kind_menu.group_http"), cx))
        .child(
            h_flex()
                .w_full()
                .gap_1p5()
                .children((0..7).map(|idx| method_cell(idx, Method::ALL[idx]))),
        );

    let api_ai_band = h_flex()
        .w_full()
        .items_stretch()
        .gap(px(COL_GAP))
        .child(
            v_flex()
                .w(px(span2_w))
                .gap_1p5()
                .child(section_header(tr!("kind_menu.group_api_rpc"), cx))
                .child(
                    h_flex()
                        .w_full()
                        .flex_1()
                        .items_stretch()
                        .gap(px(COL_GAP))
                        .child(protocol_card(
                            ProtocolCard {
                                idx: 7,
                                id: "kind-graphql",
                                pick: KindPick::GraphQl,
                                chip_label: "GQL",
                                title: tr!("kind_menu.graphql"),
                                desc: tr!("kind_menu.graphql_desc"),
                                tag: Some(PillTag::Neutral(tr!("kind_menu.graphql_badge"))),
                                accent: gql_color,
                                active: false,
                                highlighted,
                                popover: popover.clone(),
                                tab: tab.clone(),
                            },
                            cx,
                        ))
                        .child(protocol_card(
                            ProtocolCard {
                                idx: 8,
                                id: "kind-grpc",
                                pick: KindPick::Grpc,
                                chip_label: "gRPC",
                                title: tr!("kind_menu.grpc"),
                                desc: tr!("kind_menu.grpc_desc"),
                                tag: Some(PillTag::Tinted(tr!("kind_menu.new_badge"), grpc_color)),
                                accent: grpc_color,
                                active: kind == RequestKind::Grpc,
                                highlighted,
                                popover: popover.clone(),
                                tab: tab.clone(),
                            },
                            cx,
                        )),
                ),
        )
        .child(
            v_flex()
                .w(px(col_w))
                .gap_1p5()
                .child(section_header(tr!("kind_menu.group_ai"), cx))
                .child(
                    h_flex()
                        .w_full()
                        .flex_1()
                        .items_stretch()
                        .child(protocol_card(
                            ProtocolCard {
                                idx: 9,
                                id: "kind-mcp",
                                pick: KindPick::Mcp,
                                chip_label: "MCP",
                                title: tr!("kind_menu.mcp"),
                                desc: tr!("kind_menu.mcp_desc"),
                                tag: None,
                                accent: mcp_color,
                                active: kind == RequestKind::Mcp,
                                highlighted,
                                popover: popover.clone(),
                                tab: tab.clone(),
                            },
                            cx,
                        )),
                ),
        );

    let realtime_band = v_flex()
        .w_full()
        .gap_1p5()
        .child(section_header(tr!("kind_menu.group_realtime"), cx))
        .child(
            v_flex()
                .w_full()
                .gap(px(COL_GAP))
                .child(
                    h_flex()
                        .w_full()
                        .items_stretch()
                        .gap(px(COL_GAP))
                        .child(protocol_card(
                            ProtocolCard {
                                idx: 10,
                                id: "kind-ws",
                                pick: KindPick::WebSocket,
                                chip_label: "WS",
                                title: tr!("kind_menu.ws"),
                                desc: tr!("kind_menu.ws_desc"),
                                tag: None,
                                accent: ws_color,
                                active: kind == RequestKind::WebSocket,
                                highlighted,
                                popover: popover.clone(),
                                tab: tab.clone(),
                            },
                            cx,
                        ))
                        .child(protocol_card(
                            ProtocolCard {
                                idx: 11,
                                id: "kind-sse",
                                pick: KindPick::Sse,
                                chip_label: "SSE",
                                title: tr!("kind_menu.sse"),
                                desc: tr!("kind_menu.sse_desc"),
                                tag: Some(PillTag::Neutral(tr!("kind_menu.sse_badge"))),
                                accent: sse_color,
                                active: false,
                                highlighted,
                                popover: popover.clone(),
                                tab: tab.clone(),
                            },
                            cx,
                        ))
                        .child(protocol_card(
                            ProtocolCard {
                                idx: 12,
                                id: "kind-socketio",
                                pick: KindPick::SocketIo,
                                chip_label: "SIO",
                                title: tr!("kind_menu.socketio"),
                                desc: tr!("kind_menu.socketio_desc"),
                                tag: Some(PillTag::Tinted(tr!("kind_menu.new_badge"), sio_color)),
                                accent: sio_color,
                                active: kind == RequestKind::SocketIo,
                                highlighted,
                                popover: popover.clone(),
                                tab: tab.clone(),
                            },
                            cx,
                        )),
                )
                .child(
                    h_flex()
                        .w_full()
                        .items_stretch()
                        .gap(px(COL_GAP))
                        .child(protocol_card(
                            ProtocolCard {
                                idx: 13,
                                id: "kind-mqtt",
                                pick: KindPick::Mqtt,
                                chip_label: "MQTT",
                                title: tr!("kind_menu.mqtt"),
                                desc: tr!("kind_menu.mqtt_desc"),
                                tag: Some(PillTag::Tinted(tr!("kind_menu.new_badge"), mqtt_color)),
                                accent: mqtt_color,
                                active: kind == RequestKind::Mqtt,
                                highlighted,
                                popover: popover.clone(),
                                tab: tab.clone(),
                            },
                            cx,
                        ))
                        .child(protocol_card(
                            ProtocolCard {
                                idx: 14,
                                id: "kind-webrtc",
                                pick: KindPick::WebRtc,
                                chip_label: "RTC",
                                title: tr!("kind_menu.webrtc"),
                                desc: tr!("kind_menu.webrtc_desc"),
                                tag: Some(PillTag::Tinted(tr!("kind_menu.new_badge"), rtc_color)),
                                accent: rtc_color,
                                active: kind == RequestKind::WebRtc,
                                highlighted,
                                popover: popover.clone(),
                                tab: tab.clone(),
                            },
                            cx,
                        )),
                ),
        );

    let network_egg_band = h_flex()
        .w_full()
        .items_stretch()
        .gap(px(COL_GAP))
        .child(
            v_flex()
                .w(px(span2_w))
                .gap_1p5()
                .child(section_header(tr!("kind_menu.group_network"), cx))
                .child(
                    h_flex()
                        .w_full()
                        .flex_1()
                        .items_stretch()
                        .gap(px(COL_GAP))
                        .child(protocol_card(
                            ProtocolCard {
                                idx: 15,
                                id: "kind-diag",
                                pick: KindPick::Diagnostics,
                                chip_label: "DIAG",
                                title: tr!("kind_menu.diag"),
                                desc: tr!("kind_menu.diag_desc"),
                                tag: None,
                                accent: diag_color,
                                active: kind == RequestKind::Diagnostics,
                                highlighted,
                                popover: popover.clone(),
                                tab: tab.clone(),
                            },
                            cx,
                        ))
                        .child(protocol_card(
                            ProtocolCard {
                                idx: 16,
                                id: "kind-stun-turn",
                                pick: KindPick::StunTurn,
                                chip_label: "STUN",
                                title: tr!("kind_menu.stun_turn"),
                                desc: tr!("kind_menu.stun_turn_desc"),
                                tag: Some(PillTag::Tinted(tr!("kind_menu.new_badge"), stun_color)),
                                accent: stun_color,
                                active: kind == RequestKind::StunTurn,
                                highlighted,
                                popover: popover.clone(),
                                tab: tab.clone(),
                            },
                            cx,
                        )),
                ),
        )
        .child(
            v_flex()
                .w(px(col_w))
                .gap_1p5()
                .child(section_header(tr!("kind_menu.get_cat_badge"), cx))
                .child(
                    h_flex()
                        .w_full()
                        .flex_1()
                        .items_stretch()
                        .child(protocol_card(
                            ProtocolCard {
                                idx: 17,
                                id: "kind-get-cat",
                                pick: KindPick::GetCat,
                                chip_label: "CAT",
                                title: tr!("kind_menu.get_cat"),
                                desc: tr!("kind_menu.get_cat_desc"),
                                // Header already displays the Easter egg label above this card.
                                tag: None,
                                accent: cat_color,
                                active: false,
                                highlighted,
                                popover: popover.clone(),
                                tab: tab.clone(),
                            },
                            cx,
                        )),
                ),
        );

    let storage_band = v_flex()
        .w_full()
        .gap_1p5()
        .child(section_header(tr!("kind_menu.group_storage"), cx))
        .child(
            h_flex()
                .w_full()
                .items_stretch()
                .gap(px(COL_GAP))
                .child(protocol_card(
                    ProtocolCard {
                        idx: 18,
                        id: "kind-s3",
                        pick: KindPick::S3,
                        chip_label: "S3",
                        title: tr!("kind_menu.s3"),
                        desc: tr!("kind_menu.s3_desc"),
                        tag: Some(PillTag::Tinted(tr!("kind_menu.new_badge"), s3_color)),
                        accent: s3_color,
                        active: kind == RequestKind::S3,
                        highlighted,
                        popover: popover.clone(),
                        tab: tab.clone(),
                    },
                    cx,
                ))
                .child(protocol_card(
                    ProtocolCard {
                        idx: 19,
                        id: "kind-webdav",
                        pick: KindPick::WebDav,
                        chip_label: "DAV",
                        title: tr!("kind_menu.webdav"),
                        desc: tr!("kind_menu.webdav_desc"),
                        tag: Some(PillTag::Tinted(tr!("kind_menu.new_badge"), dav_color)),
                        accent: dav_color,
                        active: kind == RequestKind::WebDav,
                        highlighted,
                        popover,
                        tab,
                    },
                    cx,
                )),
        );

    v_flex()
        .id("kind-menu-panel")
        .role(Role::Menu)
        .w(px(panel_width))
        .gap_2p5()
        .track_focus(&focus_handle)
        .on_key_down(move |ev: &KeyDownEvent, window, cx| {
            let m = &ev.keystroke.modifiers;
            if m.control || m.alt || m.platform {
                return;
            }
            let key = ev.keystroke.key.as_str();
            if let Some(next) = step_index(key_nav.read(cx).highlighted.unwrap_or(active_idx), key)
            {
                key_nav.update(cx, |state, cx| {
                    state.highlighted = Some(next);
                    cx.notify();
                });
                cx.stop_propagation();
            } else if matches!(key, "enter" | "space") {
                let target = key_nav.read(cx).highlighted.unwrap_or(active_idx);
                if let Some(&pick) = ALL_PICKS.get(target) {
                    apply_and_dismiss(pick, &key_popover, &key_tab, window, cx);
                }
                cx.stop_propagation();
            }
        })
        .child(http_band)
        .child(api_ai_band)
        .child(realtime_band)
        .child(network_egg_band)
        .child(storage_band)
        .into_any_element()
}

fn section_header(label: SharedString, cx: &App) -> Div {
    div()
        .text_size(rems(11. / 16.))
        .font_weight(FontWeight::MEDIUM)
        .text_color(cx.theme().muted_foreground)
        .child(label)
}

enum PillTag {
    Neutral(SharedString),
    Tinted(SharedString, Hsla),
}

struct ProtocolCard {
    idx: usize,
    id: &'static str,
    pick: KindPick,
    chip_label: &'static str,
    title: SharedString,
    desc: SharedString,
    tag: Option<PillTag>,
    accent: Hsla,
    active: bool,
    highlighted: Option<usize>,
    popover: WeakEntity<PopoverState>,
    tab: WeakEntity<RequestTab>,
}

fn render_chip(label: &'static str, accent: Hsla, is_dark: bool) -> Div {
    let chip_bg = accent.opacity(if is_dark { 0.20 } else { 0.12 });
    div()
        .min_w(rems(36. / 16.))
        .px(px(6.))
        .h(rems(20. / 16.))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(5.))
        .bg(chip_bg)
        .text_size(rems(10.5 / 16.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(accent)
        .child(label)
}

fn render_pill_tag(tag: PillTag, cx: &App) -> Div {
    let is_dark = cx.theme().is_dark();
    let muted_bg = cx.theme().muted;
    let muted_fg = cx.theme().muted_foreground;
    let border_subtle = cx.theme().border;

    match tag {
        PillTag::Neutral(text) => div()
            .flex_none()
            .whitespace_nowrap()
            .px(px(6.))
            .py(px(1.))
            .rounded_full()
            .bg(muted_bg)
            .border_1()
            .border_color(border_subtle)
            .text_size(rems(10.5 / 16.))
            .font_weight(FontWeight::MEDIUM)
            .text_color(muted_fg)
            .child(text),
        PillTag::Tinted(text, color) => div()
            .flex_none()
            .whitespace_nowrap()
            .px(px(6.))
            .py(px(1.))
            .rounded_full()
            .bg(color.opacity(if is_dark { 0.22 } else { 0.14 }))
            .text_size(rems(10.5 / 16.))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(color)
            .child(text),
    }
}

fn protocol_card(card: ProtocolCard, cx: &App) -> Stateful<Div> {
    let is_dark = cx.theme().is_dark();
    let muted_fg = cx.theme().muted_foreground;
    let fg = cx.theme().foreground;
    let hover_bg = cx.theme().list_hover;
    let hover_border = cx.theme().border;
    let ring = cx.theme().ring;
    let inactive_bg = cx.theme().muted.opacity(if is_dark { 0.35 } else { 0.45 });
    let inactive_border = cx.theme().border.opacity(if is_dark { 0.65 } else { 0.75 });
    let active_bg = card.accent.opacity(if is_dark { 0.18 } else { 0.10 });
    let active_border = card.accent.opacity(if is_dark { 0.45 } else { 0.35 });
    let kb_focused = card.highlighted == Some(card.idx);

    let (bg, border) = match (card.active, kb_focused) {
        (true, true) => (active_bg, ring),
        (true, false) => (active_bg, active_border),
        (false, true) => (hover_bg, ring),
        (false, false) => (inactive_bg, inactive_border),
    };

    let popover = card.popover;
    let tab = card.tab;
    let pick = card.pick;
    let accent = card.accent;
    let active = card.active;
    let tag_el = card.tag.map(|tag| render_pill_tag(tag, cx));

    v_flex()
        .id(card.id)
        .flex_1()
        .min_w_0()
        .gap_1()
        .px_2p5()
        .py_2()
        .rounded(cx.theme().radius)
        .border_1()
        .border_color(border)
        .bg(bg)
        .cursor_pointer()
        .role(Role::MenuItem)
        .aria_label(card.title.clone())
        .when(!active && !kb_focused, |d| {
            d.hover(|s| s.bg(hover_bg).border_color(hover_border))
        })
        .on_click(move |_, window, cx| {
            apply_and_dismiss(pick, &popover, &tab, window, cx);
        })
        .child(
            h_flex()
                .w_full()
                .items_center()
                .gap_1p5()
                .child(render_chip(card.chip_label, accent, is_dark))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(rems(12.5 / 16.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(fg)
                        .child(card.title),
                )
                .children(tag_el)
                .when(active, |h| {
                    h.child(
                        div()
                            .flex_none()
                            .child(Icon::new(IconName::Check).xsmall().text_color(accent)),
                    )
                }),
        )
        .child(
            div()
                .w_full()
                .text_size(rems(11.5 / 16.))
                .text_color(muted_fg)
                .line_height(relative(1.35))
                .child(card.desc),
        )
}

#[cfg(test)]
mod tests {
    use super::{
        ALL_PICKS, KindPick, MAX_PANEL_WIDTH, MIN_PANEL_WIDTH, Method, RequestKind, current_index,
        panel_width_for_viewport, step_index,
    };

    #[test]
    fn current_index_maps_kinds_and_methods() {
        for (i, &m) in Method::ALL.iter().enumerate() {
            let idx = current_index(RequestKind::Http, m);
            assert_eq!(idx, i);
            assert_eq!(ALL_PICKS[idx], KindPick::Method(m));
        }
        let expected = [
            (RequestKind::Grpc, 8, KindPick::Grpc),
            (RequestKind::Mcp, 9, KindPick::Mcp),
            (RequestKind::WebSocket, 10, KindPick::WebSocket),
            (RequestKind::SocketIo, 12, KindPick::SocketIo),
            (RequestKind::Mqtt, 13, KindPick::Mqtt),
            (RequestKind::WebRtc, 14, KindPick::WebRtc),
            (RequestKind::Diagnostics, 15, KindPick::Diagnostics),
            (RequestKind::StunTurn, 16, KindPick::StunTurn),
            (RequestKind::S3, 18, KindPick::S3),
            (RequestKind::WebDav, 19, KindPick::WebDav),
        ];
        for (kind, expected_idx, expected_pick) in expected {
            let idx = current_index(kind, Method::Get);
            assert_eq!(idx, expected_idx);
            assert_eq!(ALL_PICKS[idx], expected_pick);
        }
    }

    #[test]
    fn panel_width_clamps_to_viewport() {
        assert_eq!(panel_width_for_viewport(600.), MIN_PANEL_WIDTH);
        assert_eq!(panel_width_for_viewport(800.), 756.);
        assert_eq!(panel_width_for_viewport(1280.), MAX_PANEL_WIDTH);
    }

    #[test]
    fn step_index_navigates_grid_rows_and_protocols() {
        // Row 0 (HTTP 1x7) -> Row 1 (GraphQL, gRPC, MCP)
        assert_eq!(step_index(0, "down"), Some(7));
        assert_eq!(step_index(1, "down"), Some(7));
        assert_eq!(step_index(2, "down"), Some(8));
        assert_eq!(step_index(3, "down"), Some(8));
        assert_eq!(step_index(4, "down"), Some(8));
        assert_eq!(step_index(5, "down"), Some(9));
        assert_eq!(step_index(6, "down"), Some(9));

        // Row 1 -> Row 2 (WS, SSE, Socket.IO)
        assert_eq!(step_index(7, "down"), Some(10));
        assert_eq!(step_index(8, "down"), Some(11));
        assert_eq!(step_index(9, "down"), Some(12));

        // Row 2 -> Row 3 (MQTT, WebRTC)
        assert_eq!(step_index(10, "down"), Some(13));
        assert_eq!(step_index(11, "down"), Some(13));
        assert_eq!(step_index(12, "down"), Some(14));

        // Row 3 -> Row 4 (Diag, STUN/TURN)
        assert_eq!(step_index(13, "down"), Some(15));
        assert_eq!(step_index(14, "down"), Some(16));

        // Row 4 -> Row 5 (Files & Storage: S3, WebDAV)
        assert_eq!(step_index(15, "down"), Some(18));
        assert_eq!(step_index(16, "down"), Some(19));
        assert_eq!(step_index(17, "down"), Some(19));

        // Row 5 -> Row 0 wrap
        assert_eq!(step_index(18, "down"), Some(0));
        assert_eq!(step_index(19, "down"), Some(3));

        // Upward navigation: Row 0 -> Row 5 wrap
        assert_eq!(step_index(0, "up"), Some(18));
        assert_eq!(step_index(1, "up"), Some(18));
        assert_eq!(step_index(2, "up"), Some(19));
        assert_eq!(step_index(3, "up"), Some(19));
        assert_eq!(step_index(4, "up"), Some(19));
        assert_eq!(step_index(5, "up"), Some(19));
        assert_eq!(step_index(6, "up"), Some(19));

        // Row 1 -> Row 0
        assert_eq!(step_index(7, "up"), Some(0));
        assert_eq!(step_index(8, "up"), Some(3));
        assert_eq!(step_index(9, "up"), Some(6));

        // Row 2 -> Row 1
        assert_eq!(step_index(10, "up"), Some(7));
        assert_eq!(step_index(11, "up"), Some(8));
        assert_eq!(step_index(12, "up"), Some(9));

        // Row 3 -> Row 2
        assert_eq!(step_index(13, "up"), Some(10));
        assert_eq!(step_index(14, "up"), Some(12));

        // Row 4 -> Row 3
        assert_eq!(step_index(15, "up"), Some(13));
        assert_eq!(step_index(16, "up"), Some(14));
        assert_eq!(step_index(17, "up"), Some(14));

        // Row 5 -> Row 4
        assert_eq!(step_index(18, "up"), Some(15));
        assert_eq!(step_index(19, "up"), Some(16));

        // Left / right wrap across all 20 entries
        assert_eq!(step_index(0, "left"), Some(19));
        assert_eq!(step_index(19, "right"), Some(0));
        assert_eq!(step_index(4, "right"), Some(5));
        assert_eq!(step_index(5, "left"), Some(4));

        // Unhandled key
        assert_eq!(step_index(0, "escape"), None);
    }
}
