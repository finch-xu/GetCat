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

use gpui_kit::base::actions::Cancel;
use gpui_kit::component::{
    ActiveTheme, Icon, IconName, Selectable, Sizable, ThemeStyled as _, WindowExt,
    button::{Button, ButtonVariants},
    dialog::DialogFooter,
    h_flex,
    input::{Escape, Input},
    kbd::Kbd,
    menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenuItem},
    scroll::{ScrollableElement as _, Scrollbar},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use getcat_core::export::{docs as docs_export, openapi as openapi_export};
use getcat_core::history::{HistoryEnvFilter, HistoryProtocol, HistorySource, HistoryStatusGroup};
use getcat_core::model::{SavedRequest, ThemePref, Ulid};

use crate::assets::{ICON_HISTORY, ICON_MCP, logo_mini_path};
use crate::brand::APP_NAME;
use crate::i18n::tr;
use crate::state::collections;
use crate::state::folder_tree::{self, TreeRow};
use crate::state::request_tab::SendPulse;
use crate::state::request_tab::tab_title;
use crate::state::workspace::{
    FolderNameTarget, HistoryViewMode, MAX_INLINE_RUNNING, MainViewMode, RunningActivity,
    SidebarSection, Workspace,
};
use crate::templates;
use crate::ui::mcp_server_sheet::MCP_SERVER_SHEET_WIDTH;
use crate::ui::text::theme_label;
use crate::ui::variables_sheet::SheetScope;
use crate::ui::{
    LOGO_WIGGLE_DURATION, badge_color, card, format_duration, format_elapsed_clock,
    format_history_time, logo_wiggle_offset, status_color,
};
use crate::{OpenClearHistory, OpenHistory, OpenSettings, SaveRequest, ToggleSidebar};

/// 列表行高：布局用 `h_11()`（2.75 rem），默认 rem 下等于 44 px；
/// 测试按这个像素值核对 uniform_list 的内容高度。
#[cfg(test)]
pub const SAVED_ROW_HEIGHT: f32 = 44.;

