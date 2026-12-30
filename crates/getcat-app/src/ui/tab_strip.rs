//! 请求标签栏：单行横向滚动，或最多三行分页。
//!
//! # 为什么自绘而不用 gpui-component 的 `TabBar`
//!
//! 三件事它都做不到：
//!
//! 1. **多行**：`TabBar` 把标签区写死成 `h_flex().overflow_x_scroll()`，而它的
//!    `refine_style` 只作用在最外层容器上，改不成换行布局。
//! 2. **右键菜单**：`Tab` 的根节点是 `overflow_hidden()` 的，挂在它内部的
//!    `ContextMenu`（绝对定位的子元素）会被整个裁掉；而 `TabBar::children` 只收
//!    `Into<Tab>`，在外面包一层带菜单的容器也传不进去。
//! 3. **单独复用 `Tab`**：`Tab::ix()` 是 `pub(crate)`，外部构造的 `Tab` 全部落在
//!    element id `0` 上，hover / 点击状态会串成一片。
//!
//! 所以单行与多行共用这一套自绘实现：样式天然一致，也省得两套渲染各自漂移。
//! 配色全部走主题 token（`tokens.tab_active` / `tab_foreground` / `border` …），
//! 与 `TabVariant::Tab` 的观感对齐——原始色值只允许出现在 `theme.rs`。
//!
//! # 分页为什么不用 flex-wrap
//!
//! wrap 的换行点是布局期才定的，Rust 侧算不出「每行装得下几个」，也就没法分页。
//! 多行模式改成给每个标签固定宽度 [`TAB_WIDTH`]，每行个数、页数、当前页全是纯计算：
//! 确定、可测，翻页按钮的禁用条件也算得准。

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use gpui_kit::component::{
    ActiveTheme, Disableable, Icon, IconName, Placement, Selectable, Sizable, ThemeStyled,
    button::{Button, ButtonCustomVariant, ButtonVariants},
    dock::{DragPanel, PanelId},
    h_flex,
    menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenu, PopupMenuItem},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, AppContext, Bounds, ClickEvent, Context, DragMoveEvent, Entity, FontWeight,
    InteractiveElement, IntoElement, MouseButton, ParentElement, Pixels, Point, Render, Role,
    SharedString, StatefulInteractiveElement, Styled, Task, WeakEntity, Window, canvas, div, point,
    px, size,
};

use getcat_core::model::{MAX_TAB_ROWS, RequestBadge, TabEnvironment, TabId};

use crate::NewTab;
use crate::assets::{ICON_HISTORY, ICON_ROWS_3};
use crate::i18n::tr;
use crate::state::request_tab::RequestTab;
use crate::state::variables;
use crate::state::workspace::Workspace;
use crate::ui::badge_color;
use crate::ui::variables_sheet::SheetScope;

/// 标签宽度。单行模式下是上限（label 自己省略号截断），多行模式下是定值——
/// 分页要靠它算每行装几个。
///
/// 比 spec 的 180 宽 20 px：prefix 多了 40 px 的 method 角标，不放宽的话 label
/// 只剩不到半个词的位置。
pub const TAB_WIDTH: f32 = 200.;

/// 单行模式的标签高度，与 gpui-component `TabVariant::Tab` 的默认尺寸对齐。
pub(crate) const TAB_HEIGHT: f32 = 30.;

/// 多行模式：每行高度、行距与列距。行比单行高一档——多行时标题栏本来就长高了，
/// 标签点起来更从容，列与列之间也留出缝，读起来是一张等宽网格而不是一串挤在一起的胶囊。
const ROW_HEIGHT: f32 = 36.;
const ROW_GAP: f32 = 4.;
pub(crate) const COL_GAP: f32 = 4.;

/// 多行模式下竖长条分页键的宽度。
const PAGER_WIDTH: f32 = 28.;

/// `rows` 行标签（含行距）的总高度：多行模式下标签区与两个分页键都取这个高度，
/// 最后一页不满时标题栏也不跟着缩。
#[cfg_attr(not(test), allow(dead_code))]
pub fn paged_rows_height(rows: u8) -> f32 {
    let rows = rows.max(1) as f32;
    rows * ROW_HEIGHT + (rows - 1.) * ROW_GAP
}

pub(crate) fn tab_height(cx: &App) -> f32 {
    (TAB_HEIGHT * crate::theme::ui_scale(cx)).round()
}

pub(crate) fn multi_row_height(cx: &App) -> f32 {
    (ROW_HEIGHT * crate::theme::ui_scale(cx)).round()
}

pub(crate) fn paged_rows_height_for(rows: u8, cx: &App) -> f32 {
    let rows = rows.max(1) as f32;
    rows * multi_row_height(cx) + (rows - 1.) * ROW_GAP
}

/// 多行模式下每个标签的宽度：`per_row` 个等分可用宽度（扣掉列距），各行按列对齐。
pub fn grid_tab_width(width: f32, per_row: usize) -> f32 {
    let per_row = per_row.max(1) as f32;
    ((width - COL_GAP * (per_row - 1.)) / per_row).max(0.)
}

/// 单行模式的「页」：以可视宽度为一页，按滚动偏移算出当前第几页（0 起）与总页数。
/// `offset` 是 gpui 的约定（向右滚为负），`max` 是可滚动的最大距离。滚到底时一定
/// 报最后一页，免得最后一屏不满一页时页码停在倒数第二页。
pub fn scroll_page(offset: f32, max: f32, viewport: f32) -> (usize, usize) {
    if max <= 0.5 || viewport <= 0. {
        return (0, 1);
    }
    let pages = ((viewport + max) / viewport).ceil() as usize;
    if offset <= -max + 0.5 {
        return (pages - 1, pages);
    }
    let page = ((-offset / viewport).round() as usize).min(pages - 1);
    (page, pages)
}

const DRAG_EDGE: f32 = 24.;
const DRAG_SCROLL_STEP: f32 = 12.;
const DRAG_SCROLL_INTERVAL: Duration = Duration::from_millis(16);
const DRAG_PAGE_INTERVAL: Duration = Duration::from_millis(500);

