//! The request kind menu on the left of the URL bar: HTTP methods, realtime connections
//! (WebSocket, SSE preset) and AI protocols (MCP) in one grouped menu. Picking an entry only
//! switches what the current tab offers; it never creates a tab.

use getcat_core::model::{Method, RequestBadge, RequestKind};
use gpui_kit::component::{
    ActiveTheme, Icon, Sizable as _,
    button::{Button, ButtonVariants},
    h_flex,
    menu::{DropdownMenu as _, PopupMenu, PopupMenuItem},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::assets::{ICON_KIND_MCP, ICON_KIND_SSE, ICON_KIND_WS};
use crate::i18n::tr;
use crate::state::request_tab::RequestTab;
use crate::ui::{badge_chip_bg, badge_color};

/// One entry of the kind menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KindPick {
    Method(Method),
    WebSocket,
    /// A GET asking for `text/event-stream`; stays an HTTP request.
    Sse,
    Mcp,
}

impl RequestTab {
    pub fn apply_kind_pick(&mut self, pick: KindPick, window: &mut Window, cx: &mut Context<Self>) {
        match pick {
            KindPick::Method(m) => self.set_method(m, cx),
            KindPick::WebSocket => self.set_kind(RequestKind::WebSocket, window, cx),
            KindPick::Sse => self.apply_sse_preset(window, cx),
            KindPick::Mcp => self.set_kind(RequestKind::Mcp, window, cx),
        }
    }

    /// The kind button: the left segment of the URL capsule, full height, on a muted (or, for
    /// WS / MCP, tinted) background so it reads as part of the input rather than a floating
    /// button.
    pub fn render_kind_button(&self, cx: &mut Context<Self>) -> AnyElement {
        let badge = self.badge(cx);
        let color = badge_color(badge, cx);
        let bg = badge_chip_bg(badge, cx).unwrap_or(cx.theme().muted);
        let radius = cx.theme().radius_lg;
        let mono = cx.theme().mono_font_family.clone();
        let current = (self.kind, self.method);
        let tab = cx.entity().downgrade();
        div()
            .flex_none()
            .h_full()
            .bg(bg)
            .rounded_l(radius)
            .border_r_1()
            .border_color(cx.theme().border)
            .child(
                Button::new("kind-select")
                    .ghost()
                    // The popover wraps the trigger in its own box, so a percentage height
                    // would collapse; the capsule is h_10 (40px) minus its 1px borders.
                    .h(px(CAPSULE_INNER_HEIGHT))
                    .px_3()
                    .rounded_none()
                    .rounded_l(radius)
                    .dropdown_caret(true)
                    .text_color(color)
                    .font_family(mono)
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .label(badge.label())
                    .accessibility_label(tr!("url_bar.kind_aria", kind = badge.label()))
                    .dropdown_menu(move |menu, _, cx| build_menu(menu, tab.clone(), current, cx)),
            )
            .into_any_element()
    }
}

/// Inner height of the URL capsule (`h_10` with a 1px border top and bottom).
const CAPSULE_INNER_HEIGHT: f32 = 38.;
/// Menu width from the design board.
const MENU_WIDTH: f32 = 380.;

fn group_label(text: SharedString) -> PopupMenuItem {
    PopupMenuItem::element(move |_, cx| {
        div()
            .pt_1()
            .text_xs()
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(cx.theme().muted_foreground)
            .child(text.clone())
    })
    .disabled(true)
}

