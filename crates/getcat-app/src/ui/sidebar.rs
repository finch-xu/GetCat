//! 左侧栏 = 固定图标栏 + 可展开的功能面板。
//!
//! - **图标栏**（48 px，始终可见、从不移动）：顶部 logo，下面每个图标代表一个功能
//!   （目前只有「已保存请求」），底部是主题切换（一个按钮三种图标）与设置。
//! - **面板**（可拖宽）：点某个功能图标展开，顶部显示该功能的名字，下面是内容；
//!   再点同一个图标（或顶部的收起按钮、⌘B）收起。「已保存请求」是一棵可多级嵌套的
//!   文件夹树（`collections.json`），文件夹可折叠，请求与文件夹都能拖动。
//!
//! 没有用 gpui-component 的 `Sidebar`：它要求子项实现 `SidebarItem`（菜单式），
//! 而这里的列表是 `uniform_list` 虚拟化 + 每行带删除按钮，自绘更贴合。

use std::rc::Rc;

use gpui_kit::component::{
    ActiveTheme, Icon, IconName, Selectable, Sizable, ThemeStyled as _,
    button::{Button, ButtonVariants},
    h_flex,
    input::Input,
    kbd::Kbd,
    menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenuItem},
    scroll::Scrollbar,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use getcat_core::history::{HistoryEnvFilter, HistoryProtocol, HistorySource, HistoryStatusGroup};
use getcat_core::model::{SavedRequest, ThemePref, Ulid};

use crate::assets::{ICON_HISTORY, logo_mini_path};
use crate::brand::APP_NAME;
use crate::i18n::tr;
use crate::state::collections;
use crate::state::folder_tree::{self, TreeRow};
use crate::state::request_tab::SendPulse;
use crate::state::request_tab::tab_title;
use crate::state::workspace::{
    FolderNameTarget, HistoryViewMode, MAX_INLINE_RUNNING, RunningActivity, SidebarSection,
    Workspace,
};
use crate::templates::{self, TemplateGroup};
use crate::ui::text::theme_label;
use crate::ui::variables_sheet::SheetScope;
use crate::ui::{
    LOGO_WIGGLE_DURATION, badge_color, card, format_duration, format_elapsed_clock,
    format_history_time, logo_wiggle_offset, method_color, status_color,
};
use crate::{OpenClearHistory, OpenHistory, OpenSettings, SaveRequest, ToggleSidebar};

/// 列表行高：布局用 `h_11()`（2.75 rem），默认 rem 下等于 44 px；
/// 测试按这个像素值核对 uniform_list 的内容高度。
#[cfg(test)]
pub const SAVED_ROW_HEIGHT: f32 = 44.;

fn theme_icon(pref: ThemePref) -> IconName {
    match pref {
        ThemePref::System => IconName::Palette,
        ThemePref::Light => IconName::Sun,
        ThemePref::Dark => IconName::Moon,
    }
}

/// 图标栏顶部的 logo。每次发出请求（[`SendPulse`] 加一）就在原位左右晃两下再停住，
/// 像被抓娃娃机拎起来那一下——画布「动效规范」里唯一的彩蛋。动画 id 带上计数，
/// 下一次发送换一个 id 即从头重放；位图不能旋转，所以用水平位移代替摆动。
/// 还没发过请求、或系统打开了「减弱动态效果」时不包动画。
fn render_logo(cx: &App) -> AnyElement {
    // 26 px 是 logo 的显示尺寸：设计指南允许的像素例外
    let logo = img(logo_mini_path(cx.theme().is_dark()))
        .size(px(26.))
        .flex_none()
        .relative();
    let pulse = cx.try_global::<SendPulse>().map_or(0, |p| p.0);
    if pulse == 0 || cx.reduce_motion() {
        return logo.into_any_element();
    }
    logo.with_animation(
        ("logo-wiggle", pulse as usize),
        Animation::new(LOGO_WIGGLE_DURATION),
        |logo, delta| logo.left(px(logo_wiggle_offset(delta))),
    )
    .into_any_element()
}

impl SidebarSection {
    pub fn title(self) -> SharedString {
        match self {
            SidebarSection::Saved => tr!("sidebar.saved.title"),
            SidebarSection::History => tr!("sidebar.history.title"),
            SidebarSection::Templates => tr!("sidebar.templates.title"),
        }
    }

    fn icon(self) -> Icon {
        match self {
            SidebarSection::Saved => Icon::new(IconName::Inbox),
            SidebarSection::History => Icon::empty().path(ICON_HISTORY),
            SidebarSection::Templates => Icon::new(IconName::LayoutDashboard),
        }
    }
}