/// 只保存上一帧的几何信息；prepaint 回填时不更新 Workspace 实体。
#[derive(Default)]
struct TabDragLayout {
    viewport: Option<Bounds<Pixels>>,
    tabs: Vec<(TabId, Bounds<Pixels>)>,
    previous: Option<Bounds<Pixels>>,
    next: Option<Bounds<Pixels>>,
    valid: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TabDragNavigation {
    Scroll(i32),
    Page(i32),
}

#[derive(Default)]
pub(crate) struct TabDragState {
    layout: Rc<RefCell<TabDragLayout>>,
    source: Option<TabId>,
    session: Option<Rc<()>>,
    pointer: Option<Point<Pixels>>,
    navigation: Option<TabDragNavigation>,
    navigation_task: Option<Task<()>>,
}

/// The card that follows the pointer while a tab is dragged. The drag itself carries the dock's
/// own [`DragPanel`] payload, so panes and the primary strip accept each other's tabs.
pub(crate) struct TabDragPreview {
    badge: RequestBadge,
    title: SharedString,
    title_is_url: bool,
    dirty: bool,
}

impl TabDragPreview {
    pub(crate) fn new(
        badge: RequestBadge,
        title: SharedString,
        title_is_url: bool,
        dirty: bool,
    ) -> Self {
        Self {
            badge,
            title,
            title_is_url,
            dirty,
        }
    }
}

/// 显式贴齐父元素的左上角，避免 flex 的静态定位和标签内边距偏移命中区域。
fn measure_drag_bounds(callback: impl FnOnce(Bounds<Pixels>) + 'static) -> impl IntoElement {
    canvas(move |bounds, _, _| callback(bounds), |_, _, _, _| {})
        .absolute()
        .top_0()
        .left_0()
        .size_full()
}

impl Render for TabDragPreview {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        h_flex()
            .w(px(TAB_WIDTH))
            .h(px(tab_height(cx)))
            .px_2()
            .gap_1()
            .border_1()
            .border_color(cx.theme().border)
            .bg(*cx.theme().tokens.tab_active)
            .text_color(cx.theme().tab_active_foreground)
            .shadow_md()
            .child(
                div()
                    .w_11()
                    .flex_none()
                    .whitespace_nowrap()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(badge_color(self.badge, cx))
                    .child(self.badge.short()),
            )
            .when(self.dirty, |d| {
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
                    .min_w_0()
                    .text_sm()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .map(|d| {
                        if self.title_is_url {
                            d.text_ellipsis_start()
                        } else {
                            d.text_ellipsis()
                        }
                    })
                    .child(self.title.clone()),
            )
    }
}

/// 每行能装下几个标签。`width` 为 0（首帧还没量到）时回落到 1，
/// 此时 `page_count` 也就是 1，全部标签当作一页——下一帧量到真实宽度后自动修正。
pub fn tabs_per_row(width: f32) -> usize {
    ((width / TAB_WIDTH).floor() as usize).max(1)
}

/// 分页：每页标签数。
pub fn tabs_per_page(width: f32, rows: u8) -> usize {
    tabs_per_row(width) * rows.max(1) as usize
}

/// 总页数（至少 1 页，空标签栏不存在）。
pub fn page_count(total: usize, per_page: usize) -> usize {
    total.div_ceil(per_page.max(1)).max(1)
}

impl Workspace {
    fn begin_tab_drag(
        &mut self,
        id: TabId,
        session: &Rc<()>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.tab_index(id, cx).is_none() {
            return;
        }
        self.tab_drag.navigation_task = None;
        self.tab_drag.navigation = None;
        self.tab_drag.source = Some(id);
        self.tab_drag.session = Some(session.clone());
        self.tab_drag.pointer = Some(window.mouse_position());
        self.set_tab_drag_navigation(
            self.tab_drag_navigation(window.mouse_position()),
            window,
            cx,
        );
        cx.notify();
    }

    fn finish_tab_drag(&mut self, session: &Rc<()>, cx: &mut Context<Self>) {
        if !self
            .tab_drag
            .session
            .as_ref()
            .is_some_and(|current| Rc::ptr_eq(current, session))
        {
            return;
        }
        self.tab_drag.navigation_task = None;
        self.tab_drag.navigation = None;
        self.tab_drag.source = None;
        self.tab_drag.session = None;
        self.tab_drag.pointer = None;
        cx.notify();
    }

    fn reorder_dragged_tab(
        &mut self,
        position: Point<Pixels>,
        previous: Option<Point<Pixels>>,
        scroll_direction: Option<i32>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(source) = self.tab_drag.source else {
            return;
        };
        let (target, bounds, source_bounds) = {
            let layout = self.tab_drag.layout.borrow();
            if !layout.valid || !layout.viewport.is_some_and(|b| b.contains(&position)) {
                return;
            }
            let Some(&(target, bounds)) = layout.tabs.iter().find(|(_, b)| b.contains(&position))
            else {
                return;
            };
            (
                target,
                bounds,
                layout
                    .tabs
                    .iter()
                    .find(|(id, _)| *id == source)
                    .map(|(_, b)| *b),
            )
        };
        let (Some(from), Some(to)) = (self.tab_index(source, cx), self.tab_index(target, cx))
        else {
            return;
        };
        if from == to {
            return;
        }
        let forward = to > from;
        let midpoint = bounds.origin.x + bounds.size.width / 2.;
        if (forward && position.x < midpoint) || (!forward && position.x > midpoint) {
            return;
        }
        if let Some(direction) = scroll_direction {
            if forward != (direction > 0) {
                return;
            }
        } else if let (Some(previous), Some(source_bounds)) = (previous, source_bounds) {
            // 标签宽度不一，换位后新的邻居可能立刻出现在鼠标下面。
            // 同行只接受实际移动方向；跨行则用纵向，允许行末绕回下一行开头。
            let same_row = (source_bounds.origin.y - bounds.origin.y).abs() < px(1.);
            let delta = if same_row {
                position.x - previous.x
            } else {
                position.y - previous.y
            };
            if (same_row && delta == px(0.))
                || (forward && delta < px(0.))
                || (!forward && delta > px(0.))
            {
                return;
            }
        }
        self.move_tab(source, target, window, cx);
        // 同一帧的后续鼠标事件不能继续使用换位前的坐标。
        self.tab_drag.layout.borrow_mut().valid = false;
    }

