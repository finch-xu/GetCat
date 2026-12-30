//! The look of the split workspace: how the dock area frames its panes, and what each pane draws
//! around the request tab it shows.
//!
//! The dock area itself (layout tree, splitting, drag and drop, resizing, zoom) is the stock
//! `gpui_kit` one. This renderer keeps its [`DockSkin`] for the parts GetCat has no opinion on
//! (dividers, the animated drop indicator) and replaces three things:
//!
//! - the tab bar: the primary pane has none (its tabs live in the full-width strip at the top,
//!   which keeps the 1–3 row paging), every other pane draws a compact single-row strip in
//!   GetCat's capsule style;
//! - the pane chrome: a focus border once the main area is split, none while it is a single pane;
//! - the content: each pane gets its own title row (request path, rename, environment switcher).

use std::rc::Rc;
use std::sync::Arc;

use getcat_core::model::{RequestBadge, TabId};
use gpui_kit::base::ResizeHandleContext;
use gpui_kit::component::{
    ActiveTheme, Icon, IconName, Sizable, ThemeStyled,
    button::{Button, ButtonVariants},
    dock::{
        BasePanelView, DockAreaRenderer, DockContext, DockPlacement, DragPanel, DropIndicator,
        NodeId, PanelState, TabGroupContext, TabGroupRenderer,
    },
    h_flex,
    menu::ContextMenuExt as _,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, AnyView, App, AppContext, Axis, Div, Empty, Entity, FontWeight, InteractiveElement,
    IntoElement, MouseButton, ParentElement, Pixels, ScrollHandle, SharedString, Stateful,
    StatefulInteractiveElement, Styled, WeakEntity, Window, div, px, size,
};

use crate::assets::ICON_HISTORY;
use crate::i18n::tr;
use crate::state::request_tab::RequestTab;
use crate::state::workspace::Workspace;
use crate::ui::badge_color;
use crate::ui::tab_strip::{COL_GAP, TAB_WIDTH, TabDragPreview, tab_height, tab_menu};

/// Appearance of the dock area: wraps the stock [`DockSkin`] and swaps in GetCat's tab groups.
pub(crate) struct GetCatDockRenderer {
    inner: Rc<dyn DockAreaRenderer>,
    workspace: WeakEntity<Workspace>,
}

impl GetCatDockRenderer {
    pub(crate) fn new(inner: Rc<dyn DockAreaRenderer>, workspace: WeakEntity<Workspace>) -> Self {
        Self { inner, workspace }
    }
}

impl DockAreaRenderer for GetCatDockRenderer {
    fn closed_dock_extent(&self, placement: DockPlacement) -> Pixels {
        self.inner.closed_dock_extent(placement)
    }

    // The frames stay transparent: the window background and the pane cards supply the colors,
    // so a single pane looks exactly like the pre-split workspace did.
    fn frame(&self, _: &mut Window, _: &mut App) -> Stateful<Div> {
        div().id("dock-area")
    }

    fn center_frame(&self, _: &mut Window, _: &mut App) -> Stateful<Div> {
        div().id("dock-area-center")
    }

    fn split_frame(&self, node: NodeId, _: Axis, _: &mut Window, _: &mut App) -> Stateful<Div> {
        div().id(("dock-split-frame", node.as_u64()))
    }