impl Workspace {
    /// 固定图标栏。
    pub fn render_sidebar_rail(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme();
        let expanded = !self.sidebar_collapsed();
        let current = self.sidebar_section();
        let saved_count = self.saved().len();
        let history_count = self.history().len();
        let running_count = self.running_activity_count(cx);
        v_flex()
            .id("sidebar-rail")
            .role(Role::Group)
            .aria_label(tr!("sidebar.rail_aria"))
            // 48 px：与 gpui-component `Sidebar` 的折叠宽度一致
            .w_12()
            .h_full()
            .flex_none()
            .items_center()
            .py_2()
            .gap_1()
            // 与标题栏、卡片间的缝同属窗口底，不画分隔线（2026-10 重设计）
            .bg(cx.theme().sidebar)
            .child(
                div()
                    .id("logo")
                    .size_9()
                    .flex()
                    .items_center()
                    .justify_center()
                    .tooltip(|window, cx| {
                        gpui_kit::component::tooltip::Tooltip::new(APP_NAME).build(window, cx)
                    })
                    .child(render_logo(cx)),
            )
            .child(
                // 1 px 细线是物理边界，宽度走 rem 刻度
                div().h(px(1.)).w_6().my_1().bg(cx.theme().sidebar_border),
            )
            .children(SidebarSection::ALL.iter().map(|section| {
                let section = *section;
                let mut tooltip: SharedString = match (section, saved_count, history_count) {
                    (SidebarSection::Saved, n, _) if n > 0 => {
                        tr!("sidebar.saved.title_with_count", count = n)
                    }
                    (SidebarSection::History, _, n) if n > 0 => {
                        tr!("sidebar.history.title_with_count", count = n)
                    }
                    _ => section.title(),
                };
                let show_running = section == SidebarSection::History && running_count > 0;
                if show_running {
                    tooltip = format!(
                        "{tooltip} \u{b7} {}",
                        tr!(
                            "sidebar.history.running_badge_tooltip",
                            count = running_count
                        )
                    )
                    .into();
                }
                let button = Button::new(("rail-section", section as usize))
                    .ghost()
                    .selected(expanded && current == section)
                    .icon(section.icon().size_4())
                    .accessibility_label(tooltip.clone())
                    .on_click(
                        cx.listener(move |this, _, _, cx| this.open_sidebar_section(section, cx)),
                    );
                let button = if section == SidebarSection::History {
                    button.tooltip_with_action(tooltip, &OpenHistory, None)
                } else {
                    button.tooltip(tooltip)
                };
                div().relative().child(button).when(show_running, |d| {
                    d.child(
                        div()
                            .absolute()
                            .top_1()
                            .right_1()
                            .size_2()
                            .rounded_full_style(cx)
                            .bg(cx.theme().success),
                    )
                })
            }))
            .child(div().flex_1())
            .child(
                Button::new("rail-workspaces")
                    .ghost()
                    .icon(Icon::new(IconName::Folder).size_4())
                    .accessibility_label(tr!("workspaces.title"))
                    .tooltip(tr!("workspaces.title"))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.open_workspaces_dialog(window, cx);
                    })),
            )
            .child(
                Button::new("rail-theme")
                    .ghost()
                    .icon(Icon::new(theme_icon(theme)).size_4())
                    .tooltip(tr!("sidebar.theme_tooltip", theme = theme_label(theme)))
                    .on_click(cx.listener(|this, _, window, cx| this.cycle_theme(window, cx))),
            )
            .child(
                Button::new("rail-settings")
                    .ghost()
                    .icon(Icon::new(IconName::Settings).size_4())
                    .tooltip_with_action(tr!("sidebar.settings"), &OpenSettings, None)
                    .on_click(cx.listener(|this, _, window, cx| this.open_settings(window, cx))),
            )
    }

    /// Compact workspace switcher bar shown at the top of the expanded sidebar panel.
    fn render_workspace_bar(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let h = crate::state::workspaces::handle(cx)?;
        let active = h.registry.active()?.clone();
        let entries = h.registry.workspaces.clone();
        let branch = h.git_branch.clone();
        let has_remote_sync = matches!(
            active.sync,
            getcat_core::workspace::WorkspaceSyncConfig::Remote(_)
        );
        let conflict_count = h.load_errors.iter().filter(|e| e.is_git_conflict).count();
        let policy_bad = matches!(
            h.policy_verification,
            getcat_core::workspace::PolicyVerification::Invalid(_)
        );
        let ws_entity = cx.entity().downgrade();
        let ws_manage = ws_entity.clone();
        let ws_sync = ws_entity.clone();

        let mut label = active.name.clone();
        if let Some(ref b) = branch {
            label.push_str(&format!(" ({b})"));
        }

        Some(
            v_flex()
                .flex_none()
                .border_b_1()
                .border_color(cx.theme().border)
                .px_3()
                .py_1p5()
                .gap_1()
                .child(
                    h_flex()
                        .gap_1()
                        .items_center()
                        .child(
                            Button::new("sidebar-workspace-switcher")
                                .ghost()
                                .xsmall()
                                .flex_1()
                                .min_w_0()
                                .icon(Icon::new(IconName::Folder).size_3())
                                .label(label)
                                .accessibility_label(tr!("workspaces.switcher_aria"))
                                .dropdown_menu(move |menu, _, _| {
                                    let mut menu = menu;
                                    for entry in &entries {
                                        let id = entry.local_state_id;
                                        let name = entry.name.clone();
                                        let is_cur = id == active.local_state_id;
                                        let target_ws = ws_entity.clone();
                                        menu = menu.item(
                                            PopupMenuItem::new(name).checked(is_cur).on_click(
                                                move |_, window, cx| {
                                                    if let Some(ws) = target_ws.upgrade() {
                                                        crate::state::workspaces::switch_to(
                                                            id, ws, window, cx,
                                                        );
                                                    }
                                                },
                                            ),
                                        );
                                    }
                                    let manage_ws = ws_manage.clone();
                                    menu.separator().item(
                                        PopupMenuItem::new(tr!("workspaces.manage")).on_click(
                                            move |_, window, cx| {
                                                if let Some(ws) = manage_ws.upgrade() {
                                                    crate::ui::workspace_dialog::open_workspaces_dialog(
                                                        ws,
                                                        crate::ui::workspace_dialog::WorkspaceDialogTab::List,
                                                        window,
                                                        cx,
                                                    );
                                                }
                                            },
                                        ),
                                    )
                                }),
                        )
                        .when(has_remote_sync, |row| {
                            row.child(
                                Button::new("sidebar-ws-sync")
                                    .ghost()
                                    .xsmall()
                                    .icon(Icon::new(IconName::Redo2).size_3())
                                    .accessibility_label(tr!("workspaces.sync_now"))
                                    .tooltip(tr!("workspaces.sync_now"))
                                    .on_click(move |_, window, cx| {
                                        if let Some(ws) = ws_sync.upgrade() {
                                            crate::state::workspaces::trigger_remote_sync(
                                                ws, window, cx,
                                            );
                                        }
                                    }),
                            )
                        }),
                )
                .when(conflict_count > 0, |col| {
                    col.child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().warning)
                            .child(tr!("workspaces.git_conflict_banner", count = conflict_count)),
                    )
                })
                .when(policy_bad, |col| {
                    col.child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().danger)
                            .child(tr!("workspaces.policy_tampered", detail = "ML-DSA-65")),
                    )
                })
                .into_any_element(),
        )
    }

    /// 展开的功能面板：标题行 + 当前功能的内容。
    pub fn render_sidebar(&self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let section = self.sidebar_section();
        v_flex()
            .id("sidebar-panel")
            .role(Role::Group)
            .aria_label(section.title())
            // 测试用锚点：回归测试量的是渲染后的实际宽度（ResizableState::sizes
            // 反映不出 flex 收缩），非测试构建下这是内联空操作
            .debug_selector(|| "sidebar-panel".into())
            .size_full()
            // 面板本体是一张卡片，与请求 / 响应卡片同款；外层这圈内边距就是卡片之间的缝。
            // 内边距放在 `#sidebar-panel` 里面而不是外面：回归测试量的是这一层的渲染宽度。
            .pr_3()
            .pb_3()
            .child(
                card(cx)
                    .flex()
                    .flex_col()
                    .child(self.render_sidebar_body(window, cx)),
            )
    }

    /// 卡片里的内容：工作区切换条 + 标题行 + 当前功能的列表。
    fn render_sidebar_body(&self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let section = self.sidebar_section();
        let show_clear_history = section == SidebarSection::History && !self.history().is_empty();
        let show_new_folder = section == SidebarSection::Saved;
        let ws_bar = self.render_workspace_bar(cx);
        v_flex()
            .size_full()
            .children(ws_bar)
            .child(
                h_flex()
                    .h_10()
                    .flex_none()
                    .pl_4()
                    .pr_2()
                    .gap_2()
                    .items_center()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(cx.theme().sidebar_foreground)
                            .truncate()
                            .child(section.title()),
                    )
                    .when(show_new_folder, |h| {
                        h.child(
                            Button::new("new-folder")
                                .ghost()
                                .xsmall()
                                .icon(Icon::new(IconName::Plus).size_4())
                                .accessibility_label(tr!("sidebar.saved.new_folder"))
                                .tooltip(tr!("sidebar.saved.new_folder"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.prompt_folder_name(
                                        FolderNameTarget::New { parent: None },
                                        window,
                                        cx,
                                    )
                                })),
                        )
                    })
                    .when(show_clear_history, |h| {
                        h.child(
                            Button::new("clear-history")
                                .ghost()
                                .xsmall()
                                .icon(Icon::new(IconName::Delete).size_4())
                                .accessibility_label(tr!("sidebar.history.clear_all"))
                                .tooltip_with_action(
                                    tr!("sidebar.history.clear_all"),
                                    &OpenClearHistory,
                                    None,
                                )
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.open_clear_history_dialog(window, cx)
                                })),
                        )
                    })
                    .child(
                        Button::new("collapse-sidebar")
                            .ghost()
                            .xsmall()
                            .icon(Icon::new(IconName::PanelLeftClose).size_4())
                            .tooltip_with_action(tr!("sidebar.collapse"), &ToggleSidebar, None)
                            .on_click(cx.listener(|this, _, _, cx| this.toggle_sidebar(cx))),
                    ),
            )
            .child(match section {
                SidebarSection::Saved => self.render_saved_list(window, cx),
                SidebarSection::History => self.render_history_list(cx),
                SidebarSection::Templates => self.render_template_list(cx),
            })
    }

    /// History panel: running items on top (a collection run is one aggregate row), history below,
    /// in one column. With many running items the "All" view folds the overflow into "View all"
    /// so the history never gets squeezed out and nothing needs a nested scroll box.
    fn render_history_list(&self, cx: &mut Context<Self>) -> AnyElement {
        let running = self.running_activities(cx);
        let running_count = running.len();
        let view = self.history_view();
        let mut col = v_flex().flex_1().min_h_0();
        if running_count > 0 || view != HistoryViewMode::All {
            col = col.child(self.render_history_switcher(running_count, view, cx));
        }
        match view {
            HistoryViewMode::Running => col = col.child(self.render_running_full(&running, cx)),
            HistoryViewMode::All if running_count > 0 => {
                col = col.child(self.render_running_inline(&running, cx))
            }
            _ => {}
        }
        if view != HistoryViewMode::Running {
            col = col.child(self.render_history_entries(cx));
        }
        col.into_any_element()
    }

    fn render_history_switcher(
        &self,
        running_count: usize,
        view: HistoryViewMode,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let modes = [
            (HistoryViewMode::All, tr!("sidebar.history.view_all")),
            (
                HistoryViewMode::Running,
                tr!("sidebar.history.view_running", count = running_count),
            ),
            (
                HistoryViewMode::History,
                tr!("sidebar.history.view_history"),
            ),
        ];
        h_flex()
            .flex_none()
            .px_2()
            .pb_2()
            .gap_1()
            .children(modes.into_iter().enumerate().map(|(i, (mode, label))| {
                Button::new(("history-view", i))
                    .ghost()
                    .xsmall()
                    .selected(view == mode)
                    .label(label.clone())
                    .accessibility_label(label)
                    .on_click(cx.listener(move |this, _, _, cx| this.set_history_view(mode, cx)))
            }))
    }

    fn render_running_header(&self, count: usize, cx: &mut Context<Self>) -> impl IntoElement {
        h_flex()
            .flex_none()
            .px_4()
            .pb_1()
            .gap_2()
            .items_center()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(cx.theme().muted_foreground)
                    .child(tr!("sidebar.history.running_header", count = count)),
            )
            .when(count > 1, |h| {
                h.child(
                    Button::new("running-stop-all")
                        .ghost()
                        .xsmall()
                        .label(tr!("sidebar.history.stop_all"))
                        .on_click(cx.listener(|this, _, _, cx| this.stop_all_running(cx))),
                )
            })
    }

    fn render_running_inline(
        &self,
        running: &[RunningActivity],
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let weak = cx.entity().downgrade();
        let total = running.len();
        let more = total.saturating_sub(MAX_INLINE_RUNNING);
        let more_row =
            (more > 0).then(|| {
                div()
                    .id("running-more")
                    .mx_2()
                    .px_2()
                    .py_1()
                    .rounded(cx.theme().radius)
                    .text_xs()
                    .text_color(cx.theme().primary)
                    .cursor_pointer()
                    .hover(|s| s.bg(cx.theme().list_hover))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.set_history_view(HistoryViewMode::Running, cx)
                    }))
                    .child(tr!("sidebar.history.running_more", count = more))
            });
        let rows: Vec<AnyElement> = running
            .iter()
            .take(MAX_INLINE_RUNNING)
            .enumerate()
            .map(|(ix, a)| running_row(ix, a, &weak, cx))
            .collect();
        v_flex()
            .flex_none()
            .child(self.render_running_header(total, cx))
            .children(rows)
            .children(more_row)
            .child(div().h(px(1.)).mx_3().my_1p5().bg(cx.theme().border))
            .into_any_element()
    }

    fn render_running_full(
        &self,
        running: &[RunningActivity],
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if running.is_empty() {
            return v_flex()
                .flex_1()
                .items_center()
                .justify_center()
                .gap_2()
                .px_4()
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .child(tr!("sidebar.history.running_empty"))
                .child(
                    Button::new("running-back")
                        .outline()
                        .xsmall()
                        .label(tr!("sidebar.history.view_all"))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.set_history_view(HistoryViewMode::All, cx)
                        })),
                )
                .into_any_element();
        }
        let weak = cx.entity().downgrade();
        let rows: Vec<AnyElement> = running
            .iter()
            .enumerate()
            .map(|(ix, a)| running_row(ix, a, &weak, cx))
            .collect();
        v_flex()
            .flex_1()
            .min_h_0()
            .child(self.render_running_header(running.len(), cx))
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .child(
                        v_flex()
                            .id("running-list")
                            .size_full()
                            .overflow_y_scroll()
                            .track_scroll(self.running_scroll())
                            .pb_2()
                            .children(rows),
                    )
                    .child(Scrollbar::vertical(self.running_scroll())),
            )
            .into_any_element()
    }

    /// The history proper: search box + filter toggle, the (collapsible) filter bar and the
    /// virtualized list. `uniform_list` renders O(visible rows) per frame.
    fn render_history_entries(&self, cx: &mut Context<Self>) -> AnyElement {
        if self.history().is_empty() {
            return v_flex()
                .flex_1()
                .items_center()
                .justify_center()
                .gap_1()
                .px_4()
                .text_sm()
                .text_center()
                .text_color(cx.theme().muted_foreground)
                .child(tr!("sidebar.history.empty_title"))
                .child(div().text_xs().child(tr!("sidebar.history.empty_hint")))
                .into_any_element();
        }
        let active_filters = self.history_filter().active_count();
        let filters_open = self.history_filters_open();
        let search = h_flex()
            .flex_none()
            .px_2()
            .pb_2()
            .gap_1()
            .items_center()
            .child(
                div().flex_1().min_w_0().child(
                    Input::new(&self.history_search)
                        .small()
                        .cleanable(true)
                        .prefix(
                            Icon::new(IconName::Search)
                                .size_4()
                                .text_color(cx.theme().muted_foreground),
                        )
                        .aria_label(tr!("sidebar.history.search_aria")),
                ),
            )
            .child(
                Button::new("history-filter-toggle")
                    .ghost()
                    .small()
                    .selected(filters_open || active_filters > 0)
                    .icon(Icon::new(gpui_kit::assets::IconName::Funnel).size_4())
                    .when(active_filters > 0, |b| b.label(active_filters.to_string()))
                    .accessibility_label(tr!("sidebar.history.filter_toggle"))
                    .tooltip(tr!("sidebar.history.filter_toggle"))
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_history_filters(cx))),
            );
        let filter_bar = filters_open.then(|| self.render_history_filter_bar(active_filters, cx));
        let visible = self.visible_history_indices();
        if visible.is_empty() {
            return v_flex()
                .flex_1()
                .min_h_0()
                .child(search)
                .children(filter_bar)
                .child(
                    v_flex()
                        .flex_1()
                        .items_center()
                        .justify_center()
                        .gap_1()
                        .px_4()
                        .text_sm()
                        .text_center()
                        .text_color(cx.theme().muted_foreground)
                        .child(tr!("sidebar.history.no_match"))
                        .child(div().text_xs().child(tr!("sidebar.history.search_hint"))),
                )
                .into_any_element();
        }
        let history = self.history_rc();
        let weak = cx.entity().downgrade();
        let mark = self.compare_mark;
        let now = getcat_core::model::now_ms();
        let list =
            uniform_list("history-list", visible.len(), move |range, _window, cx| {
                let hover_bg = cx.theme().list_hover;
                let muted = cx.theme().muted_foreground;
                let danger = cx.theme().danger;
                let primary = cx.theme().primary;
                let chip_bg = cx.theme().secondary;
                let radius = cx.theme().radius;
                range
                    .map(|ix| {
                        let entry = &history[visible[ix]];
                        let id = entry.id;
                        let badge = entry.draft.badge();
                        let badge_label: SharedString = match HistoryProtocol::classify(entry) {
                            HistoryProtocol::Sse => "SSE".into(),
                            HistoryProtocol::GraphQl => "GQL".into(),
                            _ => badge.label().into(),
                        };
                        let url = entry.draft.url.clone();
                        let display_url = if url.is_empty() {
                            tab_title(&url)
                        } else {
                            SharedString::from(url.clone())
                        };
                        let title = entry
                            .saved_name
                            .clone()
                            .map(SharedString::from)
                            .unwrap_or_else(|| display_url.clone());
                        let duration =
                            format_duration(std::time::Duration::from_millis(entry.duration_ms));
                        let status = entry.status;
                        let (time_label, time_full) = format_history_time(entry.timestamp, now);
                        let env_name = entry.env_name.clone();
                        let saved_id = entry.saved_id;
                        let is_saved = saved_id.is_some();
                        let open = weak.clone();
                        let delete = weak.clone();
                        let menu_ws = weak.clone();
                        let has_body = entry.response.as_ref().is_some_and(|r| r.body_file);

                        div().h(rems(3.5)).w_full().py_0p5().child(
                        h_flex()
                            .id(("history-row", ix))
                            .size_full()
                            .px_2()
                            .gap_2()
                            .items_center()
                            .rounded(radius)
                            .hover(|style| style.bg(hover_bg))
                            .aria_label(tr!(
                                "sidebar.history.row_aria",
                                method = badge.label(),
                                url = display_url.clone()
                            ))
                            .on_click(move |_, window, cx| {
                                if let Some(ws) = open.upgrade() {
                                    ws.update(cx, |ws, cx| ws.open_history_entry(id, window, cx));
                                }
                            })
                            .child(
                                div()
                                    .w_12()
                                    .flex_none()
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(badge_color(badge, cx))
                                    .child(badge_label),
                            )
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .gap_0p5()
                                    .child(
                                        h_flex()
                                            .gap_2()
                                            .items_center()
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .text_sm()
                                                    .truncate()
                                                    .child(title),
                                            )
                                            .child(
                                                div()
                                                    .id(("history-time", ix))
                                                    .flex_none()
                                                    .text_xs()
                                                    .text_color(muted)
                                                    .tooltip(move |window, cx| {
                                                        gpui_kit::component::tooltip::Tooltip::new(
                                                            time_full.clone(),
                                                        )
                                                        .build(window, cx)
                                                    })
                                                    .child(time_label),
                                            ),
                                    )
                                    .child(
                                        h_flex()
                                            .gap_2()
                                            .items_center()
                                            .text_xs()
                                            .child(match status {
                                                Some(code) => div()
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(status_color(code, cx))
                                                    .child(code.to_string()),
                                                None => div()
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(danger)
                                                    .child(tr!("sidebar.history.failed")),
                                            })
                                            .child(div().text_color(muted).child(duration))
                                            .when_some(env_name, |h, name| {
                                                h.child(
                                                    div()
                                                        .min_w_0()
                                                        .max_w_20()
                                                        .truncate()
                                                        .px_1()
                                                        .rounded(radius)
                                                        .bg(chip_bg)
                                                        .text_color(muted)
                                                        .child(name),
                                                )
                                            })
                                            .child(if is_saved {
                                                h_flex()
                                                    .flex_none()
                                                    .gap_0p5()
                                                    .items_center()
                                                    .px_1()
                                                    .rounded(radius)
                                                    .bg(primary.opacity(0.12))
                                                    .text_color(primary)
                                                    .child(
                                                        Icon::new(
                                                            gpui_kit::assets::IconName::Bookmark,
                                                        )
                                                        .size_3(),
                                                    )
                                                    .child(tr!("sidebar.history.source_saved"))
                                            } else {
                                                h_flex()
                                                    .flex_none()
                                                    .px_1()
                                                    .rounded(radius)
                                                    .text_color(muted)
                                                    .child(tr!("sidebar.history.source_temp"))
                                            }),
                                    ),
                            )
                            .child(
                                Button::new(("history-delete", ix))
                                    .ghost()
                                    .xsmall()
                                    .icon(IconName::Close)
                                    .accessibility_label(tr!("sidebar.history.delete"))
                                    .tooltip(tr!("sidebar.history.delete"))
                                    .on_click(move |_, _, cx| {
                                        cx.stop_propagation();
                                        if let Some(ws) = delete.upgrade() {
                                            ws.update(cx, |ws, cx| ws.delete_history_entry(id, cx));
                                        }
                                    }),
                            )
                            .context_menu(move |menu, _, cx| {
                                let open = menu_ws.clone();
                                let save = menu_ws.clone();
                                let delete = menu_ws.clone();
                                let with_current = menu_ws.clone();
                                let mark_ws = menu_ws.clone();
                                let with_marked = menu_ws.clone();
                                let reveal = menu_ws.clone();
                                let saved_target = saved_id.filter(|sid| {
                                    menu_ws.upgrade().is_some_and(|ws| {
                                        ws.read(cx).saved().iter().any(|r| r.id == *sid)
                                    })
                                });
                                let can_pair = has_body && mark.is_some_and(|m| m != id);
                                let menu = menu
                                    .item(
                                        PopupMenuItem::new(tr!("sidebar.history.menu_open"))
                                            .on_click(move |_, window, cx| {
                                                if let Some(ws) = open.upgrade() {
                                                    ws.update(cx, |ws, cx| {
                                                        ws.open_history_entry(id, window, cx)
                                                    });
                                                }
                                            }),
                                    )
                                    .item(
                                        PopupMenuItem::new(tr!("sidebar.history.menu_save"))
                                            .on_click(move |_, window, cx| {
                                                if let Some(ws) = save.upgrade() {
                                                    ws.update(cx, |ws, cx| {
                                                        ws.save_history_entry(id, window, cx)
                                                    });
                                                }
                                            }),
                                    );
                                let menu = match saved_target {
                                    Some(sid) => menu.item(
                                        PopupMenuItem::new(tr!("sidebar.history.menu_reveal_saved"))
                                            .on_click(move |_, _, cx| {
                                                if let Some(ws) = reveal.upgrade() {
                                                    ws.update(cx, |ws, cx| {
                                                        ws.open_sidebar_section(
                                                            SidebarSection::Saved,
                                                            cx,
                                                        );
                                                        ws.reveal_saved(sid, cx);
                                                    });
                                                }
                                            }),
                                    ),
                                    None => menu,
                                };
                                menu.separator()
                                    .item(
                                        PopupMenuItem::new(tr!("sidebar.history.compare_current"))
                                            .disabled(!has_body)
                                            .on_click(move |_, window, cx| {
                                                if let Some(ws) = with_current.upgrade() {
                                                    ws.update(cx, |ws, cx| {
                                                        ws.compare_history_with_current(
                                                            id, window, cx,
                                                        )
                                                    });
                                                }
                                            }),
                                    )
                                    .item(
                                        PopupMenuItem::new(tr!("sidebar.history.compare_mark"))
                                            .disabled(!has_body)
                                            .on_click(move |_, _, cx| {
                                                if let Some(ws) = mark_ws.upgrade() {
                                                    ws.update(cx, |ws, cx| {
                                                        ws.mark_history_for_compare(id, cx)
                                                    });
                                                }
                                            }),
                                    )
                                    .item(
                                        PopupMenuItem::new(tr!("sidebar.history.compare_marked"))
                                            .disabled(!can_pair)
                                            .on_click(move |_, window, cx| {
                                                if let Some(ws) = with_marked.upgrade() {
                                                    ws.update(cx, |ws, cx| {
                                                        ws.compare_history_with_marked(
                                                            id, window, cx,
                                                        )
                                                    });
                                                }
                                            }),
                                    )
                                    .separator()
                                    .item(
                                        PopupMenuItem::new(tr!("sidebar.history.delete")).on_click(
                                            move |_, _, cx| {
                                                if let Some(ws) = delete.upgrade() {
                                                    ws.update(cx, |ws, cx| {
                                                        ws.delete_history_entry(id, cx)
                                                    });
                                                }
                                            },
                                        ),
                                    )
                            }),
                    )
                    })
                    .collect()
            })
            .size_full()
            .track_scroll(self.history_scroll());

        v_flex()
            .flex_1()
            .min_h_0()
            .child(search)
            .children(filter_bar)
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .px_2()
                    .pb_2()
                    .child(list)
                    .child(Scrollbar::vertical(self.history_scroll())),
            )
            .into_any_element()
    }

    /// Protocol / environment / source / status dropdowns (shown under the search box).
    fn render_history_filter_bar(
        &self,
        active_filters: usize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let weak = cx.entity().downgrade();
        let filter = self.history_filter();
        let protocol_filter = filter.protocol;
        let env_filter = filter.env.clone();
        let source_filter = filter.source;
        let status_filter = filter.status;

        let protocol_label_text = protocol_filter
            .map(protocol_label)
            .unwrap_or_else(|| tr!("sidebar.history.filter_protocol"));
        let env_label_text: SharedString = match &env_filter {
            HistoryEnvFilter::Any => tr!("sidebar.history.filter_env"),
            HistoryEnvFilter::None => tr!("sidebar.history.filter_env_none"),
            HistoryEnvFilter::Named(n) => n.clone().into(),
        };
        let source_label_text = match source_filter {
            Some(HistorySource::Saved) => tr!("sidebar.history.filter_saved"),
            Some(HistorySource::Temporary) => tr!("sidebar.history.filter_temp"),
            None => tr!("sidebar.history.filter_source"),
        };
        let status_label_text = match status_filter {
            Some(HistoryStatusGroup::Success) => tr!("sidebar.history.filter_status_ok"),
            Some(HistoryStatusGroup::Error) => tr!("sidebar.history.filter_status_err"),
            None => tr!("sidebar.history.filter_status"),
        };

        let env_ws = weak.clone();
        let env_filter_menu = env_filter.clone();
        h_flex()
            .flex_none()
            .flex_wrap()
            .px_2()
            .pb_2()
            .gap_1()
            .child(filter_dropdown(
                "history-filter-protocol",
                protocol_label_text,
                tr!("sidebar.history.filter_protocol"),
                protocol_filter.is_some(),
                move |_| {
                    let mut items: Vec<(SharedString, bool, FilterAction)> = vec![(
                        tr!("sidebar.history.filter_all"),
                        protocol_filter.is_none(),
                        Rc::new(|ws, cx| ws.set_history_protocol_filter(None, cx)),
                    )];
                    for p in HistoryProtocol::ALL {
                        items.push((
                            protocol_label(p),
                            protocol_filter == Some(p),
                            Rc::new(move |ws, cx| ws.set_history_protocol_filter(Some(p), cx)),
                        ));
                    }
                    items
                },
                weak.clone(),
                cx,
            ))
            .child(filter_dropdown(
                "history-filter-env",
                env_label_text,
                tr!("sidebar.history.filter_env"),
                env_filter != HistoryEnvFilter::Any,
                move |cx| {
                    let mut items: Vec<(SharedString, bool, FilterAction)> = vec![
                        (
                            tr!("sidebar.history.filter_all"),
                            env_filter_menu == HistoryEnvFilter::Any,
                            Rc::new(|ws, cx| ws.set_history_env_filter(HistoryEnvFilter::Any, cx)),
                        ),
                        (
                            tr!("sidebar.history.filter_env_none"),
                            env_filter_menu == HistoryEnvFilter::None,
                            Rc::new(|ws, cx| ws.set_history_env_filter(HistoryEnvFilter::None, cx)),
                        ),
                    ];
                    if let Some(ws) = env_ws.upgrade() {
                        for name in ws.read(cx).history_env_options(cx) {
                            let checked = matches!(
                                &env_filter_menu,
                                HistoryEnvFilter::Named(n) if n.eq_ignore_ascii_case(&name)
                            );
                            let value = name.clone();
                            items.push((
                                SharedString::from(name),
                                checked,
                                Rc::new(move |ws, cx| {
                                    ws.set_history_env_filter(
                                        HistoryEnvFilter::Named(value.clone()),
                                        cx,
                                    )
                                }),
                            ));
                        }
                    }
                    items
                },
                weak.clone(),
                cx,
            ))
            .child(filter_dropdown(
                "history-filter-source",
                source_label_text,
                tr!("sidebar.history.filter_source"),
                source_filter.is_some(),
                move |_| {
                    vec![
                        (
                            tr!("sidebar.history.filter_all"),
                            source_filter.is_none(),
                            Rc::new(|ws, cx| ws.set_history_source_filter(None, cx)),
                        ),
                        (
                            tr!("sidebar.history.filter_saved"),
                            source_filter == Some(HistorySource::Saved),
                            Rc::new(|ws, cx| {
                                ws.set_history_source_filter(Some(HistorySource::Saved), cx)
                            }),
                        ),
                        (
                            tr!("sidebar.history.filter_temp"),
                            source_filter == Some(HistorySource::Temporary),
                            Rc::new(|ws, cx| {
                                ws.set_history_source_filter(Some(HistorySource::Temporary), cx)
                            }),
                        ),
                    ]
                },
                weak.clone(),
                cx,
            ))
            .child(filter_dropdown(
                "history-filter-status",
                status_label_text,
                tr!("sidebar.history.filter_status"),
                status_filter.is_some(),
                move |_| {
                    vec![
                        (
                            tr!("sidebar.history.filter_all"),
                            status_filter.is_none(),
                            Rc::new(|ws, cx| ws.set_history_status_filter(None, cx)),
                        ),
                        (
                            tr!("sidebar.history.filter_status_ok"),
                            status_filter == Some(HistoryStatusGroup::Success),
                            Rc::new(|ws, cx| {
                                ws.set_history_status_filter(Some(HistoryStatusGroup::Success), cx)
                            }),
                        ),
                        (
                            tr!("sidebar.history.filter_status_err"),
                            status_filter == Some(HistoryStatusGroup::Error),
                            Rc::new(|ws, cx| {
                                ws.set_history_status_filter(Some(HistoryStatusGroup::Error), cx)
                            }),
                        ),
                    ]
                },
                weak,
                cx,
            ))
            .when(active_filters > 0, |h| {
                h.child(
                    Button::new("history-filter-reset")
                        .ghost()
                        .xsmall()
                        .label(tr!("sidebar.history.filter_reset"))
                        .on_click(cx.listener(|this, _, _, cx| this.reset_history_filters(cx))),
                )
            })
            .into_any_element()
    }

    /// 模板面板：内置模板是编译期常量、只有几条，用不上 uniform_list 虚拟化，
    /// 直接把「组标题 + 行」平铺成一列。
    fn render_template_list(&self, cx: &mut Context<Self>) -> AnyElement {
        let hover_bg = cx.theme().list_hover;
        let muted = cx.theme().muted_foreground;
        let radius = cx.theme().radius;
        let weak = cx.entity().downgrade();

        let mut items: Vec<AnyElement> = Vec::new();
        for group in TemplateGroup::ALL {
            items.push(
                div()
                    .px_2()
                    .pt_2()
                    .pb_0p5()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(muted)
                    .child(group.label())
                    .into_any_element(),
            );
            for (ix, template) in templates::all()
                .iter()
                .enumerate()
                .filter(|(_, t)| t.group == group)
            {
                let id = template.id;
                let name = template.display_name();
                let variant = template.variant.label();
                let method = template.method;
                let open = weak.clone();
                items.push(
                    // 与已保存列表同款行高与 2 px 上下间隙，两个面板看起来是一套
                    div()
                        .h_11()
                        .w_full()
                        .py_0p5()
                        .child(
                            h_flex()
                                .id(("template-row", ix))
                                .size_full()
                                .px_2()
                                .gap_2()
                                .items_center()
                                .rounded(radius)
                                .hover(|style| style.bg(hover_bg))
                                .aria_label(tr!(
                                    "sidebar.templates.row_aria",
                                    name = name.clone(),
                                    variant = variant.clone()
                                ))
                                .on_click(move |_, window, cx| {
                                    if let Some(ws) = open.upgrade() {
                                        ws.update(cx, |ws, cx| ws.open_template(id, window, cx));
                                    }
                                })
                                .child(
                                    div()
                                        .w_12()
                                        .flex_none()
                                        .text_xs()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(method_color(method, cx))
                                        .child(method.as_str()),
                                )
                                .child(
                                    v_flex()
                                        .flex_1()
                                        .min_w_0()
                                        .child(div().text_sm().truncate().child(name))
                                        .child(
                                            div()
                                                .text_xs()
                                                .text_color(muted)
                                                .truncate()
                                                .child(variant),
                                        ),
                                ),
                        )
                        .into_any_element(),
                );
            }
        }

        v_flex()
            .id("templates")
            .flex_1()
            .min_h_0()
            .px_2()
            .pb_2()
            .overflow_y_scroll()
            .child(
                // 认证头填的是占位符，先提醒一句，省掉一次 401
                div()
                    .px_2()
                    .pt_1()
                    .text_xs()
                    .text_color(muted)
                    .child(tr!("sidebar.templates.hint")),
            )
            .children(items)
            .into_any_element()
    }

    fn render_saved_list(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        if self.saved().is_empty() && collections::collections(cx).folders.is_empty() {
            // 快捷键用 Kbd 按当前绑定渲染（平台自动显示 ⌘ 或 Ctrl），不手写字符串
            let save_key = Kbd::binding_for_action(&SaveRequest, None, window);
            return v_flex()
                .flex_1()
                .items_center()
                .justify_center()
                .gap_1()
                .px_4()
                .text_sm()
                .text_center()
                .text_color(cx.theme().muted_foreground)
                .child(tr!("sidebar.saved.empty_title"))
                .child(
                    h_flex()
                        .gap_1()
                        .items_center()
                        .text_xs()
                        .child(tr!("sidebar.saved.empty_hint_prefix"))
                        .children(save_key)
                        .child(tr!("sidebar.saved.empty_hint_suffix")),
                )
                .into_any_element();
        }
        self.render_saved_tree(cx)
    }

    /// 「已保存」树：文件夹与请求同在一个 `uniform_list` 里，所有行同高（issue #3：
    /// 旧版分类列与请求列行高不同，展开后间距参差）。缩进按 depth 计。
    fn render_saved_tree(&self, cx: &mut Context<Self>) -> AnyElement {
        // 渲染闭包只持有 Rc 与弱引用：每帧 O(可见行)，不复制列表内容。
        let saved = self.saved_rc();
        let rows = self.tree_rows_rc();
        let active_saved = self.active_tab().read(cx).saved_id;
        let weak = cx.entity().downgrade();
        let list = uniform_list("saved-requests", rows.len(), move |range, _window, cx| {
            let tree = collections::collections(cx);
            range
                .map(|ix| match rows[ix] {
                    TreeRow::Folder {
                        id,
                        depth,
                        expanded,
                        count,
                    } => {
                        let name: SharedString = tree
                            .get(id)
                            .map(|f| f.name.clone())
                            .unwrap_or_default()
                            .into();
                        render_folder_row(ix, id, name, depth, expanded, count, &weak, cx)
                    }
                    TreeRow::Request { index, depth } => {
                        let request = &saved[index];
                        let selected = active_saved == Some(request.id);
                        let parent = folder_tree::effective_folder(tree, request);
                        render_request_row(ix, request, parent, depth, selected, &weak, cx)
                    }
                })
                .collect::<Vec<_>>()
        })
        .track_scroll(self.saved_scroll())
        .size_full();

        let root_drop = cx.entity().downgrade();
        div()
            .id("saved-tree")
            .role(Role::Tree)
            .aria_label(tr!("sidebar.saved.tree_aria"))
            .debug_selector(|| "saved-tree".into())
            .relative()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .px_2()
            .pb_2()
            // 拖到列表空白处 = 移到根
            .on_drop(move |drag: &TreeDrag, _, cx| drop_into(&root_drop, drag, None, cx))
            .child(list)
            .child(Scrollbar::vertical(self.saved_scroll()))
            .into_any_element()
    }
}