    fn tab_drag_navigation(&self, position: Point<Pixels>) -> Option<TabDragNavigation> {
        let layout = self.tab_drag.layout.borrow();
        if self.tab_rows() > 1 {
            if layout.previous.is_some_and(|b| b.contains(&position)) {
                return Some(TabDragNavigation::Page(-1));
            }
            if layout.next.is_some_and(|b| b.contains(&position)) {
                return Some(TabDragNavigation::Page(1));
            }
        } else if let Some(bounds) = layout.viewport.filter(|b| b.contains(&position)) {
            let left = position.x - bounds.origin.x;
            let right = bounds.right() - position.x;
            let offset = self.tab_scroll().offset().x;
            let max = self.tab_scroll().max_offset().x;
            if left < px(DRAG_EDGE) && left <= right && offset < px(0.) {
                return Some(TabDragNavigation::Scroll(-1));
            }
            if right < px(DRAG_EDGE) && right < left && offset > -max {
                return Some(TabDragNavigation::Scroll(1));
            }
        }
        None
    }

    fn set_tab_drag_navigation(
        &mut self,
        navigation: Option<TabDragNavigation>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.tab_drag.navigation == navigation {
            return;
        }
        self.tab_drag.navigation_task = None;
        self.tab_drag.navigation = navigation;
        let Some(navigation) = navigation else { return };
        let interval = match navigation {
            TabDragNavigation::Scroll(_) => DRAG_SCROLL_INTERVAL,
            TabDragNavigation::Page(_) => DRAG_PAGE_INTERVAL,
        };
        self.tab_drag.navigation_task = Some(cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor().timer(interval).await;
                let keep_going = this
                    .update_in(cx, |this, window, cx| {
                        let position = window.mouse_position();
                        // A drag that started in another pane has no source tab here; it only
                        // scrolls / pages the strip until it ends.
                        let source_exists = this
                            .tab_drag
                            .source
                            .is_none_or(|id| this.tab_index(id, cx).is_some());
                        if !cx.has_active_drag()
                            || !source_exists
                            || !window.is_window_active()
                            || !window.is_window_hovered()
                        {
                            this.tab_drag.navigation = None;
                            return false;
                        }
                        if let TabDragNavigation::Scroll(direction) = navigation {
                            // 到达边界后仍处理最后一步滚动暴露出来的目标。
                            this.reorder_dragged_tab(position, None, Some(direction), window, cx);
                        }
                        if this.tab_drag_navigation(position) != Some(navigation) {
                            this.tab_drag.navigation = None;
                            return false;
                        }
                        match navigation {
                            TabDragNavigation::Scroll(direction) => {
                                let scroll = this.tab_scroll();
                                let max = scroll.max_offset().x;
                                let x = (scroll.offset().x
                                    - px(DRAG_SCROLL_STEP) * direction as f32)
                                    .clamp(-max, px(0.));
                                scroll.set_offset(point(x, px(0.)));
                                cx.notify();
                            }
                            TabDragNavigation::Page(direction) => {
                                this.step_tabs(direction, cx);
                            }
                        }
                        this.tab_drag.layout.borrow_mut().valid = false;
                        true
                    })
                    .unwrap_or(false);
                if !keep_going {
                    break;
                }
            }
        }));
    }

    fn update_tab_drag(
        &mut self,
        panel: PanelId,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let source = self
            .tab_drag
            .source
            .and_then(|id| self.tab_by_id(id, cx))
            .filter(|tab| PanelId::from(tab.entity_id()) == panel);
        if source.is_none() {
            // Dragged in from another pane: nothing to reorder, but the strip still scrolls or
            // pages when the pointer rests at its edge.
            self.tab_drag.pointer = Some(position);
            self.set_tab_drag_navigation(self.tab_drag_navigation(position), window, cx);
            return;
        }
        let previous = self.tab_drag.pointer.replace(position);
        self.reorder_dragged_tab(position, previous, None, window, cx);
        self.set_tab_drag_navigation(self.tab_drag_navigation(position), window, cx);
    }

    /// 标签栏。行数由 [`Workspace::tab_rows`] 决定：1 走横向滚动，>1 走分页。
    pub fn render_tab_strip(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let rows = self.tab_rows();
        let width = self.strip_width_cell();
        let layout = self.tab_drag.layout.clone();
        *layout.borrow_mut() = TabDragLayout::default();
        let multi_row = rows > 1;
        let (raw_tabs, selected_ix, is_split) = self.primary_strip_snapshot(cx);
        // The only tab of an unsplit workspace has nowhere to go, so it is not draggable.
        let draggable = raw_tabs.len() > 1 || is_split;
        let tabs: Vec<TabMeta> = raw_tabs
            .into_iter()
            .enumerate()
            .map(|(ix, snap)| TabMeta {
                id: snap.id,
                panel_id: snap.panel_id,
                badge: snap.badge,
                title: snap.title,
                title_is_url: snap.title_is_url,
                tooltip: snap.tooltip,
                dirty: snap.dirty,
                pinned: snap.pinned,
                from_history: snap.from_history,
                selected: ix == selected_ix,
                ix,
                draggable,
            })
            .collect();

        let body = if multi_row {
            self.render_paged_rows(&tabs, rows, cx).into_any_element()
        } else {
            self.render_single_row(&tabs, cx).into_any_element()
        };

        v_flex()
            .id("tab-strip")
            .role(Role::TabList)
            .aria_label(tr!("tab.strip_aria"))
            .w_full()
            .flex_none()
            .on_drag_move(
                cx.listener(|this, event: &DragMoveEvent<DragPanel>, window, cx| {
                    let panel = event.drag(cx).panel();
                    this.update_tab_drag(panel, event.event.position, window, cx);
                }),
            )
            .child(
                h_flex()
                    .w_full()
                    .items_start()
                    .child(
                        // Pin the new-tab button on the left so it stays put across pages; match
                        // the first row height and block mouse-down propagation from dragging the
                        // titlebar.
                        div()
                            .flex_none()
                            .px_1()
                            .h(px(if multi_row {
                                multi_row_height(cx)
                            } else {
                                tab_height(cx)
                            }))
                            .flex()
                            .items_center()
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .child(
                                Button::new("new-tab")
                                    .primary()
                                    .small()
                                    .icon(IconName::Plus)
                                    .accessibility_label(tr!("tab.new"))
                                    .tooltip_with_action(tr!("tab.new"), &NewTab, None)
                                    .on_click(
                                        cx.listener(|this, _, window, cx| this.new_tab(window, cx)),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .relative()
                            .flex_1()
                            .min_w_0()
                            .child(body)
                            // 分页要知道「一行装得下几个」，而这只有布局算完才知道。
                            // 写进 Cell 而不是 `&mut self`：prepaint 里改状态会让每帧
                            // 的测量都触发一次重绘。
                            .child(measure_drag_bounds(move |bounds| {
                                width.set(bounds.size.width.into());
                                let mut layout = layout.borrow_mut();
                                layout.viewport = Some(bounds);
                                layout.valid = true;
                            })),
                    )
                    .child(self.render_strip_controls(tabs.len(), rows, cx)),
            )
    }

    /// 单行：横向滚动，与改动前的手感一致。
    fn render_single_row(&self, tabs: &[TabMeta], cx: &mut Context<Self>) -> AnyElement {
        let mut children = Vec::with_capacity(tabs.len());
        for tab in tabs {
            children.push(self.render_tab(tab, None, cx));
        }
        let primary = self.primary_node();
        h_flex()
            .id("tab-row")
            .w_full()
            .gap(px(COL_GAP))
            .overflow_x_scroll()
            .track_scroll(self.tab_scroll())
            .children(children)
            // A tab dropped on empty space joins the end of the strip; drops on a tab are
            // handled (and stopped) by the tab itself.
            .drag_over::<DragPanel>(move |d, drag, _, cx| {
                if drag.source() != primary {
                    d.bg(cx.theme().tokens.drop_target)
                } else {
                    d
                }
            })
            .on_drop(cx.listener(|this, drag: &DragPanel, window, cx| {
                if drag.source() != this.primary_node() {
                    this.drop_panel_on_primary(drag.panel(), None, window, cx);
                }
            }))
            .into_any_element()
    }

    /// 多行：把当前页的标签按每行 `per_row` 个铺成等宽网格，最后一行不满也按列对齐。
    fn render_paged_rows(&self, tabs: &[TabMeta], rows: u8, cx: &mut Context<Self>) -> AnyElement {
        let per_row = tabs_per_row(self.strip_width());
        let per_page = per_row * rows as usize;
        let page = self.tab_page().min(page_count(tabs.len(), per_page) - 1);
        let width = px(grid_tab_width(self.strip_width(), per_row));

        let mut rendered = Vec::new();
        for tab in tabs.iter().skip(page * per_page).take(per_page) {
            rendered.push(self.render_tab(tab, Some(width), cx));
        }

        // AnyElement 不是 Copy 也没有 take，按 per_row 个一批消费掉这个迭代器
        let mut rows_out = Vec::new();
        let mut iter = rendered.into_iter().peekable();
        while iter.peek().is_some() {
            let row: Vec<_> = iter.by_ref().take(per_row).collect();
            rows_out.push(h_flex().gap(px(COL_GAP)).children(row));
        }
        let primary = self.primary_node();
        v_flex()
            .id("tab-grid")
            .w_full()
            .min_h(px(paged_rows_height_for(rows, cx)))
            .gap(px(ROW_GAP))
            .children(rows_out)
            .drag_over::<DragPanel>(move |d, drag, _, cx| {
                if drag.source() != primary {
                    d.bg(cx.theme().tokens.drop_target)
                } else {
                    d
                }
            })
            .on_drop(cx.listener(|this, drag: &DragPanel, window, cx| {
                if drag.source() != this.primary_node() {
                    this.drop_panel_on_primary(drag.panel(), None, window, cx);
                }
            }))
            .into_any_element()
    }

    /// 一个标签。`grid_width` 有值时是多行网格里的一格（定宽、行高 [`ROW_HEIGHT`]），
    /// 否则是单行模式（宽度以 [`TAB_WIDTH`] 为上限、高 [`TAB_HEIGHT`]）。
    fn render_tab(
        &self,
        tab: &TabMeta,
        grid_width: Option<Pixels>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = tab.id;
        let selected = tab.selected;
        let pinned = tab.pinned;
        let aria = if tab.dirty {
            tr!("tab.aria_dirty", title = tab.title.clone())
        } else {
            tr!("tab.aria", title = tab.title.clone())
        };
        let active_bg = *cx.theme().tokens.tab_active;
        // 菜单回调只拿得到 `&mut App`，握弱引用而不是 `self`（照 `ui::sidebar` 的写法）
        let owner = cx.entity().downgrade();
        let layout = self.tab_drag.layout.clone();
        let session = Rc::new(());
        let panel_id = tab.panel_id;
        let (badge, title, title_is_url, tooltip, dirty) = (
            tab.badge,
            tab.title.clone(),
            tab.title_is_url,
            tab.tooltip.clone(),
            tab.dirty,
        );
        let tab_ix = tab.ix;
        let draggable = tab.draggable;
        let primary = self.primary_node();
        let drag = Some(DragPanel::new(panel_id, primary));
        let drag_owner = owner.clone();

        let tab = div()
            .id(format!("tab-{id}"))
            .role(Role::Tab)
            .aria_label(aria)
            .aria_selected(selected)
            // 菜单是绝对定位的子元素：这一层绝不能 overflow_hidden，否则弹出来就被裁掉。
            // 需要裁剪的只有标题，交给内层那个 truncate 的 div。
            .relative()
            .flex()
            .items_center()
            .gap_1()
            .flex_none()
            .h(px(if grid_width.is_some() {
                multi_row_height(cx)
            } else {
                tab_height(cx)
            }))
            .px_2()
            .when(self.tab_drag.source == Some(id), |d| d.opacity(0.5))
            .when_some(drag.filter(|_| draggable), |d, drag| {
                d.on_drag(drag, move |drag, offset, window, cx| {
                    drag.set_drag_offset(offset);
                    drag.set_preview_size(size(px(TAB_WIDTH), px(tab_height(cx))));
                    if let Some(owner) = drag_owner.upgrade() {
                        owner.update(cx, |this, cx| this.begin_tab_drag(id, &session, window, cx));
                    }
                    let owner = drag_owner.clone();
                    let session = session.clone();
                    cx.new(|cx| {
                        // 预览由 GPUI 在松手、取消或窗口关闭时释放，包含标签栏外结束拖动。
                        cx.on_release(move |_, cx| {
                            if let Some(owner) = owner.upgrade() {
                                owner.update(cx, |this, cx| this.finish_tab_drag(&session, cx));
                            }
                        })
                        .detach();
                        TabDragPreview::new(badge, title.clone(), title_is_url, dirty)
                    })
                })
            })
            // A tab dragged in from another pane lands before this one. Drags that started in
            // this strip are reordered live while moving, so the drop itself changes nothing.
            .drag_over::<DragPanel>(move |d, drag, _, cx| {
                if drag.source() != primary {
                    d.border_l_2().border_color(cx.theme().drag_border)
                } else {
                    d
                }
            })
            .on_drop(cx.listener(move |this, drag: &DragPanel, window, cx| {
                cx.stop_propagation();
                if drag.source() != this.primary_node() {
                    this.drop_panel_on_primary(drag.panel(), Some(tab_ix), window, cx);
                }
            }))
            .map(|d| match grid_width {
                Some(width) => d.w(width),
                None => d.max_w(px(TAB_WIDTH)),
            })
            // 标题栏里的胶囊标签：选中的那个是卡片面 + 一层轻阴影，从窗口底上「浮」起来；
            // 卡片面与窗口底的亮度差有对比度测试钉住（ui::tests）。
            // 深色下卡片面与窗口底只差 1.09:1、阴影也看不出，所以选中项再描一圈细边；
            // 未选中的边框透明占位，切换选中时不跳布局。
            .rounded(cx.theme().radius)
            .border_1()
            .map(|d| {
                if selected {
                    d.bg(active_bg)
                        .border_color(cx.theme().border)
                        .shadow_xs()
                        .text_color(cx.theme().tab_active_foreground)
                } else {
                    let hover_bg = cx.theme().secondary_hover;
                    d.border_color(cx.theme().transparent)
                        .text_color(cx.theme().tab_foreground)
                        // 未选中的透明；悬停给一层浅底，好过只改文字色
                        .hover(move |s| s.bg(hover_bg))
                }
            })
            .when(pinned, |d| {
                d.child(
                    Icon::new(gpui_kit::assets::IconName::Bookmark)
                        .size_3()
                        .flex_none()
                        .text_color(cx.theme().primary),
                )
            })
            .when(tab.from_history, |d| {
                d.child(
                    Icon::empty()
                        .path(ICON_HISTORY)
                        .size_3()
                        .flex_none()
                        .text_color(cx.theme().muted_foreground),
                )
            })
            .child(
                // 定宽让各行的标题左边缘对齐。44 而不是 40：`PATCH` 是 `Method::short()`
                // 允许的最长缩写（5 个字符），40 px 下会折成两行、把整行撑高。
                // `whitespace_nowrap` 是第二道保险，字号变化时也不会再折。
                div()
                    .w_11()
                    .flex_none()
                    .whitespace_nowrap()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(badge_color(tab.badge, cx))
                    .child(tab.badge.short()),
            )
            .when(tab.dirty, |d| {
                // 未保存改动：标题前的圆点（spec §7.1）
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
                        if tab.title_is_url {
                            d.text_ellipsis_start()
                        } else {
                            d.text_ellipsis()
                        }
                    })
                    .child(tab.title.clone()),
            )
            .child(
                div()
                    .flex_none()
                    // Button 自己先收到按下，随后在包装层截断，标签不会启动拖动。
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(if pinned {
                        Button::new(format!("unpin-tab-{id}"))
                            .ghost()
                            .xsmall()
                            .icon(
                                Icon::new(gpui_kit::assets::IconName::Bookmark)
                                    .size_3()
                                    .text_color(cx.theme().primary),
                            )
                            .accessibility_label(tr!("collab_tools_ui.tab.unpin"))
                            .tooltip(tr!("collab_tools_ui.tab.unpin"))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.unpin_tab(id, cx);
                            }))
                    } else {
                        Button::new(format!("close-tab-{id}"))
                            .ghost()
                            .xsmall()
                            .icon(IconName::Close)
                            .accessibility_label(tr!("tab.close"))
                            .tooltip(tr!("tab.close"))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                cx.stop_propagation();
                                if let Some(ix) = this.tab_index(id, cx) {
                                    this.close_tab(ix, window, cx);
                                }
                            }))
                    }),
            )
            .tooltip(move |window, cx| {
                gpui_kit::component::tooltip::Tooltip::new(tooltip.clone()).build(window, cx)
            })
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                if let Some(ix) = this.tab_index(id, cx) {
                    this.activate(ix, window, cx);
                }
            }))
            // 右键先选中再弹菜单：菜单项说的都是「当前 Tab」，选中态必须先对上
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, _, window, cx| {
                    if let Some(ix) = this.tab_index(id, cx) {
                        this.activate(ix, window, cx);
                    }
                }),
            )
            .context_menu(move |menu, _, cx| {
                let (can_split, is_pinned) = owner
                    .upgrade()
                    .map(|ws| {
                        let r = ws.read(cx);
                        (r.can_split_tab(id, cx), r.is_tab_pinned(id))
                    })
                    .unwrap_or((false, false));
                tab_menu_with_pin(menu, id, can_split, is_pinned, owner.clone())
            })
            .child(measure_drag_bounds(move |bounds| {
                layout.borrow_mut().tabs.push((id, bounds))
            }));
        tab.into_any_element()
    }

    /// 标签栏右侧的一组控件：分页（上一页 · 页码 · 下一页）与行数切换。环境切换器不在这里，
    /// 它挂在请求标题行的右端（见 `Workspace::render` 与 `RequestTab::render_title_row`）。
    ///
    /// 多行模式下分页是主要导航：两个分页键做成与全部行等高的竖长条，一眼看得出
    /// 「这里能翻页」；页码夹在两者之间，大字「1 / 3」、小字「14 个标签」。环境切换器
    /// 与行数切换跟第一行对齐，不随行数漂到中间。单行模式下箭头只在装不下时出现，
    /// 页码收成一行「1/3 · 14」。
    fn render_strip_controls(
        &self,
        total: usize,
        rows: u8,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let multi_row = rows > 1;
        let scroll = self.tab_scroll();
        // set_offset 不夹值、div 只在 prepaint 夹，直接读回的瞬时越界值会被误判成「还能滚」
        let max_x = scroll.max_offset().x;
        let offset_x = scroll.offset().x.clamp(-max_x, px(0.));
        let (page, pages) = if multi_row {
            let per_page = tabs_per_page(self.strip_width(), rows);
            let pages = page_count(total, per_page);
            (self.tab_page().min(pages - 1), pages)
        } else {
            scroll_page(
                offset_x.into(),
                max_x.into(),
                scroll.bounds().size.width.into(),
            )
        };
        // 单行下箭头只在真装不下时出现（max_offset 要等布局算完才有值，所以刚好
        // 溢出的那一帧还看不到，下一次重绘就正常了）；多行下常驻，翻页是它的
        // 主要导航方式，藏起来反而让人找不到别的页。
        let show_pager = multi_row || max_x > px(0.);
        let (at_start, at_end) = if multi_row {
            (page == 0, page + 1 >= pages)
        } else {
            (offset_x >= px(-0.5), offset_x <= -max_x + px(0.5))
        };
        let aria = tr!(
            "tab.page_aria",
            page = page + 1,
            pages = pages,
            count = total
        );

        let reveal_tip = tr!("tab.reveal_active");
        let hover_bg = cx.theme().secondary_hover;
        let radius = cx.theme().radius;
        let indicator = if multi_row {
            v_flex()
                .id("tabs-page")
                .role(Role::Status)
                .aria_label(aria)
                .flex_none()
                .min_w_12()
                .h(px(paged_rows_height_for(rows, cx)))
                .px_1()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .rounded(radius)
                .hover(move |s| s.bg(hover_bg))
                .tooltip(move |window, cx| {
                    gpui_kit::component::tooltip::Tooltip::new(reveal_tip.clone()).build(window, cx)
                })
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(|this, _, _, cx| this.reveal_active_tab_now(cx)))
                .child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .whitespace_nowrap()
                        .child(format!("{} / {pages}", page + 1)),
                )
                .child(
                    div()
                        .text_xs()
                        .whitespace_nowrap()
                        .text_color(cx.theme().muted_foreground)
                        .child(tr!("tab.page_count", count = total)),
                )
        } else {
            v_flex()
                .id("tabs-page")
                .role(Role::Status)
                .aria_label(aria)
                .flex_none()
                .h(px(tab_height(cx)))
                .justify_center()
                .px_1()
                .text_xs()
                .whitespace_nowrap()
                .text_color(cx.theme().muted_foreground)
                .cursor_pointer()
                .rounded(radius)
                .hover(move |s| s.bg(hover_bg))
                .tooltip(move |window, cx| {
                    gpui_kit::component::tooltip::Tooltip::new(reveal_tip.clone()).build(window, cx)
                })
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(|this, _, _, cx| this.reveal_active_tab_now(cx)))
                .child(format!("{}/{pages} · {total}", page + 1))
        };

        // 行数切换：高度取第一行，内容居中——多行时与第一行对齐
        let top_controls = h_flex()
            .flex_none()
            .h(px(if multi_row {
                multi_row_height(cx)
            } else {
                tab_height(cx)
            }))
            .items_center()
            .gap_0p5()
            .child(
                Button::new("tabs-rows")
                    .ghost()
                    .xsmall()
                    .icon(Icon::empty().path(ICON_ROWS_3))
                    .selected(multi_row)
                    .accessibility_label(if multi_row {
                        tr!("tab.rows_toggle_off")
                    } else {
                        tr!("tab.rows_toggle")
                    })
                    .tooltip(if multi_row {
                        tr!("tab.rows_toggle_off")
                    } else {
                        tr!("tab.rows_toggle")
                    })
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_tab_rows(cx))),
            );

        h_flex()
            .flex_none()
            .items_start()
            .gap_1()
            .pl_1()
            .when(show_pager, |h| {
                h.child(self.render_pager(-1, at_start, rows, cx))
                    .child(indicator)
                    .child(self.render_pager(1, at_end, rows, cx))
            })
            .child(top_controls)
    }

    /// 一个分页键。多行时是与全部行等高的竖长条（浅灰底、悬停加深、到头时半透明且不可点），
    /// 单行时是普通的小号幽灵按钮。可访问名称沿用「上一页标签 / 下一页标签」，
    /// 单行模式下是「向左 / 向右查看标签」。
    ///
    /// 外面包一层量尺寸：拖着标签悬停在分页键上会自动翻页（`tab_drag_navigation`）。
    fn render_pager(
        &self,
        dir: i32,
        disabled: bool,
        rows: u8,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let multi_row = rows > 1;
        let previous = dir < 0;
        let label = match (multi_row, previous) {
            (true, true) => tr!("tab.prev_page"),
            (true, false) => tr!("tab.next_page"),
            (false, true) => tr!("tab.scroll_left"),
            (false, false) => tr!("tab.scroll_right"),
        };
        let button = Button::new(if previous { "tabs-prev" } else { "tabs-next" })
            .icon(if previous {
                IconName::ChevronLeft
            } else {
                IconName::ChevronRight
            })
            .disabled(disabled)
            .accessibility_label(label.clone())
            .tooltip(label)
            .on_click(cx.listener(move |this, _, _, cx| this.step_tabs(dir, cx)));
        let button = if multi_row {
            button
                .custom(
                    // 底色比 line-soft（secondary）深一档：窗口底本身就接近 line-soft，
                    // 不加深的话竖长条在标题栏里几乎看不出来
                    ButtonCustomVariant::new(cx)
                        .color(cx.theme().secondary_hover)
                        .foreground(cx.theme().muted_foreground)
                        .hover(cx.theme().secondary_active)
                        .active(cx.theme().secondary_active),
                )
                .w(px(PAGER_WIDTH))
                .h(px(paged_rows_height_for(rows, cx)))
                .rounded(cx.theme().radius)
                .when(disabled, |b| b.opacity(0.4))
        } else {
            button.ghost().xsmall()
        };
        let layout = self.tab_drag.layout.clone();
        div()
            .relative()
            .flex_none()
            .when(!multi_row, |d| {
                d.h(px(tab_height(cx))).flex().items_center()
            })
            // 同标签一样拦下按下事件：在标题栏里按住分页键稍一移动，不该变成拖窗口
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(button)
            .child(measure_drag_bounds(move |bounds| {
                let target = (!disabled).then_some(bounds);
                let mut layout = layout.borrow_mut();
                if previous {
                    layout.previous = target;
                } else {
                    layout.next = target;
                }
            }))
    }
}

