//! The request kind menu on the left of the URL bar: HTTP methods, realtime connections
//! (WebSocket, SSE preset) and AI protocols (MCP) in one grouped menu. Picking an entry only
//! switches what the current tab offers; it never creates a tab.

use getcat_core::model::{Method, RequestKind};
use gpui_kit::component::{
    ActiveTheme,
    button::{Button, ButtonVariants},
    h_flex,
    menu::{DropdownMenu as _, PopupMenu, PopupMenuItem},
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

    /// The kind button inside the URL capsule; WS and MCP get a tinted background so they read
    /// as a different kind of request.
    pub fn render_kind_button(&self, cx: &mut Context<Self>) -> AnyElement {
        let badge = self.badge(cx);
        let color = badge_color(badge, cx);
        let chip = badge_chip_bg(badge, cx);
        let current = (self.kind, self.method);
        let tab = cx.entity().downgrade();
        div()
            .flex_none()
            .h_full()
            .when_some(chip, |d, bg| d.bg(bg))
            .child(
                Button::new("kind-select")
                    .ghost()
                    .h_full()
                    .px_3()
                    .rounded_none()
                    .dropdown_caret(true)
                    .text_color(color)
                    .font_weight(FontWeight::SEMIBOLD)
                    .label(badge.label())
                    .accessibility_label(tr!("url_bar.kind_aria", kind = badge.label()))
                    .dropdown_menu(move |menu, _, cx| build_menu(menu, tab.clone(), current, cx)),
            )
            .into_any_element()
    }
}

fn build_menu(
    menu: PopupMenu,
    tab: WeakEntity<RequestTab>,
    (kind, method): (RequestKind, Method),
    cx: &App,
) -> PopupMenu {
    let pick = move |p: KindPick| {
        let tab = tab.clone();
        move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
            if let Some(tab) = tab.upgrade() {
                tab.update(cx, |t, cx| {
                    t.apply_kind_pick(p, window, cx);
                    // The popover held focus; hand it back so ⌘⏎ reaches the tab again.
                    t.focus_url(window, cx);
                });
            }
        }
    };
    let mut menu = menu
        .min_w(px(320.))
        .item(PopupMenuItem::label(tr!("kind_menu.group_http")));
    for m in Method::ALL {
        let checked = kind == RequestKind::Http && method == m;
        let color = badge_color(getcat_core::model::RequestBadge::Method(m), cx);
        menu = menu.item(
            PopupMenuItem::element(move |_, _| {
                div()
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(color)
                    .child(m.as_str())
            })
            .checked(checked)
            .accessibility_label(m.as_str())
            .on_click(pick(KindPick::Method(m))),
        );
    }
    let muted = cx.theme().muted_foreground;
    let rich = move |title: SharedString, desc: SharedString, tag: Option<SharedString>| {
        PopupMenuItem::element(move |_, _| {
            h_flex()
                .gap_3()
                .items_center()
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
                .when_some(tag.clone(), |h, tag| {
                    h.child(div().flex_none().text_xs().text_color(muted).child(tag))
                })
        })
    };
    menu = menu
        .separator()
        .item(PopupMenuItem::label(tr!("kind_menu.group_realtime")))
        .item(
            rich(tr!("kind_menu.ws"), tr!("kind_menu.ws_desc"), None)
                .checked(kind == RequestKind::WebSocket)
                .accessibility_label(tr!("kind_menu.ws"))
                .on_click(pick(KindPick::WebSocket)),
        )
        .item(
            rich(
                tr!("kind_menu.sse"),
                tr!("kind_menu.sse_desc"),
                Some(tr!("kind_menu.sse_badge")),
            )
            .accessibility_label(tr!("kind_menu.sse"))
            .on_click(pick(KindPick::Sse)),
        )
        .separator()
        .item(PopupMenuItem::label(tr!("kind_menu.group_ai")))
        .item(
            rich(
                tr!("kind_menu.mcp"),
                tr!("kind_menu.mcp_desc"),
                Some(tr!("kind_menu.new_badge")),
            )
            .checked(kind == RequestKind::Mcp)
            .accessibility_label(tr!("kind_menu.mcp"))
            .on_click(pick(KindPick::Mcp)),
        )
        .separator()
        .item(PopupMenuItem::label(tr!("kind_menu.paste_hint")));
    menu
}