type FilterAction = Rc<dyn Fn(&mut Workspace, &mut Context<Workspace>)>;

fn protocol_label(p: HistoryProtocol) -> SharedString {
    match p {
        HistoryProtocol::Http => tr!("sidebar.history.proto_http"),
        HistoryProtocol::Sse => tr!("sidebar.history.proto_sse"),
        HistoryProtocol::GraphQl => tr!("sidebar.history.proto_graphql"),
        HistoryProtocol::WebSocket => tr!("sidebar.history.proto_ws"),
        HistoryProtocol::Mcp => tr!("sidebar.history.proto_mcp"),
        HistoryProtocol::Diagnostics => tr!("sidebar.history.proto_diag"),
    }
}

/// One filter dropdown: the button shows the current choice and tints when a filter is active.
fn filter_dropdown(
    id: &'static str,
    label: SharedString,
    aria: SharedString,
    active: bool,
    build_items: impl Fn(&App) -> Vec<(SharedString, bool, FilterAction)> + 'static,
    weak: WeakEntity<Workspace>,
    cx: &App,
) -> impl IntoElement {
    let primary = cx.theme().primary;
    Button::new(id)
        .outline()
        .xsmall()
        .label(label)
        .dropdown_caret(true)
        .accessibility_label(aria)
        .when(active, |b| b.text_color(primary))
        .dropdown_menu(move |menu, _, cx| {
            let mut menu = menu;
            for (label, checked, action) in build_items(cx) {
                let weak = weak.clone();
                menu = menu.item(PopupMenuItem::new(label).checked(checked).on_click(
                    move |_, _, cx| {
                        if let Some(ws) = weak.upgrade() {
                            let action = action.clone();
                            ws.update(cx, |ws, cx| action(ws, cx));
                        }
                    },
                ));
            }
            menu
        })
}