fn build_menu(
    menu: PopupMenu,
    tab: WeakEntity<RequestTab>,
    (kind, method): (RequestKind, Method),
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    let menu_handle = cx.entity().downgrade();
    // Applies a pick to the tab and hands focus back to the URL so ⌘⏎ reaches the tab again.
    let apply = {
        let tab = tab.clone();
        move |p: KindPick, window: &mut Window, cx: &mut App| {
            if let Some(tab) = tab.upgrade() {
                tab.update(cx, |t, cx| {
                    t.apply_kind_pick(p, window, cx);
                    t.focus_url(window, cx);
                });
            }
        }
    };
    let pick = {
        let apply = apply.clone();
        move |p: KindPick| {
            let apply = apply.clone();
            move |_: &ClickEvent, window: &mut Window, cx: &mut App| apply(p, window, cx)
        }
    };

    // HTTP methods as a 4-column grid of chips. The row itself is inert; each chip picks its
    // method and closes the menu.
    let grid = PopupMenuItem::element(move |_, cx| {
        let theme = cx.theme();
        let radius = theme.radius;
        let hover = theme.tokens.accent;
        let mono = theme.mono_font_family.clone();
        div().w_full().pb_1().grid().grid_cols(4).gap_1().children(
            Method::ALL.into_iter().enumerate().map(|(ix, m)| {
                let badge = RequestBadge::Method(m);
                let color = badge_color(badge, cx);
                let checked = kind == RequestKind::Http && method == m;
                let apply = apply.clone();
                let menu_handle = menu_handle.clone();
                let label: SharedString = if checked {
                    format!("{} ✓", m.as_str()).into()
                } else {
                    m.as_str().into()
                };
                div()
                    .id(("kind-method", ix))
                    .py_1p5()
                    .flex()
                    .justify_center()
                    .rounded(radius)
                    .cursor_pointer()
                    .font_family(mono.clone())
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(color)
                    .when(checked, |d| d.bg(color.opacity(0.14)))
                    .when(!checked, |d| d.hover(|s| s.bg(hover)))
                    .aria_label(m.as_str())
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(move |_, window, cx| {
                        cx.stop_propagation();
                        if let Some(menu) = menu_handle.upgrade() {
                            menu.update(cx, |_, cx| cx.emit(DismissEvent));
                        }
                        apply(KindPick::Method(m), window, cx);
                    })
                    .child(label)
            }),
        )
    })
    .disabled(true);

    menu.min_w(px(MENU_WIDTH))
        .max_w(px(MENU_WIDTH))
        .item(group_label(tr!("kind_menu.group_http")))
        .item(grid)
        .separator()
        .item(group_label(tr!("kind_menu.group_realtime")))
        .item(
            rich_item(
                ICON_KIND_WS,
                RequestBadge::WebSocket,
                tr!("kind_menu.ws"),
                tr!("kind_menu.ws_desc"),
                Tag::Plain("WS".into()),
                kind == RequestKind::WebSocket,
            )
            .accessibility_label(tr!("kind_menu.ws"))
            .on_click(pick(KindPick::WebSocket)),
        )
        .item(
            rich_item(
                ICON_KIND_SSE,
                RequestBadge::Method(Method::Get),
                tr!("kind_menu.sse"),
                tr!("kind_menu.sse_desc"),
                Tag::Outline(tr!("kind_menu.sse_badge")),
                false,
            )
            .accessibility_label(tr!("kind_menu.sse"))
            .on_click(pick(KindPick::Sse)),
        )
        .separator()
        .item(group_label(tr!("kind_menu.group_ai")))
        .item(
            rich_item(
                ICON_KIND_MCP,
                RequestBadge::Mcp,
                tr!("kind_menu.mcp"),
                tr!("kind_menu.mcp_desc"),
                Tag::Filled(tr!("kind_menu.new_badge")),
                kind == RequestKind::Mcp,
            )
            .accessibility_label(tr!("kind_menu.mcp"))
            .on_click(pick(KindPick::Mcp)),
        )
        .separator()
        .item(
            PopupMenuItem::element(|_, cx| {
                div()
                    .py_1()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(tr!("kind_menu.paste_hint"))
            })
            .disabled(true),
        )
}

/// The right-hand tag of a rich row.
#[derive(Clone)]
enum Tag {
    /// Muted monospace text (the badge the request will show).
    Plain(SharedString),
    /// Outlined chip in the accent colour ("GET preset").
    Outline(SharedString),
    /// Tinted chip in the accent colour ("New").
    Filled(SharedString),
}

/// A menu row with an icon tile, a title over a description, and a tag on the right.
fn rich_item(
    icon: &'static str,
    accent: RequestBadge,
    title: SharedString,
    desc: SharedString,
    tag: Tag,
    current: bool,
) -> PopupMenuItem {
    PopupMenuItem::element(move |_, cx| {
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let mono = theme.mono_font_family.clone();
        let radius = theme.radius;
        let color = badge_color(accent, cx);
        let tag_el = match &tag {
            Tag::Plain(t) => div()
                .font_family(mono)
                .text_xs()
                .text_color(muted)
                .child(t.clone()),
            Tag::Outline(t) => div()
                .px_1p5()
                .rounded(radius)
                .border_1()
                .border_color(color.opacity(0.4))
                .font_family(mono)
                .text_xs()
                .text_color(color)
                .child(t.clone()),
            Tag::Filled(t) => div()
                .px_1p5()
                .rounded(radius)
                .bg(color.opacity(0.14))
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(color)
                .child(t.clone()),
        };
        h_flex()
            .w_full()
            .py_1()
            .gap_2p5()
            .items_center()
            .when(current, |h| {
                h.bg(theme.muted).rounded(radius).mx_neg_1().px_1()
            })
            .child(
                div()
                    .size(px(30.))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(radius)
                    .bg(color.opacity(0.14))
                    .child(Icon::empty().path(icon).small().text_color(color)),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(title.clone()),
                    )
                    .child(div().text_xs().text_color(muted).child(desc.clone())),
            )
            .child(div().flex_none().child(tag_el))
    })
}