/// Per-tab environment switcher: the tab's own environment (or the global one it follows) as a
/// dropdown with "Follow global", "No environment", every environment and "Manage variables…".
///
/// Every pane has its own switcher, so the button id carries the tab id. Builders only hold weak
/// handles: `dropdown_menu` is `Fn` and may be re-evaluated inside the owner's `render`.
pub(crate) fn render_tab_env_switcher(
    tab: &Entity<RequestTab>,
    owner: WeakEntity<Workspace>,
    global_label: SharedString,
    cx: &App,
) -> impl IntoElement {
    let (tab_id, env, full_label) = {
        let tab = tab.read(cx);
        (tab.id, tab.environment, tab.environment_label(cx))
    };
    let overridden = !env.is_inherit();
    let aria = if overridden {
        tr!("env_switcher.override_tooltip", name = full_label.clone())
    } else {
        tr!("env_switcher.aria", name = full_label.clone())
    };
    let primary = cx.theme().primary;

    Button::new(SharedString::from(format!("env-switcher-{tab_id}")))
        .ghost()
        .xsmall()
        .icon(IconName::Globe)
        .label(truncate_env_label(&full_label))
        .dropdown_caret(true)
        // A pinned environment is tinted so overrides stand out when panes are compared.
        .when(overridden, |b| b.text_color(primary))
        .accessibility_label(aria.clone())
        .tooltip(aria)
        .dropdown_menu(move |menu, _, cx| {
            let mut menu = menu;
            let inherit_owner = owner.clone();
            menu = menu.item(
                PopupMenuItem::new(tr!("env_switcher.inherit", name = global_label.clone()))
                    .checked(env == TabEnvironment::Inherit)
                    .on_click(move |_, window, cx| {
                        if let Some(ws) = inherit_owner.upgrade() {
                            ws.update(cx, |ws, cx| {
                                ws.select_tab_environment(
                                    tab_id,
                                    TabEnvironment::Inherit,
                                    window,
                                    cx,
                                )
                            });
                        }
                    }),
            );
            let none_owner = owner.clone();
            menu = menu.item(
                PopupMenuItem::new(tr!("env_switcher.none"))
                    .checked(env == TabEnvironment::None)
                    .on_click(move |_, window, cx| {
                        if let Some(ws) = none_owner.upgrade() {
                            ws.update(cx, |ws, cx| {
                                ws.select_tab_environment(tab_id, TabEnvironment::None, window, cx)
                            });
                        }
                    }),
            );
            menu = menu.separator();
            for env_item in &variables::variables(cx).environments {
                let id = env_item.id;
                let name = SharedString::from(env_item.name.clone());
                let item_owner = owner.clone();
                menu = menu.item(
                    PopupMenuItem::new(name)
                        .checked(env == TabEnvironment::Selected(id))
                        .on_click(move |_, window, cx| {
                            if let Some(ws) = item_owner.upgrade() {
                                ws.update(cx, |ws, cx| {
                                    ws.select_tab_environment(
                                        tab_id,
                                        TabEnvironment::Selected(id),
                                        window,
                                        cx,
                                    )
                                });
                            }
                        }),
                );
            }
            let manage_owner = owner.clone();
            menu.separator()
                .item(PopupMenuItem::new(tr!("env_switcher.manage")).on_click(
                    move |_, window, cx| {
                        if let Some(ws) = manage_owner.upgrade() {
                            ws.update(cx, |ws, cx| {
                                ws.open_variables_sheet(SheetScope::Environment, None, window, cx)
                            });
                        }
                    },
                ))
        })
}