/// One row of the running list: a collection run (aggregate card) or a tab.
fn running_row(
    ix: usize,
    activity: &RunningActivity,
    weak: &WeakEntity<Workspace>,
    cx: &App,
) -> AnyElement {
    let hover_bg = cx.theme().list_hover;
    let muted = cx.theme().muted_foreground;
    let radius = cx.theme().radius;
    match activity {
        RunningActivity::Runner {
            folder_label,
            done,
            total,
            iteration,
            iterations,
            passed,
            failed,
            current_item,
            started,
        } => {
            let frac = if *total == 0 {
                0.
            } else {
                (*done as f32 / *total as f32).clamp(0., 1.)
            };
            let mut summary = format!("{done}/{total}");
            if *iterations > 1 {
                summary = format!(
                    "{} \u{b7} {summary}",
                    tr!(
                        "sidebar.history.runner_iter",
                        current = iteration + 1,
                        total = iterations
                    )
                );
            }
            summary.push_str(&format!(" \u{b7} \u{2713}{passed} \u{2717}{failed}"));
            if let Some(started) = started {
                summary.push_str(&format!(
                    " \u{b7} {}",
                    format_elapsed_clock(started.elapsed())
                ));
            }
            let open = weak.clone();
            let stop = weak.clone();
            let name = folder_label.clone();
            let primary = cx.theme().primary;
            v_flex()
                .id(("running-runner", ix))
                .mx_2()
                .px_2()
                .py_1p5()
                .gap_1()
                .rounded(radius)
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .aria_label(name.clone())
                .on_click(move |_, window, cx| {
                    if let Some(ws) = open.upgrade() {
                        ws.update(cx, |ws, cx| ws.open_runner(None, window, cx));
                    }
                })
                .child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .child(
                            div()
                                .w_12()
                                .flex_none()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(primary)
                                .child(tr!("sidebar.history.runner_badge")),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_sm()
                                .truncate()
                                .child(name.clone()),
                        )
                        .child(stop_button(("running-stop", ix), name, stop, |ws, cx| {
                            ws.stop_runner(cx)
                        })),
                )
                .child(
                    div()
                        .h(px(4.))
                        .w_full()
                        .rounded_full_style(cx)
                        .bg(cx.theme().secondary)
                        .child(
                            div()
                                .h_full()
                                .w(relative(frac))
                                .rounded_full_style(cx)
                                .bg(primary),
                        ),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(muted)
                        .truncate()
                        .child(SharedString::from(summary)),
                )
                .when_some(current_item.clone(), |c, item| {
                    c.child(div().text_xs().text_color(muted).truncate().child(item))
                })
                .into_any_element()
        }
        RunningActivity::Tab {
            id,
            badge,
            is_sse,
            title,
            started,
            detail,
        } => {
            let id = *id;
            let focus = weak.clone();
            let stop = weak.clone();
            let label: SharedString = if *is_sse {
                "SSE".into()
            } else {
                badge.label().into()
            };
            let mut sub = String::new();
            if let Some(started) = started {
                sub.push_str(&format_elapsed_clock(started.elapsed()));
            }
            if !detail.is_empty() {
                if !sub.is_empty() {
                    sub.push_str(" \u{b7} ");
                }
                sub.push_str(detail);
            }
            h_flex()
                .id(("running-tab", ix))
                .mx_2()
                .px_2()
                .py_1()
                .gap_2()
                .items_center()
                .rounded(radius)
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .aria_label(title.clone())
                .on_click(move |_, window, cx| {
                    if let Some(ws) = focus.upgrade() {
                        ws.update(cx, |ws, cx| ws.focus_running_tab(id, window, cx));
                    }
                })
                .child(
                    div()
                        .size_2()
                        .flex_none()
                        .rounded_full_style(cx)
                        .bg(cx.theme().success),
                )
                .child(
                    div()
                        .w_10()
                        .flex_none()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(badge_color(*badge, cx))
                        .child(label),
                )
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .child(div().text_sm().truncate().child(title.clone()))
                        .child(
                            div()
                                .text_xs()
                                .text_color(muted)
                                .truncate()
                                .child(SharedString::from(sub)),
                        ),
                )
                .child(stop_button(
                    ("running-stop", ix),
                    title.clone(),
                    stop,
                    move |ws, cx| ws.stop_running_tab(id, cx),
                ))
                .into_any_element()
        }
    }
}

