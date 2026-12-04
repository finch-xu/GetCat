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
    ActiveTheme, Icon, IconName, Selectable, Sizable,
    button::{Button, ButtonVariants},
    h_flex,
    input::Input,
    kbd::Kbd,
    menu::{ContextMenuExt as _, PopupMenuItem},
    scroll::Scrollbar,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use getcat_core::model::{SavedRequest, ThemePref, Ulid};

use crate::assets::{ICON_HISTORY, logo_mini_path};
use crate::brand::APP_NAME;
use crate::i18n::tr;
use crate::state::collections;
use crate::state::folder_tree::{self, TreeRow};
use crate::state::request_tab::SendPulse;
use crate::state::request_tab::tab_title;
use crate::state::workspace::{FolderNameTarget, SidebarSection, Workspace};
use crate::templates::{self, TemplateGroup};
use crate::ui::text::theme_label;
use crate::ui::variables_sheet::SheetScope;
use crate::ui::{
    LOGO_WIGGLE_DURATION, badge_color, card, format_duration, logo_wiggle_offset, method_color,
    status_color,
};
use crate::{OpenSettings, SaveRequest, ToggleSidebar};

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
                let tooltip: SharedString = match (section, saved_count, history_count) {
                    (SidebarSection::Saved, n, _) if n > 0 => {
                        tr!("sidebar.saved.title_with_count", count = n)
                    }
                    (SidebarSection::History, _, n) if n > 0 => {
                        tr!("sidebar.history.title_with_count", count = n)
                    }
                    _ => section.title(),
                };
                Button::new(("rail-section", section as usize))
                    .ghost()
                    .selected(expanded && current == section)
                    .icon(section.icon().size_4())
                    .accessibility_label(tooltip.clone())
                    .tooltip(tooltip)
                    .on_click(
                        cx.listener(move |this, _, _, cx| this.open_sidebar_section(section, cx)),
                    )
            }))
            .child(div().flex_1())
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

    /// 卡片里的内容：标题行 + 当前功能的列表。
    fn render_sidebar_body(&self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let section = self.sidebar_section();
        let show_clear_history = section == SidebarSection::History && !self.history().is_empty();
        let show_new_folder = section == SidebarSection::Saved;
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
                                .tooltip(tr!("sidebar.history.clear_all"))
                                .on_click(cx.listener(|this, _, _, cx| this.clear_history(cx))),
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

    /// 历史记录面板：`uniform_list` 虚拟化渲染，每帧 O(可见行)。
    fn render_history_list(&self, cx: &mut Context<Self>) -> AnyElement {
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
        let search = h_flex().flex_none().px_2().pb_2().child(
            Input::new(&self.history_search)
                .small()
                .cleanable(true)
                .prefix(
                    Icon::new(IconName::Search)
                        .size_4()
                        .text_color(cx.theme().muted_foreground),
                )
                .aria_label(tr!("sidebar.history.search_aria")),
        );
        let history = self.visible_history();
        if history.is_empty() {
            return v_flex()
                .flex_1()
                .min_h_0()
                .child(search)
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
        let weak = cx.entity().downgrade();
        let mark = self.compare_mark;
        let list = uniform_list("history-list", history.len(), move |range, _window, cx| {
            let hover_bg = cx.theme().list_hover;
            let muted = cx.theme().muted_foreground;
            let danger = cx.theme().danger;
            let radius = cx.theme().radius;
            range
                .map(|ix| {
                    let entry = &history[ix];
                    let id = entry.id;
                    let badge = entry.draft.badge();
                    let url = entry.draft.url.clone();
                    let display_url = if url.is_empty() {
                        tab_title(&url)
                    } else {
                        SharedString::from(url.clone())
                    };
                    let duration =
                        format_duration(std::time::Duration::from_millis(entry.duration_ms));
                    let status = entry.status;
                    let open = weak.clone();
                    let delete = weak.clone();
                    let menu_ws = weak.clone();
                    let has_body = entry.response.as_ref().is_some_and(|r| r.body_file);

                    div().h_11().w_full().py_0p5().child(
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
                                    .child(badge.label()),
                            )
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .child(div().text_sm().truncate().child(display_url))
                                    .child(
                                        h_flex()
                                            .gap_2()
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
                                            .child(div().text_color(muted).child(duration)),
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
                            .context_menu(move |menu, _, _| {
                                let open = menu_ws.clone();
                                let save = menu_ws.clone();
                                let delete = menu_ws.clone();
                                let with_current = menu_ws.clone();
                                let mark_ws = menu_ws.clone();
                                let with_marked = menu_ws.clone();
                                let can_pair = has_body && mark.is_some_and(|m| m != id);
                                menu.item(
                                    PopupMenuItem::new(tr!("sidebar.history.menu_open")).on_click(
                                        move |_, window, cx| {
                                            if let Some(ws) = open.upgrade() {
                                                ws.update(cx, |ws, cx| {
                                                    ws.open_history_entry(id, window, cx)
                                                });
                                            }
                                        },
                                    ),
                                )
                                .item(
                                    PopupMenuItem::new(tr!("sidebar.history.menu_save")).on_click(
                                        move |_, window, cx| {
                                            if let Some(ws) = save.upgrade() {
                                                ws.update(cx, |ws, cx| {
                                                    ws.save_history_entry(id, window, cx)
                                                });
                                            }
                                        },
                                    ),
                                )
                                .separator()
                                .item(
                                    PopupMenuItem::new(tr!("sidebar.history.compare_current"))
                                        .disabled(!has_body)
                                        .on_click(move |_, window, cx| {
                                            if let Some(ws) = with_current.upgrade() {
                                                ws.update(cx, |ws, cx| {
                                                    ws.compare_history_with_current(id, window, cx)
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
                                                    ws.compare_history_with_marked(id, window, cx)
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
        let rows = Rc::new(self.tree_rows(cx));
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
    let can_resync = Workspace::resync_spec_path(id, cx).is_some();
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
                .context_menu(move |menu, _, _| {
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