    fn render_split_handle(
        &self,
        handle: &ResizeHandleContext,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<AnyElement> {
        self.inner.render_split_handle(handle, window, cx)
    }

    fn render_dock(
        &self,
        dock: &DockContext,
        content: AnyElement,
        window: &mut Window,
        cx: &mut App,
    ) -> AnyElement {
        self.inner.render_dock(dock, content, window, cx)
    }

    fn build_placeholder(
        &self,
        state: &PanelState,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Arc<dyn BasePanelView>> {
        self.inner.build_placeholder(state, window, cx)
    }

    fn tab_group_renderer(&self) -> Rc<dyn TabGroupRenderer> {
        Rc::new(GetCatTabGroup {
            inner: self.inner.tab_group_renderer(),
            workspace: self.workspace.clone(),
            scroll: ScrollHandle::new(),
        })
    }
}

/// One pane. Built once per tab group, so the strip's scroll position belongs to its pane.
struct GetCatTabGroup {
    inner: Rc<dyn TabGroupRenderer>,
    workspace: WeakEntity<Workspace>,
    scroll: ScrollHandle,
}

impl GetCatTabGroup {
    /// `(is the main area split, is this the primary pane, does this pane have focus)`.
    fn pane_state(&self, node: NodeId, cx: &App) -> (bool, bool, bool) {
        self.workspace
            .upgrade()
            .map(|ws| {
                let ws = ws.read(cx);
                (
                    ws.is_split(cx),
                    ws.primary_node() == node,
                    ws.focused_node() == node,
                )
            })
            .unwrap_or((false, true, true))
    }
}

impl TabGroupRenderer for GetCatTabGroup {
    fn frame(&self, group: &TabGroupContext, _: &mut Window, cx: &mut App) -> Stateful<Div> {
        let node = group.node();
        let (split, _, focused) = self.pane_state(node, cx);
        let chrome = split && !group.is_zoomed();
        let border = if focused {
            cx.theme().primary.opacity(0.55)
        } else {
            cx.theme().border.opacity(0.6)
        };
        let radius = cx.theme().radius_lg;
        let workspace = self.workspace.clone();
        div()
            .id(("dock-pane", node.as_u64()))
            // Clicking anywhere in a pane makes it the pane that actions act on. The click is
            // not consumed: the control under the pointer still gets it.
            .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                if let Some(ws) = workspace.upgrade() {
                    ws.update(cx, |ws, cx| ws.focus_pane(node, window, cx));
                }
            })
            .when(chrome, |d| {
                d.p_1()
                    .gap_2()
                    .rounded(radius)
                    .border_1()
                    .border_color(border)
            })
    }

    fn content_frame(&self, group: &TabGroupContext, _: &mut Window, _: &mut App) -> Stateful<Div> {
        div()
            .id(("dock-pane-content", group.node().as_u64()))
            .relative()
    }

    fn render_tab_bar(
        &self,
        group: &TabGroupContext,
        window: &mut Window,
        cx: &mut App,
    ) -> AnyElement {
        let (_, primary, _) = self.pane_state(group.node(), cx);
        if primary {
            // The primary pane's tabs live in the full-width strip above the dock area.
            return Empty.into_any_element();
        }
        self.secondary_strip(group, window, cx)
    }

    fn render_active_panel(
        &self,
        panel: AnyView,
        group: &TabGroupContext,
        _: &mut Window,
        cx: &mut App,
    ) -> AnyElement {
        if group.is_collapsed() {
            return Empty.into_any_element();
        }
        let (Some(workspace), Ok(tab)) = (
            self.workspace.upgrade(),
            panel.clone().downcast::<RequestTab>(),
        ) else {
            return panel.into_any_element();
        };
        let (split, primary, _) = self.pane_state(group.node(), cx);
        // The primary pane has no strip of its own, so its zoom control sits in the title row.
        let zoom = (split || group.is_zoomed())
            .then(|| primary.then(|| zoom_button(group, cx)))
            .flatten();
        let title_row = workspace.update(cx, |ws, cx| ws.render_pane_title_row(&tab, zoom, cx));
        v_flex()
            .size_full()
            .min_h_0()
            .min_w_0()
            .gap_3()
            .child(title_row)
            .child(div().flex_1().min_h_0().min_w_0().child(panel))
            .into_any_element()
    }