fn stop_button(
    id: (&'static str, usize),
    name: SharedString,
    weak: WeakEntity<Workspace>,
    on_stop: impl Fn(&mut Workspace, &mut Context<Workspace>) + 'static,
) -> impl IntoElement {
    let aria = tr!("sidebar.history.stop_item", name = name);
    Button::new(id)
        .ghost()
        .xsmall()
        .icon(Icon::new(gpui_kit::assets::IconName::CircleStop).size_4())
        .accessibility_label(aria.clone())
        .tooltip(aria)
        .on_click(move |_, _, cx| {
            cx.stop_propagation();
            if let Some(ws) = weak.upgrade() {
                ws.update(cx, |ws, cx| on_stop(ws, cx));
            }
        })
}

/// 侧栏树里正在拖的东西。
#[derive(Clone)]
pub(crate) enum TreeDrag {
    Request { id: Ulid, name: SharedString },
    Folder { id: Ulid, name: SharedString },
}

impl TreeDrag {
    fn label(&self) -> SharedString {
        match self {
            TreeDrag::Request { name, .. } | TreeDrag::Folder { name, .. } => name.clone(),
        }
    }

    /// 能否放进 `target`（None = 根）：文件夹不能放进自己或子孙，也不能和目标层的文件夹重名。
    fn can_drop_into(&self, target: Option<Ulid>, cx: &App) -> bool {
        match self {
            TreeDrag::Request { .. } => true,
            TreeDrag::Folder { id, .. } => collections::collections(cx).can_move(*id, target),
        }
    }
}

struct TreeDragPreview(SharedString);

impl Render for TreeDragPreview {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .px_2()
            .py_1()
            .rounded(cx.theme().radius)
            .bg(cx.theme().popover)
            .border_1()
            .border_color(cx.theme().border)
            .text_sm()
            .text_color(cx.theme().popover_foreground)
            .child(self.0.clone())
    }
}