const HISTORY_ROW_GROUP: &str = "history-row";
const SAVED_FOLDER_GROUP: &str = "saved-folder";
const SAVED_ROW_GROUP: &str = "saved-row";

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
        let home_active = self.is_clean_main_view();
        let overview_active = self.main_view() == MainViewMode::WorkspaceOverview;
        let logo_label = tr!("sidebar.logo_home_tooltip", app = APP_NAME);
        v_flex()
            .id("sidebar-rail")
            .debug_selector(|| "sidebar-rail".into())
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
                // Kept as a square `div` rather than `Button::new().child(...)` because
                // `gpui-component`'s `Button` switches non-empty children to padded text layout.
                div()
                    .id("logo")
                    .debug_selector(|| "logo".into())
                    .role(Role::Button)
                    .aria_label(logo_label.clone())
                    .size_9()
                    .rounded(cx.theme().radius)
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .hover(|s| s.bg(cx.theme().list_hover))
                    .active(|s| s.bg(cx.theme().list_active))
                    .tooltip(move |window, cx| {
                        gpui_kit::component::tooltip::Tooltip::new(logo_label.clone())
                            .build(window, cx)
                    })
                    .on_click(
                        cx.listener(|this, _, window, cx| this.return_to_main_view(window, cx)),
                    )
                    .child(render_logo(cx)),
            )
            .child(
                // 1 px 细线是物理边界，宽度走 rem 刻度
                div().h(px(1.)).w_6().my_1().bg(cx.theme().sidebar_border),
            )
            .child(
                Button::new("rail-home")
                    .debug_selector(|| "rail-home".into())
                    .ghost()
                    .selected(home_active)
                    .icon(Icon::new(gpui_kit::assets::IconName::House).size_4())
                    .accessibility_label(tr!("sidebar.home"))
                    .tooltip(tr!("sidebar.home"))
                    .on_click(
                        cx.listener(|this, _, window, cx| this.return_to_main_view(window, cx)),
                    ),
            )
            .child(
                Button::new("rail-workspace-overview")
                    .debug_selector(|| "rail-workspace-overview".into())
                    .ghost()
                    .selected(overview_active)
                    .icon(Icon::new(gpui_kit::assets::IconName::Gauge).size_4())
                    .accessibility_label(tr!("workspaces.overview_title"))
                    .tooltip(tr!("workspaces.overview_title"))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.toggle_workspace_overview_in(window, cx)
                    })),
            )
            .child(
                // Separate main-view switchers from collapsible left-sidebar panels.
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
                    (SidebarSection::Templates, _, _) => {
                        tr!(
                            "sidebar.templates.title_with_count",
                            count = templates::all().len()
                        )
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
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.open_sidebar_section_in(section, window, cx)
                    }));
                let button = if section == SidebarSection::History {
                    button.tooltip_with_action(tooltip, &OpenHistory, None)
                } else {
                    button.tooltip(tooltip)
                };
                let badge_label: Option<SharedString> = if show_running {
                    Some(if running_count > 99 {
                        "99+".into()
                    } else {
                        running_count.to_string().into()
                    })
                } else {
                    None
                };
                div()
                    .relative()
                    .child(button)
                    .when_some(badge_label, |d, label| {
                        d.child(
                            div()
                                .id("activity-running-badge")
                                .debug_selector(|| "activity-running-badge".into())
                                .absolute()
                                .top_0()
                                .right_0()
                                .min_w_4()
                                .h_4()
                                .px_1()
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded_full_style(cx)
                                .bg(cx.theme().success)
                                .text_color(gpui_kit::white())
                                .text_size(px(10.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(label),
                        )
                    })
            }))
            .child(div().flex_1())
            .when(self.active_git_workspace_dir(cx).is_some(), |rail| {
                rail.child(self.render_rail_git_button(cx))
            })
            .child({
                let cli_detected = self.mcp_cli_detected();
                let tooltip: SharedString = if cli_detected {
                    tr!("mcp_server.title")
                } else {
                    format!(
                        "{} — {}",
                        tr!("mcp_server.title"),
                        tr!("mcp_server.cli_missing_tooltip")
                    )
                    .into()
                };
                div()
                    .relative()
                    .child(
                        Button::new("rail-mcp-server")
                            .ghost()
                            .selected(self.is_mcp_server_open())
                            .icon(Icon::empty().path(ICON_MCP).size_4())
                            .accessibility_label(tr!("mcp_server.title"))
                            .tooltip(tooltip)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.toggle_mcp_server_drawer(window, cx);
                            })),
                    )
                    .when(!cli_detected, |d| {
                        d.child(
                            div()
                                .absolute()
                                .top_1()
                                .right_1()
                                .size_1p5()
                                .rounded_full_style(cx)
                                .bg(cx.theme().warning),
                        )
                    })
            })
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
                    .accessibility_label(tr!("sidebar.theme_tooltip", theme = theme_label(theme)))
                    .tooltip(tr!("sidebar.theme_tooltip", theme = theme_label(theme)))
                    .on_click(cx.listener(|this, _, window, cx| this.cycle_theme(window, cx))),
            )
            .child(
                Button::new("rail-settings")
                    .ghost()
                    .icon(Icon::new(IconName::Settings).size_4())
                    .accessibility_label(tr!("sidebar.settings"))
                    .tooltip_with_action(tr!("sidebar.settings"), &OpenSettings, None)
                    .on_click(cx.listener(|this, _, window, cx| this.open_settings(window, cx))),
            )
    }

    /// Left-anchored slide-over drawer for GetCat's read-only local MCP server setup.
    ///
    /// Mirrors [`Workspace::render_tool_drawer`] inside the middle `.relative().overflow_hidden()`
    /// container so `#sidebar-rail` stays exposed and clickable while the drawer slides out from
    /// the rail's right edge.
    pub fn render_mcp_server_drawer(
        &self,
        motion: crate::ui::DrawerMotion,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let body: AnyElement = self
            .mcp_server_sheet
            .clone()
            .map_or_else(|| div().into_any_element(), |s| s.into_any_element());

        let surface = v_flex()
            .id("mcp-server-drawer")
            .debug_selector(|| "mcp-server-drawer".into())
            .role(Role::Dialog)
            .aria_label(tr!("mcp_server.title"))
            .absolute()
            .top_0()
            .bottom_0()
            .left_0()
            .w(px(MCP_SERVER_SHEET_WIDTH))
            .max_w_full()
            .when(!motion.exiting, |d| d.occlude())
            .bg(cx.theme().background)
            .border_l_1()
            .border_r_1()
            .border_color(cx.theme().border)
            .shadow_xl()
            .key_context("Sheet")
            .when(!motion.exiting, |d| {
                d.track_focus(&self.mcp_server_drawer_focus)
            })
            .on_action(cx.listener(|this, _: &Cancel, window, cx| {
                this.close_mcp_server_drawer(window, cx);
            }))
            .on_action(cx.listener(|this, _: &Escape, window, cx| {
                this.close_mcp_server_drawer(window, cx);
            }))
            .child(
                h_flex()
                    .flex_none()
                    .justify_between()
                    .items_center()
                    .pl_4()
                    .pr_3()
                    .py_2()
                    .w_full()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .child(tr!("mcp_server.title")),
                    )
                    .child(
                        Button::new("mcp-server-drawer-close")
                            .small()
                            .ghost()
                            .icon(IconName::Close)
                            .accessibility_label(tr!("common.close"))
                            .tooltip(tr!("common.close"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.close_mcp_server_drawer(window, cx);
                            })),
                    ),
            )
            .child(
                div().flex_1().min_h_0().overflow_hidden().child(
                    v_flex()
                        .size_full()
                        .overflow_y_scrollbar()
                        .px_4()
                        .pt_1()
                        .child(body),
                ),
            );

        let surface = surface
            .left(px(-100.) * (1.0 - motion.progress))
            .opacity(motion.progress);

        div()
            .id("mcp-server-drawer-layer")
            .absolute()
            .inset_0()
            .child(
                div()
                    .id("mcp-server-drawer-overlay")
                    .absolute()
                    .inset_0()
                    .bg(if crate::accessibility::state(cx).reduce_transparency {
                        cx.theme().overlay
                    } else {
                        cx.theme().overlay.opacity(motion.progress)
                    })
                    .when(!motion.exiting, |d| {
                        d.occlude().on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, window, cx| {
                                this.close_mcp_server_drawer(window, cx)
                            }),
                        )
                    }),
            )
            .child(surface)
    }

    /// Narrow-window slide-over overlay for the sidebar so opening Saved / History / Templates
    /// never collapses the URL bar behind it. Clicks on the occluded backdrop or pressing Esc
    /// dismiss the overlay and restore previous focus without firing underlying controls.
    pub fn render_sidebar_overlay(
        &self,
        motion: crate::ui::DrawerMotion,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let section = self.sidebar_section();
        let width = self.sidebar_overlay_width();
        let surface = v_flex()
            .id("sidebar-overlay")
            .debug_selector(|| "sidebar-overlay".into())
            .role(Role::Dialog)
            .aria_label(section.title())
            .absolute()
            .top_0()
            .bottom_0()
            .left_0()
            .w(px(width))
            .max_w_full()
            .when(!motion.exiting, |d| d.occlude())
            .bg(cx.theme().background)
            .border_l_1()
            .border_r_1()
            .border_color(cx.theme().border)
            .shadow_xl()
            .key_context("Sheet")
            .when(!motion.exiting, |d| {
                d.track_focus(&self.sidebar_overlay_focus)
            })
            .on_action(cx.listener(|this, _: &Cancel, window, cx| {
                this.close_sidebar_overlay(window, cx);
            }))
            .on_action(cx.listener(|this, _: &Escape, window, cx| {
                this.close_sidebar_overlay(window, cx);
            }))
            .child(self.render_sidebar_body(window, cx));

        let surface = surface
            .left(px(-100.) * (1.0 - motion.progress))
            .opacity(motion.progress);

        div()
            .id("sidebar-overlay-layer")
            .absolute()
            .inset_0()
            .child(
                div()
                    .id("sidebar-overlay-backdrop")
                    .absolute()
                    .inset_0()
                    .bg(if crate::accessibility::state(cx).reduce_transparency {
                        cx.theme().overlay
                    } else {
                        cx.theme().overlay.opacity(motion.progress)
                    })
                    .when(!motion.exiting, |d| {
                        d.occlude().on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, window, cx| {
                                this.close_sidebar_overlay(window, cx)
                            }),
                        )
                    }),
            )
            .child(surface)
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
            // Floating card with symmetrical 12 px outer gap shared 6 px + 6 px with the main pane
            // so the resize handle pill sits dead center. Padding stays inside `#sidebar-panel`
            // because regression tests measure this layer's rendered width.
            .pr_1p5()
            .pb_3()
            .child(
                card(cx)
                    .flex()
                    .flex_col()
                    .child(self.render_sidebar_body(window, cx)),
            )
    }

    /// 卡片里的内容：标题行 + 当前功能的列表。
    fn render_sidebar_body(&self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let section = self.sidebar_section();
        let show_clear_history = section == SidebarSection::History && !self.history().is_empty();
        let show_new_folder = section == SidebarSection::Saved;
        let section_count_badge = match section {
            SidebarSection::Saved => {
                let total = self.saved().len();
                (total > 0).then(|| {
                    if self.saved_query(cx).trim().is_empty() {
                        total.to_string()
                    } else {
                        let matched = self
                            .tree_rows_rc()
                            .iter()
                            .filter(|r| matches!(r, TreeRow::Request { .. }))
                            .count();
                        format!("{matched}/{total}")
                    }
                })
            }
            SidebarSection::History => {
                let total = self.history().len();
                (total > 0).then(|| {
                    let visible = self.visible_history_indices().len();
                    if visible == total {
                        total.to_string()
                    } else {
                        format!("{visible}/{total}")
                    }
                })
            }
            SidebarSection::Templates => {
                let total = templates::all().len();
                let query = self.templates_query(cx);
                let cat = self.templates_category();
                Some(if query.trim().is_empty() && cat.is_none() {
                    total.to_string()
                } else {
                    let shown = templates::filter(cat, &query).len();
                    format!("{shown}/{total}")
                })
            }
        };
        v_flex()
            .size_full()
            .child(
                h_flex()
                    .h_10()
                    .flex_none()
                    .pl_4()
                    .pr_2()
                    .gap_2()
                    .items_center()
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_1p5()
                            .items_center()
                            .child(
                                div()
                                    .min_w_0()
                                    .text_sm()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(cx.theme().sidebar_foreground)
                                    .truncate()
                                    .child(section.title()),
                            )
                            .when_some(section_count_badge, |h, label| {
                                h.child(
                                    div()
                                        .flex_none()
                                        .px_1p5()
                                        .py_0p5()
                                        .rounded_full()
                                        .bg(cx.theme().secondary)
                                        .text_color(cx.theme().muted_foreground)
                                        .text_size(px(11.))
                                        .child(label),
                                )
                            }),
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
                            .accessibility_label(tr!("sidebar.collapse"))
                            .tooltip_with_action(tr!("sidebar.collapse"), &ToggleSidebar, None)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.toggle_sidebar_in(window, cx)
                            })),
                    ),
            )
            .child(match section {
                SidebarSection::Saved => self.render_saved_list(window, cx),
                SidebarSection::History => self.render_history_list(cx),
                SidebarSection::Templates => self.render_templates_panel(cx),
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
        let accent = crate::theme::accent_foreground(cx);
        let primary = cx.theme().primary;
        let secondary = cx.theme().secondary;
        let muted = cx.theme().muted_foreground;
        let hover_bg = cx.theme().list_hover;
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
            .flex_wrap()
            .px_2()
            .pb_2()
            .gap_1()
            .children(modes.into_iter().enumerate().map(|(i, (mode, label))| {
                let active = view == mode;
                div()
                    .id(("history-view", i))
                    .flex_none()
                    .px_2()
                    .py_0p5()
                    .rounded_full()
                    .border_1()
                    .text_xs()
                    .cursor_pointer()
                    .aria_label(label.clone())
                    .when(active, |d| {
                        d.bg(primary.opacity(0.14))
                            .border_color(primary.opacity(0.35))
                            .text_color(accent)
                            .font_weight(FontWeight::MEDIUM)
                    })
                    .when(!active, |d| {
                        d.bg(secondary.opacity(0.55))
                            .border_color(transparent_black())
                            .text_color(muted)
                            .hover(move |s| s.bg(hover_bg))
                    })
                    .on_click(cx.listener(move |this, _, _, cx| this.set_history_view(mode, cx)))
                    .child(label)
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
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.stop_all_running(cx);
                            let count = this.last_paused_schedules.len();
                            if count > 0 {
                                let ws = cx.entity().downgrade();
                                let note = gpui_kit::component::notification::Notification::info(
                                    tr!("sidebar.history.paused_all_toast", count = count),
                                )
                                .action(move |_, _, _| {
                                    let ws = ws.clone();
                                    Button::new("undo-pause-schedules")
                                        .ghost()
                                        .xsmall()
                                        .label(tr!("sidebar.history.undo_resume"))
                                        .on_click(move |_, _, cx| {
                                            if let Some(ws) = ws.upgrade() {
                                                ws.update(cx, |ws, cx| {
                                                    ws.resume_paused_schedules(cx)
                                                });
                                            }
                                        })
                                });
                                gpui_kit::component::WindowExt::push_notification(window, note, cx);
                            }
                        })),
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
                    .text_color(crate::theme::accent_foreground(cx))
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
                        div()
                            .id("running-list")
                            .size_full()
                            .overflow_y_scroll()
                            .track_scroll(self.running_scroll())
                            .child(v_flex().w_full().min_w_0().pr_2().pb_2().children(rows)),
                    )
                    .child(Scrollbar::vertical(self.running_scroll())),
            )
            .into_any_element()
    }

    /// The history proper: search box + filter toggle, the (collapsible) filter bar and the
    /// virtualized list. `uniform_list` renders O(visible rows) per frame.
    fn render_history_entries(&self, cx: &mut Context<Self>) -> AnyElement {
        if self.history().is_empty() {
            let muted = cx.theme().muted_foreground;
            return v_flex()
                .flex_1()
                .items_center()
                .justify_center()
                .gap_2()
                .px_4()
                .text_center()
                .child(Icon::empty().path(ICON_HISTORY).size_5().text_color(muted))
                .child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(cx.theme().foreground)
                        .child(tr!("sidebar.history.empty_title")),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(muted)
                        .child(tr!("sidebar.history.empty_hint")),
                )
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
            let muted = cx.theme().muted_foreground;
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
                        .gap_2()
                        .px_4()
                        .text_center()
                        .child(Icon::new(IconName::Search).size_5().text_color(muted))
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(cx.theme().foreground)
                                .child(tr!("sidebar.history.no_match")),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(muted)
                                .child(tr!("sidebar.history.search_hint")),
                        )
                        .child(
                            Button::new("history-clear-all-filters")
                                .outline()
                                .small()
                                .label(tr!("sidebar.history.filter_reset"))
                                .accessibility_label(tr!("sidebar.history.filter_reset"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.clear_history_filters_and_search(window, cx)
                                })),
                        ),
                )
                .into_any_element();
        }
        let history = self.history_rc();
        let weak = cx.entity().downgrade();
        let mark = self.compare_mark;
        let now = getcat_core::model::now_ms();
        let list = uniform_list("history-list", visible.len(), move |range, _window, cx| {
            let hover_bg = cx.theme().list_hover;
            let card_bg = cx.theme().group_box;
            let border = cx.theme().border;
            let fg = cx.theme().foreground;
            let muted = cx.theme().muted_foreground;
            let danger = cx.theme().danger;
            let primary = cx.theme().primary;
            let accent = crate::theme::accent_foreground(cx);
            let chip_bg = cx.theme().secondary;
            let radius = cx.theme().radius;
            let radius_lg = cx.theme().radius_lg;
            range
                .map(|ix| {
                    let entry = &history[visible[ix]];
                    let id = entry.id;
                    let badge = entry.draft.badge();
                    let badge_fg = badge_color(badge, cx);
                    let badge_label: SharedString = match HistoryProtocol::classify(entry) {
                        HistoryProtocol::Sse => "SSE".into(),
                        HistoryProtocol::GraphQl => "GQL".into(),
                        _ => badge.label().into(),
                    };
                    let url = entry.display_target();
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
                    let detail = entry.detail.clone();
                    let duration =
                        format_duration(std::time::Duration::from_millis(entry.duration_ms));
                    let status = entry.status;
                    let is_success = entry.is_success();
                    let status_label = entry.status_label.clone();
                    let (time_label, time_full) = format_history_time(entry.timestamp, now);
                    let env_name = entry.env_name.clone();
                    let saved_id = entry.saved_id;
                    let is_saved = saved_id.is_some();
                    let is_scheduled = entry.schedule_id.is_some();
                    let is_marked = mark == Some(id);
                    let open = weak.clone();
                    let delete = weak.clone();
                    let menu_ws = weak.clone();
                    let has_body = entry.response.as_ref().is_some_and(|r| r.body_file);

                    let status_pill = match status {
                        Some(code) => {
                            let s_color = status_color(code, cx);
                            h_flex()
                                .flex_none()
                                .gap_1()
                                .items_center()
                                .px_1p5()
                                .py_0p5()
                                .rounded(radius)
                                .bg(crate::ui::tint_bg(s_color, 0.12, cx.theme().background, cx))
                                .text_color(s_color)
                                .text_size(px(11.))
                                .font_weight(FontWeight::MEDIUM)
                                .child(crate::ui::status_indicator(
                                    crate::ui::status_tone(code),
                                    s_color,
                                    cx,
                                ))
                                .child(code.to_string())
                        }
                        None if is_success => {
                            let s_color = status_color(200, cx);
                            let label: SharedString =
                                status_label.unwrap_or_else(|| "OK".into()).into();
                            h_flex()
                                .flex_none()
                                .gap_1()
                                .items_center()
                                .px_1p5()
                                .py_0p5()
                                .rounded(radius)
                                .bg(crate::ui::tint_bg(s_color, 0.12, cx.theme().background, cx))
                                .text_color(s_color)
                                .text_size(px(11.))
                                .font_weight(FontWeight::MEDIUM)
                                .child(crate::ui::status_indicator(
                                    crate::ui::StatusTone::Success,
                                    s_color,
                                    cx,
                                ))
                                .child(label)
                        }
                        None => {
                            let label = status_label
                                .map(SharedString::from)
                                .unwrap_or_else(|| tr!("sidebar.history.failed"));
                            h_flex()
                                .flex_none()
                                .gap_1()
                                .items_center()
                                .px_1p5()
                                .py_0p5()
                                .rounded(radius)
                                .bg(crate::ui::tint_bg(danger, 0.12, cx.theme().background, cx))
                                .text_color(danger)
                                .text_size(px(11.))
                                .font_weight(FontWeight::MEDIUM)
                                .child(crate::ui::status_indicator(
                                    crate::ui::StatusTone::Danger,
                                    danger,
                                    cx,
                                ))
                                .child(label)
                        }
                    };

                    div().h(rems(4.25)).w_full().py_0p5().pr_2p5().child(
                        v_flex()
                            .id(("history-row", ix))
                            .group(HISTORY_ROW_GROUP)
                            .size_full()
                            .relative()
                            .px_2p5()
                            .py_1p5()
                            .justify_center()
                            .gap_1()
                            .rounded(radius_lg)
                            .border_1()
                            .when(is_marked, |d| {
                                d.border_color(primary.opacity(0.55))
                                    .bg(primary.opacity(0.06))
                            })
                            .when(!is_marked, |d| {
                                d.border_color(border.opacity(0.6)).bg(card_bg)
                            })
                            .cursor_pointer()
                            .role(Role::Button)
                            .hover(move |style| {
                                style.bg(hover_bg).border_color(primary.opacity(0.35))
                            })
                            .aria_label(tr!(
                                "sidebar.history.row_aria",
                                method = badge.label(),
                                url = display_url.clone()
                            ))
                            .tooltip(|window, cx| {
                                gpui_kit::component::tooltip::Tooltip::new(tr!(
                                    "sidebar.history.row_open_tooltip"
                                ))
                                .build(window, cx)
                            })
                            .on_click(move |_, window, cx| {
                                if let Some(ws) = open.upgrade() {
                                    ws.update(cx, |ws, cx| ws.open_history_entry(id, window, cx));
                                }
                            })
                            .child(
                                h_flex()
                                    .w_full()
                                    .gap_1p5()
                                    .items_center()
                                    .min_w_0()
                                    .child(
                                        div()
                                            .flex_none()
                                            .px_1p5()
                                            .py_0p5()
                                            .rounded(radius)
                                            .bg(badge_fg.opacity(0.12))
                                            .text_color(badge_fg)
                                            .text_size(px(11.))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .child(badge_label),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .text_sm()
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(fg)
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
                                    .w_full()
                                    .gap_1p5()
                                    .items_center()
                                    .min_w_0()
                                    .text_xs()
                                    .child(status_pill)
                                    .child(div().flex_none().text_color(muted).child(duration))
                                    .when_some(detail, |h, text| {
                                        let tip_text = text.clone();
                                        h.child(
                                            div()
                                                .id(("history-detail", ix))
                                                .min_w_0()
                                                .truncate()
                                                .text_color(muted)
                                                .tooltip(move |window, cx| {
                                                    gpui_kit::component::tooltip::Tooltip::new(
                                                        tip_text.clone(),
                                                    )
                                                    .build(window, cx)
                                                })
                                                .child(text),
                                        )
                                    })
                                    .when_some(env_name, |h, name| {
                                        let tip_name = name.clone();
                                        h.child(
                                            div()
                                                .id(("history-env", ix))
                                                .min_w_0()
                                                .max_w(px(112.))
                                                .truncate()
                                                .px_1p5()
                                                .py_0p5()
                                                .rounded(radius)
                                                .bg(chip_bg)
                                                .text_color(muted)
                                                .text_size(px(11.))
                                                .tooltip(move |window, cx| {
                                                    gpui_kit::component::tooltip::Tooltip::new(
                                                        tip_name.clone(),
                                                    )
                                                    .build(window, cx)
                                                })
                                                .child(name),
                                        )
                                    })
                                    .when(is_scheduled, |h| {
                                        h.child(
                                            h_flex()
                                                .flex_none()
                                                .gap_0p5()
                                                .items_center()
                                                .px_1p5()
                                                .py_0p5()
                                                .rounded(radius)
                                                .bg(cx.theme().warning.opacity(0.16))
                                                .text_color(cx.theme().warning)
                                                .text_size(px(11.))
                                                .font_weight(FontWeight::MEDIUM)
                                                .child(
                                                    Icon::new(gpui_kit::assets::IconName::Clock)
                                                        .size_3(),
                                                )
                                                .child(tr!("sidebar.history.schedule_badge")),
                                        )
                                    })
                                    .when(is_saved, |h| {
                                        h.child(
                                            h_flex()
                                                .flex_none()
                                                .gap_0p5()
                                                .items_center()
                                                .px_1p5()
                                                .py_0p5()
                                                .rounded(radius)
                                                .bg(primary.opacity(0.12))
                                                .text_color(accent)
                                                .text_size(px(11.))
                                                .child(
                                                    Icon::new(gpui_kit::assets::IconName::Bookmark)
                                                        .size_3(),
                                                )
                                                .child(tr!("sidebar.history.source_saved")),
                                        )
                                    }),
                            )
                            .child(
                                div()
                                    .absolute()
                                    .right_1p5()
                                    .top_1()
                                    .flex()
                                    .items_center()
                                    .pl_2()
                                    .rounded(radius)
                                    .bg(hover_bg)
                                    .invisible()
                                    .group_hover(HISTORY_ROW_GROUP, |s| s.visible())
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
                                                    ws.update(cx, |ws, cx| {
                                                        ws.delete_history_entry(id, cx)
                                                    });
                                                }
                                            }),
                                    ),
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
                                let menu =
                                    match saved_target {
                                        Some(sid) => menu.item(
                                            PopupMenuItem::new(tr!(
                                                "sidebar.history.menu_reveal_saved"
                                            ))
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
            Some(HistorySource::Scheduled) => tr!("sidebar.history.filter_scheduled"),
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
            .mx_2()
            .mb_2()
            .p_1p5()
            .gap_1()
            .rounded(cx.theme().radius_lg)
            .border_1()
            .border_color(cx.theme().border.opacity(0.5))
            .bg(cx.theme().group_box)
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
                        (
                            tr!("sidebar.history.filter_scheduled"),
                            source_filter == Some(HistorySource::Scheduled),
                            Rc::new(|ws, cx| {
                                ws.set_history_source_filter(Some(HistorySource::Scheduled), cx)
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

    fn render_saved_list(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        if self.saved().is_empty() && collections::collections(cx).folders.is_empty() {
            let muted = cx.theme().muted_foreground;
            // 快捷键用 Kbd 按当前绑定渲染（平台自动显示 ⌘ 或 Ctrl），不手写字符串
            let save_key = Kbd::binding_for_action(&SaveRequest, None, window);
            return v_flex()
                .flex_1()
                .items_center()
                .justify_center()
                .gap_2()
                .px_4()
                .text_center()
                .child(Icon::new(IconName::Inbox).size_5().text_color(muted))
                .child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(cx.theme().foreground)
                        .child(tr!("sidebar.saved.empty_title")),
                )
                .child(
                    h_flex()
                        .gap_1()
                        .items_center()
                        .text_xs()
                        .text_color(muted)
                        .child(tr!("sidebar.saved.empty_hint_prefix"))
                        .children(save_key)
                        .child(tr!("sidebar.saved.empty_hint_suffix")),
                )
                .child(
                    Button::new("saved-empty-new-folder")
                        .outline()
                        .small()
                        .icon(Icon::new(IconName::Plus).size_3p5())
                        .label(tr!("sidebar.saved.new_folder"))
                        .accessibility_label(tr!("sidebar.saved.new_folder"))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.prompt_folder_name(
                                FolderNameTarget::New { parent: None },
                                window,
                                cx,
                            )
                        })),
                )
                .into_any_element();
        }
        self.render_saved_tree(cx)
    }

    /// Saved requests tree: lightweight search bar above a virtualized `uniform_list` where
    /// folder and request rows share `SAVED_ROW_HEIGHT` (44 px).
    fn render_saved_tree(&self, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let search = div().flex_none().px_2().pb_1p5().child(
            Input::new(&self.saved_search)
                .small()
                .cleanable(true)
                .prefix(Icon::new(IconName::Search).size_4().text_color(muted))
                .aria_label(tr!("sidebar.saved.search_aria")),
        );

        let rows = self.tree_rows_rc();
        if rows.is_empty() {
            return v_flex()
                .flex_1()
                .min_h_0()
                .child(search)
                .child(
                    v_flex()
                        .id("saved-empty-match")
                        .flex_1()
                        .items_center()
                        .justify_center()
                        .gap_2()
                        .px_4()
                        .text_center()
                        .child(Icon::new(IconName::Search).size_5().text_color(muted))
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(cx.theme().foreground)
                                .child(tr!("sidebar.saved.no_match")),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(muted)
                                .child(tr!("sidebar.saved.no_match_hint")),
                        )
                        .child(
                            Button::new("saved-clear-search")
                                .outline()
                                .small()
                                .label(tr!("sidebar.saved.clear_search"))
                                .accessibility_label(tr!("sidebar.saved.clear_search"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.clear_saved_search(window, cx)
                                })),
                        ),
                )
                .into_any_element();
        }

        // 渲染闭包只持有 Rc 与弱引用：每帧 O(可见行)，不复制列表内容。
        let saved = self.saved_rc();
        let active_saved = self.active_tab().read(cx).saved_id;
        let selected_set: Rc<std::collections::BTreeSet<Ulid>> =
            Rc::new(self.selected_requests().clone());
        let selected_count = selected_set.len();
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
                        let multi_selected = selected_set.contains(&request.id);
                        let parent = folder_tree::effective_folder(tree, request);
                        render_request_row(
                            ix,
                            request,
                            parent,
                            depth,
                            selected,
                            multi_selected,
                            &weak,
                            cx,
                        )
                    }
                })
                .collect::<Vec<_>>()
        })
        .track_scroll(self.saved_scroll())
        .size_full();

        let batch_bar = (selected_count > 0).then(|| {
            let primary = cx.theme().primary;
            v_flex()
                .id("saved-batch-bar")
                .role(Role::Group)
                .aria_label(tr!(
                    "collab_tools_ui.sidebar.selected_count",
                    count = selected_count
                ))
                .flex_none()
                .mx_2()
                .mb_1p5()
                .p_2()
                .gap_1p5()
                .rounded(cx.theme().radius)
                .border_1()
                .border_color(primary.opacity(0.4))
                .bg(crate::ui::tint_bg(primary, 0.08, cx.theme().background, cx))
                .child(
                    h_flex()
                        .w_full()
                        .items_center()
                        .justify_between()
                        .gap_1()
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(cx.theme().foreground)
                                .child(tr!(
                                    "collab_tools_ui.sidebar.selected_count",
                                    count = selected_count
                                )),
                        )
                        .child(
                            Button::new("saved-batch-clear")
                                .ghost()
                                .xsmall()
                                .label(tr!("collab_tools_ui.sidebar.batch_clear"))
                                .accessibility_label(tr!("collab_tools_ui.sidebar.batch_clear"))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.clear_selected_requests(cx);
                                })),
                        ),
                )
                .child(
                    h_flex()
                        .w_full()
                        .flex_wrap()
                        .gap_1()
                        .child(
                            Button::new("saved-batch-move")
                                .outline()
                                .xsmall()
                                .icon(Icon::new(IconName::Folder).size_3())
                                .label(tr!("collab_tools_ui.sidebar.batch_move"))
                                .accessibility_label(tr!("collab_tools_ui.sidebar.batch_move"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.prompt_move_selected_saved(window, cx);
                                })),
                        )
                        .child(
                            Button::new("saved-batch-delete")
                                .danger()
                                .xsmall()
                                .icon(Icon::new(IconName::Delete).size_3())
                                .label(tr!("collab_tools_ui.sidebar.batch_delete"))
                                .accessibility_label(tr!("collab_tools_ui.sidebar.batch_delete"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.confirm_delete_selected_saved(window, cx);
                                })),
                        ),
                )
        });

        let root_drop = cx.entity().downgrade();
        v_flex()
            .flex_1()
            .min_h_0()
            .child(search)
            .children(batch_bar)
            .child(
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
                    .child(Scrollbar::vertical(self.saved_scroll())),
            )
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
        HistoryProtocol::Grpc => tr!("sidebar.history.proto_grpc"),
        HistoryProtocol::SocketIo => tr!("sidebar.history.proto_socketio"),
        HistoryProtocol::Mqtt => tr!("sidebar.history.proto_mqtt"),
        HistoryProtocol::StunTurn => tr!("sidebar.history.proto_stun_turn"),
        HistoryProtocol::WebRtc => tr!("sidebar.history.proto_webrtc"),
        HistoryProtocol::S3 => tr!("sidebar.history.proto_s3"),
        HistoryProtocol::WebDav => tr!("sidebar.history.proto_webdav"),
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
            let card_bg = cx.theme().group_box;
            let border = cx.theme().border;
            v_flex()
                .id(("running-runner", ix))
                .mx_2()
                .mb_1()
                .px_2p5()
                .py_1p5()
                .gap_1()
                .rounded(cx.theme().radius_lg)
                .border_1()
                .border_color(border.opacity(0.6))
                .bg(card_bg)
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg).border_color(primary.opacity(0.35)))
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
            let badge_fg = badge_color(*badge, cx);
            let card_bg = cx.theme().group_box;
            let border = cx.theme().border;
            let primary = cx.theme().primary;
            h_flex()
                .id(("running-tab", ix))
                .mx_2()
                .mb_1()
                .px_2p5()
                .py_1p5()
                .gap_2()
                .items_center()
                .rounded(cx.theme().radius_lg)
                .border_1()
                .border_color(border.opacity(0.6))
                .bg(card_bg)
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg).border_color(primary.opacity(0.35)))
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
                        .flex_none()
                        .px_1p5()
                        .py_0p5()
                        .rounded(radius)
                        .bg(badge_fg.opacity(0.12))
                        .text_size(px(11.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(badge_fg)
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
        RunningActivity::Schedule {
            id,
            name,
            trigger_summary,
            next_run_at_ms,
            executing,
            started,
            done,
            total,
            last_succeeded,
            last_status,
        } => {
            let id = *id;
            let open = weak.clone();
            let pause = weak.clone();
            let accent = cx.theme().warning;
            let primary = cx.theme().primary;
            let card_bg = cx.theme().group_box;
            let border = cx.theme().border;
            let mut sub = if *executing {
                if *total > 1 {
                    tr!(
                        "sidebar.history.schedule_running_progress",
                        done = *done,
                        total = *total
                    )
                    .to_string()
                } else {
                    let elapsed = started
                        .map(|s| format_elapsed_clock(s.elapsed()))
                        .unwrap_or_else(|| "0:00".to_string());
                    tr!("sidebar.history.schedule_running", elapsed = elapsed).to_string()
                }
            } else if let Some(next_ms) = next_run_at_ms {
                let now = getcat_core::model::now_ms();
                let rel = crate::ui::schedules_sheet::format_countdown(*next_ms, now);
                let time_str = jiff::Timestamp::from_millisecond(*next_ms)
                    .map(|ts| {
                        let zdt = ts.to_zoned_datetime(jiff::tz::TimeZone::system());
                        format!("{:02}:{:02}", zdt.hour(), zdt.minute())
                    })
                    .unwrap_or_default();
                tr!("sidebar.history.schedule_next", time = time_str, rel = rel).to_string()
            } else {
                trigger_summary.to_string()
            };
            if let Some(ok) = last_succeeded {
                if *ok {
                    let status_text = last_status
                        .map(|s| s.to_string())
                        .unwrap_or_else(|| "OK".to_string());
                    sub.push_str(&format!(
                        " \u{b7} {}",
                        tr!("sidebar.history.schedule_last_ok", status = status_text)
                    ));
                } else {
                    sub.push_str(&format!(
                        " \u{b7} {}",
                        tr!("sidebar.history.schedule_last_fail")
                    ));
                }
            }
            let pause_label = tr!("sidebar.history.pause_item", name = name.clone());
            v_flex()
                .id(("running-schedule", ix))
                .debug_selector(move || format!("running-schedule-{id}"))
                .mx_2()
                .mb_1()
                .px_2p5()
                .py_1p5()
                .gap_0p5()
                .rounded(cx.theme().radius_lg)
                .border_1()
                .border_color(if *executing {
                    primary.opacity(0.45)
                } else {
                    border.opacity(0.6)
                })
                .bg(card_bg)
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg).border_color(accent.opacity(0.45)))
                .aria_label(name.clone())
                .on_click(move |_, window, cx| {
                    if let Some(ws) = open.upgrade() {
                        ws.update(cx, |ws, cx| ws.open_schedules(Some(id), window, cx));
                    }
                })
                .child(
                    h_flex()
                        .gap_1p5()
                        .items_center()
                        .child(
                            div()
                                .flex_none()
                                .px_1p5()
                                .py_0p5()
                                .rounded(radius)
                                .bg(accent.opacity(0.16))
                                .text_color(accent)
                                .text_size(px(10.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(tr!("sidebar.history.schedule_badge")),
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
                            Button::new(("running-sched-pause", ix))
                                .ghost()
                                .xsmall()
                                .icon(
                                    Icon::new(if *executing {
                                        gpui_kit::assets::IconName::CircleStop
                                    } else {
                                        gpui_kit::assets::IconName::Pause
                                    })
                                    .size_3p5(),
                                )
                                .accessibility_label(pause_label.clone())
                                .tooltip(pause_label)
                                .on_click(move |_, _, cx| {
                                    cx.stop_propagation();
                                    if let Some(ws) = pause.upgrade() {
                                        ws.update(cx, |ws, cx| ws.pause_schedule(id, cx));
                                    }
                                }),
                        ),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(muted)
                        .truncate()
                        .child(SharedString::from(sub)),
                )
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

/// Renders subtle vertical hierarchy guide lines for nested tree rows (`depth > 0`).
fn render_depth_guides(depth: usize, cx: &App) -> Vec<AnyElement> {
    let color = cx.theme().border.opacity(0.5);
    (0..depth)
        .map(|level| {
            div()
                .absolute()
                .top_0()
                .bottom_0()
                .left(px(12. * level as f32 + 10.))
                .w(px(1.))
                .bg(color)
                .into_any_element()
        })
        .collect()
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
    let primary = cx.theme().primary;
    let accent = crate::theme::accent_foreground(cx);
    let secondary = cx.theme().secondary;
    let radius = cx.theme().radius;
    let drop_bg = cx.theme().list_active;
    let toggle = weak.clone();
    let run_quick = weak.clone();
    let menu_ws = weak.clone();
    let drop_ws = weak.clone();
    let drag = TreeDrag::Folder {
        id,
        name: name.clone(),
    };
    div()
        .relative()
        .h_11()
        .w_full()
        .py_0p5()
        .pr_2p5()
        .children(render_depth_guides(depth, cx))
        .child(
            h_flex()
                .id(("saved-folder", ix))
                .debug_selector(move || format!("saved-folder-{id}"))
                .group(SAVED_FOLDER_GROUP)
                .role(Role::TreeItem)
                .aria_expanded(expanded)
                .aria_label(tr!(
                    "sidebar.saved.folder_row_aria",
                    name = name.clone(),
                    count = count
                ))
                .size_full()
                .pl(indent(depth) + px(4.))
                .pr_1p5()
                .gap_1p5()
                .items_center()
                .rounded(radius)
                .border_1()
                .border_color(transparent_black())
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .drag_over::<TreeDrag>(move |style, drag, _, cx| {
                    if drag.can_drop_into(Some(id), cx) {
                        style.bg(drop_bg).border_color(primary.opacity(0.45))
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
                    .text_color(if expanded {
                        accent.opacity(0.85)
                    } else {
                        muted
                    })
                    .flex_none(),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .truncate()
                        .child(name.clone()),
                )
                .when(count > 0, |row| {
                    row.child(
                        div()
                            .flex_none()
                            .invisible()
                            .group_hover(SAVED_FOLDER_GROUP, |s| s.visible())
                            .child(
                                Button::new(("saved-folder-run", ix))
                                    .ghost()
                                    .xsmall()
                                    .icon(Icon::new(IconName::Play).size_3p5())
                                    .accessibility_label(tr!("sidebar.saved.menu_run_folder"))
                                    .tooltip(tr!("sidebar.saved.menu_run_folder"))
                                    .on_click(move |_, window, cx| {
                                        cx.stop_propagation();
                                        if let Some(ws) = run_quick.upgrade() {
                                            ws.update(cx, |ws, cx| {
                                                ws.open_runner(Some(id), window, cx)
                                            });
                                        }
                                    }),
                            ),
                    )
                })
                .child(
                    div()
                        .flex_none()
                        .px_1p5()
                        .py_0p5()
                        .rounded_full()
                        .bg(secondary)
                        .text_size(px(11.))
                        .text_color(muted)
                        .child(count.to_string()),
                )
                .context_menu(move |menu, _, cx| {
                    let can_resync = Workspace::resync_spec_path(id, cx).is_some();
                    let new_ws = menu_ws.clone();
                    let export_ws = menu_ws.clone();
                    let openapi_json_ws = menu_ws.clone();
                    let openapi_yaml_ws = menu_ws.clone();
                    let docs_md_ws = menu_ws.clone();
                    let docs_html_ws = menu_ws.clone();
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
                    .item({
                        let sched_ws = menu_ws.clone();
                        PopupMenuItem::new(tr!("schedules.menu_create")).on_click(
                            move |_, window, cx| {
                                if let Some(ws) = sched_ws.upgrade() {
                                    ws.update(cx, |ws, cx| {
                                        ws.open_schedules_for_folder(id, window, cx)
                                    });
                                }
                            },
                        )
                    })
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
                    .item(
                        PopupMenuItem::new(tr!("docs_auth_ui.menu_export_openapi_json")).on_click(
                            move |_, window, cx| {
                                if let Some(ws) = openapi_json_ws.upgrade() {
                                    ws.update(cx, |ws, cx| {
                                        export_folder_document(
                                            ws,
                                            id,
                                            FolderExportFormat::OpenApiJson,
                                            window,
                                            cx,
                                        );
                                    });
                                }
                            },
                        ),
                    )
                    .item(
                        PopupMenuItem::new(tr!("docs_auth_ui.menu_export_openapi_yaml")).on_click(
                            move |_, window, cx| {
                                if let Some(ws) = openapi_yaml_ws.upgrade() {
                                    ws.update(cx, |ws, cx| {
                                        export_folder_document(
                                            ws,
                                            id,
                                            FolderExportFormat::OpenApiYaml,
                                            window,
                                            cx,
                                        );
                                    });
                                }
                            },
                        ),
                    )
                    .item(
                        PopupMenuItem::new(tr!("docs_auth_ui.menu_export_docs_md")).on_click(
                            move |_, window, cx| {
                                if let Some(ws) = docs_md_ws.upgrade() {
                                    ws.update(cx, |ws, cx| {
                                        export_folder_document(
                                            ws,
                                            id,
                                            FolderExportFormat::DocsMarkdown,
                                            window,
                                            cx,
                                        );
                                    });
                                }
                            },
                        ),
                    )
                    .item(
                        PopupMenuItem::new(tr!("docs_auth_ui.menu_export_docs_html")).on_click(
                            move |_, window, cx| {
                                if let Some(ws) = docs_html_ws.upgrade() {
                                    ws.update(cx, |ws, cx| {
                                        export_folder_document(
                                            ws,
                                            id,
                                            FolderExportFormat::DocsHtml,
                                            window,
                                            cx,
                                        );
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

#[allow(clippy::too_many_arguments)]
fn render_request_row(
    ix: usize,
    request: &SavedRequest,
    parent: Option<Ulid>,
    depth: usize,
    selected: bool,
    multi_selected: bool,
    weak: &WeakEntity<Workspace>,
    cx: &App,
) -> AnyElement {
    let active_bg = cx.theme().list_active;
    let hover_bg = cx.theme().list_hover;
    let muted = cx.theme().muted_foreground;
    let primary = cx.theme().primary;
    let multi_bg = crate::ui::tint_bg(primary, 0.14, cx.theme().background, cx);
    let radius = cx.theme().radius;
    let drop_bg = cx.theme().list_active;
    let id = request.id;
    let badge = request.draft.badge();
    let badge_fg = badge_color(badge, cx);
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
        .relative()
        .h_11()
        .w_full()
        .py_0p5()
        .pr_2p5()
        .children(render_depth_guides(depth, cx))
        .child(
            h_flex()
                .id(("saved-row", ix))
                .debug_selector(move || format!("saved-row-{id}"))
                .group(SAVED_ROW_GROUP)
                .relative()
                .role(Role::TreeItem)
                .size_full()
                // 与同层文件夹行的名字对齐：文件夹行前面有箭头 + 图标
                .pl(indent(depth) + px(8.))
                .pr_2()
                .gap_2()
                .items_center()
                .rounded(radius)
                .border_1()
                .border_color(if multi_selected {
                    primary.opacity(0.45)
                } else {
                    transparent_black()
                })
                .cursor_pointer()
                .when(multi_selected, |row| row.bg(multi_bg))
                .when(!multi_selected && selected, |row| row.bg(active_bg))
                .hover(move |style| style.bg(hover_bg))
                .drag_over::<TreeDrag>(move |style, drag, _, cx| {
                    if drag.can_drop_into(parent, cx) {
                        style.bg(drop_bg).border_color(primary.opacity(0.45))
                    } else {
                        style
                    }
                })
                .aria_selected(selected || multi_selected)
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
                .on_click(move |event: &ClickEvent, window, cx| {
                    if let Some(ws) = open.upgrade() {
                        let mods = event.modifiers();
                        if mods.platform || mods.control {
                            ws.update(cx, |ws, cx| ws.toggle_select_saved(id, cx));
                        } else {
                            ws.update(cx, |ws, cx| ws.open_saved(id, window, cx));
                        }
                    }
                })
                .when(selected || multi_selected, |row| {
                    row.child(
                        div()
                            .absolute()
                            .left_0()
                            .top_1p5()
                            .bottom_1p5()
                            .w(px(2.5))
                            .rounded_full()
                            .bg(primary),
                    )
                })
                .when(multi_selected, |row| {
                    row.child(
                        Icon::new(IconName::Check)
                            .size_3p5()
                            .flex_none()
                            .text_color(primary),
                    )
                })
                .child(
                    div()
                        .flex_none()
                        .min_w(px(40.))
                        .px_1p5()
                        .py_0p5()
                        .rounded(radius)
                        .bg(badge_fg.opacity(0.12))
                        .text_color(badge_fg)
                        .text_size(px(10.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_center()
                        .child(badge.label()),
                )
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .child(
                            div()
                                .text_sm()
                                .when(selected, |d| d.font_weight(FontWeight::MEDIUM))
                                .truncate()
                                .child(name),
                        )
                        .child(div().text_xs().text_color(muted).truncate().child(tail)),
                )
                .child(
                    div()
                        .absolute()
                        .right_1()
                        .top_0()
                        .bottom_0()
                        .flex()
                        .items_center()
                        .pl_2()
                        .rounded(radius)
                        .bg(if selected { active_bg } else { hover_bg })
                        .invisible()
                        .group_hover(SAVED_ROW_GROUP, |s| s.visible())
                        .child(
                            Button::new(("saved-delete", ix))
                                .ghost()
                                .xsmall()
                                .icon(IconName::Delete)
                                .accessibility_label(tr!("sidebar.saved.delete"))
                                .tooltip(tr!("sidebar.saved.delete"))
                                .on_click(move |_, window, cx| {
                                    // 不让点击冒泡成"打开"
                                    cx.stop_propagation();
                                    if let Some(ws) = delete.upgrade() {
                                        ws.update(cx, |ws, cx| {
                                            ws.confirm_delete_saved(id, window, cx)
                                        });
                                    }
                                }),
                        ),
                )
                // 对象级命令放右键菜单（设计指南）：与行内按钮是同一组动作，
                // 键盘与辅助技术用户多一条可达路径
                .context_menu(move |menu, _, _| {
                    let open = menu_ws.clone();
                    let dup = menu_ws.clone();
                    let rename = menu_ws.clone();
                    let move_ws = menu_ws.clone();
                    let sched_ws = menu_ws.clone();
                    let delete = menu_ws.clone();
                    menu.item(PopupMenuItem::new(tr!("sidebar.saved.menu_open")).on_click(
                        move |_, window, cx| {
                            if let Some(ws) = open.upgrade() {
                                ws.update(cx, |ws, cx| ws.open_saved(id, window, cx));
                            }
                        },
                    ))
                    .item(
                        PopupMenuItem::new(tr!("collab_tools_ui.sidebar.menu_duplicate")).on_click(
                            move |_, window, cx| {
                                if let Some(ws) = dup.upgrade() {
                                    ws.update(cx, |ws, cx| {
                                        ws.duplicate_saved(id, window, cx);
                                    });
                                }
                            },
                        ),
                    )
                    .item(PopupMenuItem::new(tr!("schedules.menu_create")).on_click(
                        move |_, window, cx| {
                            if let Some(ws) = sched_ws.upgrade() {
                                ws.update(cx, |ws, cx| {
                                    ws.open_schedules_for_request(id, window, cx)
                                });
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FolderExportFormat {
    OpenApiJson,
    OpenApiYaml,
    DocsMarkdown,
    DocsHtml,
}

fn safe_export_stem(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| match c {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect();
    let trimmed = cleaned.trim().trim_matches('.');
    if trimmed.is_empty() {
        "collection".to_string()
    } else {
        trimmed.to_string()
    }
}

/// Renders a folder export document and suggested filename without touching the filesystem.
pub(crate) fn render_folder_export(
    format: FolderExportFormat,
    tree: &getcat_core::folders::Collections,
    id: Ulid,
    saved: &[SavedRequest],
) -> Option<(String, String)> {
    let folder = tree.get(id)?;
    let stem = safe_export_stem(&folder.name);
    match format {
        FolderExportFormat::OpenApiJson => {
            let content = openapi_export::export_openapi_json(tree, id, saved)?;
            Some((format!("{stem}.openapi.json"), content))
        }
        FolderExportFormat::OpenApiYaml => {
            let content = openapi_export::export_openapi_yaml(tree, id, saved)?;
            Some((format!("{stem}.openapi.yaml"), content))
        }
        FolderExportFormat::DocsMarkdown => {
            let content = docs_export::export_markdown(&folder.name, tree, saved, Some(id));
            Some((format!("{stem}.docs.md"), content))
        }
        FolderExportFormat::DocsHtml => {
            let content = docs_export::export_html(&folder.name, tree, saved, Some(id));
            Some((format!("{stem}.docs.html"), content))
        }
    }
}

fn export_folder_document(
    ws: &mut Workspace,
    id: Ulid,
    format: FolderExportFormat,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some((suggested, content)) =
        render_folder_export(format, collections::collections(cx), id, ws.saved())
    else {
        return;
    };
    let dir = std::env::home_dir().unwrap_or_default();
    let rx = cx.prompt_for_new_path(&dir, Some(suggested.as_str()));
    cx.spawn_in(window, async move |this, cx| {
        let Ok(Ok(Some(dest))) = rx.await else {
            return;
        };
        let written = cx
            .background_spawn(async move { std::fs::write(&dest, content) })
            .await;
        if let Err(err) = written {
            let _ = this.update_in(cx, |_, window, cx| {
                let message = tr!("dialog.export.failed", error = err.to_string());
                window.open_dialog(cx, move |dialog, _, _| {
                    dialog
                        .title(tr!("dialog.export.failed_title"))
                        .child(div().text_sm().child(message.clone()))
                        .footer(
                            DialogFooter::new().w_full().justify_end().child(
                                Button::new("export-error-ok")
                                    .primary()
                                    .small()
                                    .label(tr!("common.done"))
                                    .accessibility_label(tr!("common.done"))
                                    .on_click(|_, window, cx| window.close_dialog(cx)),
                            ),
                        )
                });
            });
        }
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use super::{FolderExportFormat, render_folder_export};
    use getcat_core::folders::{Collections, Folder};
    use getcat_core::model::{Method, RequestDraft, ResponseExample, SavedRequest, Ulid};

    #[test]
    fn folder_export_formats_render_openapi_and_docs_with_examples() {
        let mut tree = Collections::default();
        let mut folder = Folder::new("Orders API", None);
        let folder_id = folder.id;
        folder.config.description = "Manage customer orders.".to_string();
        tree.folders.push(folder);

        let mut draft = RequestDraft {
            method: Method::Get,
            url: "https://api.example.com/orders".to_string(),
            description: "Returns a list of orders.".to_string(),
            ..RequestDraft::default()
        };
        draft.url = "https://api.example.com/orders".to_string();
        let mut req = SavedRequest::new("List Orders", draft);
        req.folder = Some(folder_id);
        req.examples.push(ResponseExample {
            id: Ulid::generate(),
            name: "200 OK".into(),
            status: 200,
            status_text: "OK".into(),
            headers: vec![("content-type".into(), "application/json".into())],
            body: r#"[{"id":1}]"#.into(),
            created_at: 1_700_000_000_000,
        });

        let (name_json, json) = render_folder_export(
            FolderExportFormat::OpenApiJson,
            &tree,
            folder_id,
            &[req.clone()],
        )
        .unwrap();
        assert_eq!(name_json, "Orders API.openapi.json");
        assert!(json.contains("\"openapi\": \"3.1.0\""));
        assert!(json.contains("/orders"));

        let (name_yaml, yaml) = render_folder_export(
            FolderExportFormat::OpenApiYaml,
            &tree,
            folder_id,
            &[req.clone()],
        )
        .unwrap();
        assert_eq!(name_yaml, "Orders API.openapi.yaml");
        let (fmt, parsed_yaml) = getcat_core::import::bundle::detect(&yaml)
            .expect("exported OpenAPI YAML must round-trip through bundle::detect");
        assert_eq!(fmt, getcat_core::import::bundle::ImportFormat::OpenApi3);
        assert_eq!(parsed_yaml["openapi"], "3.1.0");
        assert!(parsed_yaml["paths"].get("/orders").is_some());

        let (name_md, md) = render_folder_export(
            FolderExportFormat::DocsMarkdown,
            &tree,
            folder_id,
            &[req.clone()],
        )
        .unwrap();
        assert_eq!(name_md, "Orders API.docs.md");
        assert!(md.contains("Manage customer orders."));
        assert!(md.contains("Returns a list of orders."));

        let (name_html, html) =
            render_folder_export(FolderExportFormat::DocsHtml, &tree, folder_id, &[req]).unwrap();
        assert_eq!(name_html, "Orders API.docs.html");
        assert!(html.contains("<!DOCTYPE html>"));
        assert!(html.contains("Orders API"));
    }
}