/// 切换器按钮上的可见文字：过长的环境名截到这么多字符（`Button` 的 `text_ellipsis`
/// 只在容器有宽度上限时才生效，而这个按钮的宽度就是内容撑出来的，所以自己先截）。
/// 可访问名称与 tooltip 不受影响，仍是全名（[`Workspace::render_env_switcher`]）。
const ENV_LABEL_MAX_CHARS: usize = 16;

fn truncate_env_label(name: &str) -> SharedString {
    if name.chars().count() <= ENV_LABEL_MAX_CHARS {
        return SharedString::from(name.to_string());
    }
    let short: String = name.chars().take(ENV_LABEL_MAX_CHARS).collect();
    SharedString::from(format!("{short}…"))
}

/// 标签的右键菜单。对象级命令：与行内的关闭按钮是同一组动作，
/// 键盘与辅助技术用户多一条可达路径（设计指南）。
///
/// 「关闭其他 / 关闭所有」不弹二次确认——草稿本来就随时落盘，关闭即删草稿是
/// [`Workspace::close_tab`] 早就定下的语义，这里跟着走。
pub(crate) fn tab_menu(
    menu: PopupMenu,
    id: TabId,
    can_split: bool,
    owner: WeakEntity<Workspace>,
) -> PopupMenu {
    tab_menu_with_pin(menu, id, can_split, false, owner)
}