/// 执行一次放下：请求移进 `target`，文件夹挂到 `target` 下（成环 / 重名时什么都不做）。
fn drop_into(ws: &WeakEntity<Workspace>, drag: &TreeDrag, target: Option<Ulid>, cx: &mut App) {
    let Some(ws) = ws.upgrade() else {
        return;
    };
    ws.update(cx, |ws, cx| match drag {
        TreeDrag::Request { id, .. } => ws.move_saved_to_folder(*id, target, cx),
        TreeDrag::Folder { id, .. } => {
            let _ = ws.move_folder(*id, target, cx);
        }
    });
}

/// 缩进：每层 12 px，叠在行本身的内边距上。
fn indent(depth: usize) -> Pixels {
    px(12. * depth as f32)
}

#[allow(clippy::too_many_arguments)]
fn render_folder_row(
    ix: usize,
    id: Ulid,
    name: SharedString,
    depth: usize,
    expanded: bool,
    count: usize,
    weak: &WeakEntity<Workspace>,
    cx: &App,
) -> AnyElement {
    let hover_bg = cx.theme().list_hover;
    let muted = cx.theme().muted_foreground;
    let radius = cx.theme().radius;
    let drop_bg = cx.theme().list_active;
    let toggle = weak.clone();
    let menu_ws = weak.clone();
    let drop_ws = weak.clone();
    let drag = TreeDrag::Folder {
        id,
        name: name.clone(),
    };
    div()
        .h_11()
        .w_full()
        .py_0p5()
        .child(
            h_flex()
                .id(("saved-folder", ix))
                .debug_selector(move || format!("saved-folder-{id}"))
                .role(Role::TreeItem)
                .aria_expanded(expanded)
                .aria_label(tr!(
                    "sidebar.saved.folder_row_aria",
                    name = name.clone(),
                    count = count
                ))
                .size_full()
                .pl(indent(depth) + px(4.))
                .pr_2()
                .gap_1()
                .items_center()
                .rounded(radius)
                .hover(|s| s.bg(hover_bg))
                .drag_over::<TreeDrag>(move |style, drag, _, cx| {
                    if drag.can_drop_into(Some(id), cx) {
                        style.bg(drop_bg)
                    } else {
                        style
                    }
                })
                .on_drag(drag, |drag, _, _, cx| {
                    let label = drag.label();
                    cx.new(|_| TreeDragPreview(label))
                })
                .on_drop(move |drag: &TreeDrag, _, cx| {
                    cx.stop_propagation();
                    if drag.can_drop_into(Some(id), cx) {
                        drop_into(&drop_ws, drag, Some(id), cx);
                    }
                })
                .on_click(move |_, _, cx| {
                    if let Some(ws) = toggle.upgrade() {
                        ws.update(cx, |ws, cx| ws.toggle_folder(id, cx));
                    }
                })
                .child(
                    Icon::new(if expanded {
                        IconName::ChevronDown
                    } else {
                        IconName::ChevronRight
                    })
                    .xsmall()
                    .text_color(muted)
                    .flex_none(),
                )
                .child(
                    Icon::new(if expanded {
                        IconName::FolderOpen
                    } else {
                        IconName::Folder
                    })
                    .small()
                    .text_color(muted)
                    .flex_none(),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_sm()
                        .truncate()
                        .child(name.clone()),
                )
                .child(
                    div()
                        .flex_none()
                        .text_xs()
                        .text_color(muted)
                        .child(count.to_string()),
                )
                .context_menu(move |menu, _, cx| {
                    let can_resync = Workspace::resync_spec_path(id, cx).is_some();
                    let new_ws = menu_ws.clone();
                    let export_ws = menu_ws.clone();
                    let resync_ws = menu_ws.clone();
                    let rename_ws = menu_ws.clone();
                    let move_ws = menu_ws.clone();
                    let vars_ws = menu_ws.clone();
                    let settings_ws = menu_ws.clone();
                    let run_ws = menu_ws.clone();
                    let delete_ws = menu_ws.clone();
                    menu.item(
                        PopupMenuItem::new(tr!("sidebar.saved.menu_new_subfolder")).on_click(
                            move |_, window, cx| {
                                if let Some(ws) = new_ws.upgrade() {
                                    ws.update(cx, |ws, cx| {
                                        ws.prompt_folder_name(
                                            FolderNameTarget::New { parent: Some(id) },
                                            window,
                                            cx,
                                        )
                                    });
                                }
                            },
                        ),
                    )
                    .item(
                        PopupMenuItem::new(tr!("sidebar.saved.menu_rename_folder")).on_click(
                            move |_, window, cx| {
                                if let Some(ws) = rename_ws.upgrade() {
                                    ws.update(cx, |ws, cx| {
                                        ws.prompt_folder_name(
                                            FolderNameTarget::Rename { id },
                                            window,
                                            cx,
                                        )
                                    });
                                }
                            },
                        ),
                    )
                    .item(
                        PopupMenuItem::new(tr!("sidebar.saved.menu_move_folder")).on_click(
                            move |_, window, cx| {
                                if let Some(ws) = move_ws.upgrade() {
                                    ws.update(cx, |ws, cx| ws.prompt_move_folder(id, window, cx));
                                }
                            },
                        ),
                    )
                    .item(
                        PopupMenuItem::new(tr!("sidebar.saved.menu_run_folder")).on_click(
                            move |_, window, cx| {
                                if let Some(ws) = run_ws.upgrade() {
                                    ws.update(cx, |ws, cx| ws.open_runner(Some(id), window, cx));
                                }
                            },
                        ),
                    )
                    .item(
                        PopupMenuItem::new(tr!("sidebar.saved.menu_folder_settings")).on_click(
                            move |_, window, cx| {
                                if let Some(ws) = settings_ws.upgrade() {
                                    ws.update(cx, |ws, cx| ws.open_folder_settings(id, window, cx));
                                }
                            },
                        ),
                    )
                    .item(
                        PopupMenuItem::new(tr!("sidebar.saved.menu_folder_vars")).on_click(
                            move |_, window, cx| {
                                if let Some(ws) = vars_ws.upgrade() {
                                    ws.update(cx, |ws, cx| {
                                        ws.open_variables_sheet(
                                            SheetScope::Folder,
                                            Some(id),
                                            window,
                                            cx,
                                        )
                                    });
                                }
                            },
                        ),
                    )
                    .separator()
                    .item(
                        PopupMenuItem::new(tr!("sidebar.saved.menu_export_postman")).on_click(
                            move |_, window, cx| {
                                if let Some(ws) = export_ws.upgrade() {
                                    ws.update(cx, |ws, cx| {
                                        ws.export_folder_postman(id, window, cx)
                                    });
                                }
                            },
                        ),
                    )
                    .when(can_resync, |menu| {
                        menu.item(
                            PopupMenuItem::new(tr!("sidebar.saved.menu_resync")).on_click(
                                move |_, window, cx| {
                                    if let Some(ws) = resync_ws.upgrade() {
                                        ws.update(cx, |ws, cx| ws.start_resync(id, window, cx));
                                    }
                                },
                            ),
                        )
                    })
                    .separator()
                    .item(
                        PopupMenuItem::new(tr!("sidebar.saved.menu_delete_folder")).on_click(
                            move |_, window, cx| {
                                if let Some(ws) = delete_ws.upgrade() {
                                    ws.update(cx, |ws, cx| {
                                        ws.confirm_delete_folder(id, window, cx)
                                    });
                                }
                            },
                        ),
                    )
                }),
        )
        .into_any_element()
}