    fn render_drop_indicator(
        &self,
        indicator: DropIndicator,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<AnyElement> {
        self.inner.render_drop_indicator(indicator, window, cx)
    }
}

impl GetCatTabGroup {
    /// The compact single-row strip of a non-primary pane: new tab, the pane's tabs (capsules
    /// matching the primary strip) and the zoom toggle.
    fn secondary_strip(
        &self,
        group: &TabGroupContext,
        _window: &mut Window,
        cx: &mut App,
    ) -> AnyElement {
        let node = group.node();
        let droppable = group.is_droppable();
        let tabs: Vec<AnyElement> = group
            .panels()
            .iter()
            .enumerate()
            .filter_map(|(ix, panel)| secondary_tab(ix, panel, group, self.workspace.clone(), cx))
            .collect();

        let new_tab = {
            let workspace = self.workspace.clone();
            Button::new(SharedString::from(format!(
                "pane-new-tab-{}",
                node.as_u64()
            )))
            .primary()
            .xsmall()
            .icon(IconName::Plus)
            .accessibility_label(tr!("tab.pane_new_tab"))
            .tooltip(tr!("tab.pane_new_tab"))
            .on_click(move |_, window, cx| {
                if let Some(ws) = workspace.upgrade() {
                    ws.update(cx, |ws, cx| ws.new_tab_in_pane(node, window, cx));
                }
            })
        };

        let trailing_drop = {
            let group = group.clone();
            div()
                .id(("pane-strip-end", node.as_u64()))
                .flex_1()
                .min_w_8()
                .h(px(tab_height(cx)))
                .when(droppable, |d| {
                    d.drag_over::<DragPanel>(|d, _, _, cx| d.bg(cx.theme().tokens.drop_target))
                        .on_drop(move |drag: &DragPanel, window, cx| {
                            group.drop_panel(drag.clone(), None, true, window, cx);
                        })
                })
        };

        h_flex()
            .id(("pane-strip", node.as_u64()))
            .role(gpui_kit::Role::TabList)
            .aria_label(tr!("tab.strip_aria"))
            .w_full()
            .flex_none()
            .items_center()
            .gap_1()
            .child(new_tab)
            .child(
                h_flex()
                    .id(("pane-tabs", node.as_u64()))
                    .flex_1()
                    .min_w_0()
                    .gap(px(COL_GAP))
                    .overflow_x_scroll()
                    .track_scroll(&self.scroll)
                    .children(tabs)
                    .child(trailing_drop),
            )
            .child(zoom_button(group, cx))
            .into_any_element()
    }
}

/// Zoom in / out toggle of a pane (the stock dock action behind it fills the whole area).
fn zoom_button(group: &TabGroupContext, _cx: &App) -> AnyElement {
    let zoomed = group.is_zoomed();
    let label = if zoomed {
        tr!("tab.zoom_out")
    } else {
        tr!("tab.zoom_in")
    };
    let icon = if zoomed {
        gpui_kit::assets::IconName::Minimize
    } else {
        gpui_kit::assets::IconName::Maximize
    };
    let group = group.clone();
    Button::new(SharedString::from(format!(
        "pane-zoom-{}",
        group.node().as_u64()
    )))
    .ghost()
    .xsmall()
    .icon(Icon::new(icon))
    .accessibility_label(label.clone())
    .tooltip(label)
    .on_click(move |_, window, cx| group.toggle_zoom(window, cx))
    .into_any_element()
}

/// One capsule of a non-primary pane's strip.
fn secondary_tab(
    ix: usize,
    panel: &Arc<dyn BasePanelView>,
    group: &TabGroupContext,
    workspace: WeakEntity<Workspace>,
    cx: &mut App,
) -> Option<AnyElement> {
    let tab: Entity<RequestTab> = panel.view().downcast().ok()?;
    let (id, badge, title, title_is_url, tooltip, dirty, from_history): (
        TabId,
        RequestBadge,
        SharedString,
        bool,
        SharedString,
        bool,
        bool,
    ) = {
        let t = tab.read(cx);
        (
            t.id,
            t.badge(cx),
            t.title(cx),
            t.is_url_derived_title(cx),
            t.tab_tooltip(cx),
            t.dirty,
            t.history_origin.is_some(),
        )
    };
    let node = group.node();
    let selected = ix == group.active_ix();
    let panel_id = panel.panel_id(cx);
    let droppable = group.is_droppable();
    let aria = if dirty {
        tr!("tab.aria_dirty", title = title.clone())
    } else {
        tr!("tab.aria", title = title.clone())
    };
    let active_bg = *cx.theme().tokens.tab_active;
    let hover_bg = cx.theme().secondary_hover;
    let drag = group
        .is_draggable()
        .then(|| group.drag_panel(ix, cx))
        .flatten();

    let select = {
        let group = group.clone();
        let workspace = workspace.clone();
        move |window: &mut Window, cx: &mut App| {
            group.select_tab(ix, window, cx);
            if let Some(ws) = workspace.upgrade() {
                ws.update(cx, |ws, cx| ws.focus_pane(node, window, cx));
            }
        }
    };
    let select_on_click = select.clone();
    let select_on_right = select;

    let element = div()
        .id(SharedString::from(format!("pane-tab-{id}")))
        .role(gpui_kit::Role::Tab)
        .aria_label(aria)
        .aria_selected(selected)
        // The context menu is an absolutely positioned child: never clip this layer.
        .relative()
        .flex()
        .items_center()
        .gap_1()
        .flex_none()
        .h(px(tab_height(cx)))
        .max_w(px(TAB_WIDTH))
        .px_2()
        .rounded(cx.theme().radius)
        .border_1()
        .map(|d| {
            if selected {
                d.bg(active_bg)
                    .border_color(cx.theme().border)
                    .shadow_xs()
                    .text_color(cx.theme().tab_active_foreground)
            } else {
                d.border_color(cx.theme().transparent)
                    .text_color(cx.theme().tab_foreground)
                    .hover(move |s| s.bg(hover_bg))
            }
        })
        .when_some(drag, |d, drag| {
            let title = title.clone();
            d.on_drag(drag, move |drag, offset, _, cx| {
                cx.stop_propagation();
                drag.set_drag_offset(offset);
                drag.set_preview_size(size(px(TAB_WIDTH), px(tab_height(cx))));
                let title = title.clone();
                cx.new(|_| TabDragPreview::new(badge, title, title_is_url, dirty))
            })
        })
        .when(droppable, |d| {
            let group = group.clone();
            d.drag_over::<DragPanel>(|d, _, _, cx| {
                d.border_l_2().border_color(cx.theme().drag_border)
            })
            .on_drop(move |drag: &DragPanel, window, cx| {
                cx.stop_propagation();
                group.drop_panel(drag.clone(), Some(ix), true, window, cx);
            })
        })
        .when(from_history, |d| {
            d.child(
                Icon::empty()
                    .path(ICON_HISTORY)
                    .size_3()
                    .flex_none()
                    .text_color(cx.theme().muted_foreground),
            )
        })
        .child(
            div()
                .w_11()
                .flex_none()
                .whitespace_nowrap()
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(badge_color(badge, cx))
                .child(badge.short()),
        )
        .when(dirty, |d| {
            d.child(
                div()
                    .size_1p5()
                    .flex_none()
                    .rounded_full_style(cx)
                    .bg(cx.theme().primary),
            )
        })
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_sm()
                .overflow_hidden()
                .whitespace_nowrap()
                .map(|d| {
                    if title_is_url {
                        d.text_ellipsis_start()
                    } else {
                        d.text_ellipsis()
                    }
                })
                .child(title.clone()),
        )
        .child(
            div()
                .flex_none()
                // The button takes the press first; this keeps the tab from starting a drag.
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child({
                    let group = group.clone();
                    Button::new(SharedString::from(format!("pane-close-tab-{id}")))
                        .ghost()
                        .xsmall()
                        .icon(IconName::Close)
                        .accessibility_label(tr!("tab.close"))
                        .tooltip(tr!("tab.close"))
                        .on_click(move |_, window, cx| {
                            cx.stop_propagation();
                            group.close(panel_id, window, cx);
                        })
                }),
        )
        .tooltip(move |window, cx| {
            gpui_kit::component::tooltip::Tooltip::new(tooltip.clone()).build(window, cx)
        })
        .on_click(move |_, window, cx| select_on_click(window, cx))
        // Right-click selects first: the menu's commands talk about "the current tab".
        .on_mouse_down(MouseButton::Right, move |_, window, cx| {
            select_on_right(window, cx)
        })
        .context_menu({
            let workspace = workspace.clone();
            move |menu, _, cx| {
                let can_split = workspace
                    .upgrade()
                    .is_some_and(|ws| ws.read(cx).can_split_tab(id, cx));
                tab_menu(menu, id, can_split, workspace.clone())
            }
        });
    Some(element.into_any_element())
}