pub(crate) fn tab_menu_with_pin(
    menu: PopupMenu,
    id: TabId,
    can_split: bool,
    is_pinned: bool,
    owner: WeakEntity<Workspace>,
) -> PopupMenu {
    let pin = owner.clone();
    let duplicate = owner.clone();
    let duplicate_split = owner.clone();
    let split_right = owner.clone();
    let split_down = owner.clone();
    let others = owner.clone();
    let pin_label = if is_pinned {
        tr!("collab_tools_ui.tab.unpin")
    } else {
        tr!("collab_tools_ui.tab.pin")
    };
    menu.item(PopupMenuItem::new(pin_label).on_click(move |_, _, cx| {
        if let Some(ws) = pin.upgrade() {
            ws.update(cx, |ws, cx| ws.toggle_pin_tab(id, cx));
        }
    }))
    .separator()
    .item(
        PopupMenuItem::new(tr!("tab.menu_duplicate")).on_click(move |_, window, cx| {
            if let Some(ws) = duplicate.upgrade() {
                ws.update(cx, |ws, cx| {
                    if let Some(ix) = ws.tab_index(id, cx) {
                        ws.duplicate_tab(ix, window, cx);
                    }
                });
            }
        }),
    )
    .item(
        PopupMenuItem::new(tr!("tab.menu_duplicate_split_right")).on_click(move |_, window, cx| {
            if let Some(ws) = duplicate_split.upgrade() {
                ws.update(cx, |ws, cx| {
                    ws.duplicate_tab_to_split(id, Placement::Right, window, cx)
                });
            }
        }),
    )
    .separator()
    .item(
        PopupMenuItem::new(tr!("tab.menu_split_right"))
            .disabled(!can_split)
            .on_click(move |_, window, cx| {
                if let Some(ws) = split_right.upgrade() {
                    ws.update(cx, |ws, cx| ws.split_tab(id, Placement::Right, window, cx));
                }
            }),
    )
    .item(
        PopupMenuItem::new(tr!("tab.menu_split_down"))
            .disabled(!can_split)
            .on_click(move |_, window, cx| {
                if let Some(ws) = split_down.upgrade() {
                    ws.update(cx, |ws, cx| ws.split_tab(id, Placement::Bottom, window, cx));
                }
            }),
    )
    .separator()
    .item(
        PopupMenuItem::new(tr!("tab.menu_close_others")).on_click(move |_, window, cx| {
            if let Some(ws) = others.upgrade() {
                ws.update(cx, |ws, cx| {
                    if let Some(ix) = ws.tab_index(id, cx) {
                        ws.close_other_tabs(ix, window, cx);
                    }
                });
            }
        }),
    )
    .item(
        PopupMenuItem::new(tr!("tab.menu_close_all")).on_click(move |_, window, cx| {
            if let Some(ws) = owner.upgrade() {
                ws.update(cx, |ws, cx| ws.close_all_tabs(window, cx));
            }
        }),
    )
}