fn render_request_row(
    ix: usize,
    request: &SavedRequest,
    parent: Option<Ulid>,
    depth: usize,
    selected: bool,
    weak: &WeakEntity<Workspace>,
    cx: &App,
) -> AnyElement {
    let active_bg = cx.theme().list_active;
    let hover_bg = cx.theme().list_hover;
    let muted = cx.theme().muted_foreground;
    let radius = cx.theme().radius;
    let id = request.id;
    let badge = request.draft.badge();
    let name: SharedString = request.name.clone().into();
    let tail = tab_title(&request.draft.url);
    let open = weak.clone();
    let delete = weak.clone();
    let menu_ws = weak.clone();
    let drop_ws = weak.clone();
    let drag = TreeDrag::Request {
        id,
        name: name.clone(),
    };
    // 行本身留 2 px 上下间隙，让选中底色成为一个悬浮的圆角块而不是整条色带
    div()
        .h_11()
        .w_full()
        .py_0p5()
        .child(
            h_flex()
                .id(("saved-row", ix))
                .debug_selector(move || format!("saved-row-{id}"))
                .group("saved-row")
                .role(Role::TreeItem)
                .size_full()
                // 与同层文件夹行的名字对齐：文件夹行前面有箭头 + 图标
                .pl(indent(depth) + px(8.))
                .pr_2()
                .gap_2()
                .items_center()
                .rounded(radius)
                .when(selected, |row| row.bg(active_bg))
                .hover(|style| style.bg(hover_bg))
                .aria_selected(selected)
                .aria_label(tr!("sidebar.saved.row_aria", name = name.clone()))
                .on_drag(drag, |drag, _, _, cx| {
                    let label = drag.label();
                    cx.new(|_| TreeDragPreview(label))
                })
                // 放到请求行上 = 放进它所在的文件夹
                .on_drop(move |drag: &TreeDrag, _, cx| {
                    cx.stop_propagation();
                    if drag.can_drop_into(parent, cx) {
                        drop_into(&drop_ws, drag, parent, cx);
                    }
                })
                .on_click(move |_, window, cx| {
                    if let Some(ws) = open.upgrade() {
                        ws.update(cx, |ws, cx| ws.open_saved(id, window, cx));
                    }
                })
                .child(
                    div()
                        .w_12()
                        .flex_none()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(badge_color(badge, cx))
                        .child(badge.label()),
                )
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .child(div().text_sm().truncate().child(name))
                        .child(div().text_xs().text_color(muted).truncate().child(tail)),
                )
                .child(
                    Button::new(("saved-delete", ix))
                        .ghost()
                        .xsmall()
                        .icon(IconName::Delete)
                        // Button 只实现 InteractiveElement（非 Stateful），没有
                        // aria_label；tooltip 就是它对外的可读名字。
                        .tooltip(tr!("sidebar.saved.delete"))
                        .on_click(move |_, window, cx| {
                            // 不让点击冒泡成"打开"
                            cx.stop_propagation();
                            if let Some(ws) = delete.upgrade() {
                                ws.update(cx, |ws, cx| ws.confirm_delete_saved(id, window, cx));
                            }
                        }),
                )
                // 对象级命令放右键菜单（设计指南）：与行内按钮是同一组动作，
                // 键盘与辅助技术用户多一条可达路径
                .context_menu(move |menu, _, _| {
                    let open = menu_ws.clone();
                    let rename = menu_ws.clone();
                    let move_ws = menu_ws.clone();
                    let delete = menu_ws.clone();
                    menu.item(PopupMenuItem::new(tr!("sidebar.saved.menu_open")).on_click(
                        move |_, window, cx| {
                            if let Some(ws) = open.upgrade() {
                                ws.update(cx, |ws, cx| ws.open_saved(id, window, cx));
                            }
                        },
                    ))
                    .item(
                        PopupMenuItem::new(tr!("sidebar.saved.menu_rename")).on_click(
                            move |_, window, cx| {
                                if let Some(ws) = rename.upgrade() {
                                    ws.update(cx, |ws, cx| ws.prompt_rename_saved(id, window, cx));
                                }
                            },
                        ),
                    )
                    .item(
                        PopupMenuItem::new(tr!("sidebar.saved.menu_move_to")).on_click(
                            move |_, window, cx| {
                                if let Some(ws) = move_ws.upgrade() {
                                    ws.update(cx, |ws, cx| ws.prompt_move_saved(id, window, cx));
                                }
                            },
                        ),
                    )
                    .separator()
                    .item(
                        PopupMenuItem::new(tr!("sidebar.saved.menu_delete")).on_click(
                            move |_, window, cx| {
                                if let Some(ws) = delete.upgrade() {
                                    ws.update(cx, |ws, cx| ws.confirm_delete_saved(id, window, cx));
                                }
                            },
                        ),
                    )
                }),
        )
        .into_any_element()
}