/// 渲染一个标签需要的全部信息，从各 Tab 实体里一次性读出来。
struct TabMeta {
    id: TabId,
    panel_id: PanelId,
    badge: RequestBadge,
    title: SharedString,
    title_is_url: bool,
    tooltip: SharedString,
    dirty: bool,
    pinned: bool,
    from_history: bool,
    selected: bool,
    /// Position within the primary strip (a drop on this tab inserts at it).
    ix: usize,
    draggable: bool,
}

/// 行数在 1 与 [`MAX_TAB_ROWS`] 之间切换。
pub fn next_tab_rows(current: u8) -> u8 {
    if current > 1 { 1 } else { MAX_TAB_ROWS }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn per_row_falls_back_to_one_before_the_first_layout() {
        // 首帧还没量到宽度，全部标签当作一页；下一帧量到真实宽度后自动修正
        assert_eq!(tabs_per_row(0.), 1);
        assert_eq!(tabs_per_page(0., 3), 3);
        // 比一个标签还窄也至少放一个，否则 per_page 为 0、页数除零
        assert_eq!(tabs_per_row(120.), 1);
    }

    #[test]
    fn per_row_divides_the_available_width() {
        assert_eq!(tabs_per_row(TAB_WIDTH), 1);
        assert_eq!(tabs_per_row(TAB_WIDTH * 3.), 3);
        // 差一点点装不下第四个，就只算三个
        assert_eq!(tabs_per_row(TAB_WIDTH * 4. - 1.), 3);
        assert_eq!(tabs_per_page(TAB_WIDTH * 4., 3), 12);
    }

    #[test]
    fn paged_rows_height_adds_row_gaps_between_rows() {
        assert_eq!(paged_rows_height(1), 36.);
        assert_eq!(paged_rows_height(3), 3. * 36. + 2. * 4.);
        // 0 行按 1 行算，不会得出负高度
        assert_eq!(paged_rows_height(0), 36.);
    }

    #[test]
    fn grid_tabs_split_the_width_evenly_minus_column_gaps() {
        assert_eq!(grid_tab_width(1000., 4), (1000. - 3. * 4.) / 4.);
        assert_eq!(grid_tab_width(200., 1), 200.);
        // 首帧还没量到宽度：不出负数
        assert_eq!(grid_tab_width(0., 3), 0.);
    }

    #[test]
    fn scroll_page_follows_the_scroll_offset() {
        // 不溢出：只有一页
        assert_eq!(scroll_page(0., 0., 800.), (0, 1));
        // 内容 2000、可视 800：三页
        assert_eq!(scroll_page(0., 1200., 800.), (0, 3));
        assert_eq!(scroll_page(-800., 1200., 800.), (1, 3));
        // 滚到底一定是最后一页，哪怕最后一屏不满一页
        assert_eq!(scroll_page(-1200., 1200., 800.), (2, 3));
        // 首帧还没量到可视宽度
        assert_eq!(scroll_page(0., 100., 0.), (0, 1));
    }

    #[test]
    fn page_count_never_reports_zero_pages() {
        // 空标签栏不存在，但页数是除法结果，得挡住 0 免得 `pages - 1` 下溢
        assert_eq!(page_count(0, 12), 1);
        assert_eq!(page_count(1, 12), 1);
        assert_eq!(page_count(12, 12), 1);
        assert_eq!(page_count(13, 12), 2);
        assert_eq!(page_count(24, 12), 2);
        assert_eq!(page_count(25, 12), 3);
        // per_page 为 0 时不能除零
        assert_eq!(page_count(5, 0), 5);
    }

    #[test]
    fn rows_toggle_flips_between_one_and_the_maximum() {
        assert_eq!(next_tab_rows(1), MAX_TAB_ROWS);
        assert_eq!(next_tab_rows(MAX_TAB_ROWS), 1);
        // 越界值一律当多行处理，切回单行
        assert_eq!(next_tab_rows(9), 1);
    }

    #[test]
    fn env_label_truncates_only_past_the_limit() {
        assert_eq!(truncate_env_label("dev").as_ref(), "dev");
        let exactly = "a".repeat(ENV_LABEL_MAX_CHARS);
        assert_eq!(truncate_env_label(&exactly).as_ref(), exactly);
        let long = "a".repeat(ENV_LABEL_MAX_CHARS + 5);
        let got = truncate_env_label(&long);
        assert_eq!(
            got.chars().count(),
            ENV_LABEL_MAX_CHARS + 1,
            "截断内容 + 一个省略号"
        );
        assert!(got.ends_with('…'));
    }
}
