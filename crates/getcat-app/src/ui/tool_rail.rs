//! 右侧固定图标栏与侧滑工具抽屉：与左侧的功能栏对称，点图标从右侧栏的左侧边滑出抽屉。
//!
//! 结构照 [`crate::ui::sidebar`] 的图标栏来（窗口底色、不画分隔线——两边的卡片
//! 自己就是边界），区别是没有 logo（那是左上角的品牌位），也更窄：栏宽就是按钮宽（32 px），
//! 16 px 的图标到卡片与窗口边各留 8 px。
//!
//! 底部放两样原本在底部状态栏里的东西：有新版本时的更新按钮，以及请求 / 响应的分栏切换。
//! 状态栏里只剩这两样，挪到这里就能把整条状态栏删掉，窗口少一行；它们和右侧工具一样是
//! 「对当前工作区」的动作，放在右栏底部比放在左栏（主题 / 设置是应用级偏好）更贴切。
//! 用弹性空白与上面的工具按钮隔开，读起来是两组。
//!
//! 抽屉挂在右侧栏左侧的容器里，贴着右侧栏的左边沿弹出：右侧栏始终可见且可点击，
//! 当前打开的功能图标按 [`Selectable::selected`] 保持选中高亮，再点同一图标收起、
//! 点其他图标直接切换。

use gpui_kit::base::actions::Cancel;
use gpui_kit::component::{
    ActiveTheme, Icon, IconName, Selectable, Sizable, ThemeStyled as _,
    button::{Button, ButtonVariants},
    h_flex,
    input::Escape,
    menu::{DropdownMenu as _, PopupMenuItem},
    scroll::ScrollableElement as _,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use getcat_core::model::SplitDirection;

use crate::assets::{ICON_BRACES, ICON_COLUMNS, ICON_COOKIE, ICON_FILE_INPUT, ICON_FOLDER_INPUT};
use crate::i18n::tr;
use crate::state::update;
use crate::state::workspace::{ToolSection, Workspace};
use crate::ui::code_sheet::CODE_SHEET_WIDTH;
use crate::ui::compare_sheet::COMPARE_SHEET_WIDTH;
use crate::ui::cookies_sheet::COOKIES_SHEET_WIDTH;
use crate::ui::curl_sheet::{CURL_SHEET_WIDTH, import_button};
use crate::ui::folder_settings_sheet::FOLDER_SETTINGS_SHEET_WIDTH;
use crate::ui::global_headers_sheet::GLOBAL_HEADERS_SHEET_WIDTH;
use crate::ui::import_sheet::{IMPORT_SHEET_WIDTH, collection_import_button};
use crate::ui::mock_proxy_sheet::MOCK_PROXY_SHEET_WIDTH;
use crate::ui::model_compare_sheet::MODEL_COMPARE_SHEET_WIDTH;
use crate::ui::runner_sheet::RUNNER_SHEET_WIDTH;
use crate::ui::schedules_sheet::SCHEDULES_SHEET_WIDTH;
use crate::ui::settings_dialog::SettingsPage;
use crate::ui::variables_sheet::VARIABLES_SHEET_WIDTH;

impl ToolSection {
    pub fn title(self) -> SharedString {
        match self {
            ToolSection::CodeGen => tr!("tools.code.title"),
            ToolSection::ImportCurl => tr!("tools.import_curl.title"),
            ToolSection::ImportCollection => tr!("tools.import_collection.title"),
            ToolSection::Variables => tr!("tools.variables.title"),
            ToolSection::Cookies => tr!("cookies.title"),
            ToolSection::Runner => tr!("runner.title"),
            ToolSection::Schedules => tr!("schedules.title"),
            ToolSection::ModelCompare => tr!("model_compare.title"),
            ToolSection::MockProxy => tr!("collab_tools_ui.mock.drawer_title"),
            ToolSection::FolderSettings => tr!("folder_settings.title"),
            ToolSection::Compare => tr!("compare.title"),
            ToolSection::GlobalHeaders => tr!("tools.global_headers.title"),
        }
    }

    pub fn width(self) -> f32 {
        match self {
            ToolSection::CodeGen => CODE_SHEET_WIDTH,
            ToolSection::ImportCurl => CURL_SHEET_WIDTH,
            ToolSection::ImportCollection => IMPORT_SHEET_WIDTH,
            ToolSection::Variables => VARIABLES_SHEET_WIDTH,
            ToolSection::Cookies => COOKIES_SHEET_WIDTH,
            ToolSection::Runner => RUNNER_SHEET_WIDTH,
            ToolSection::Schedules => SCHEDULES_SHEET_WIDTH,
            ToolSection::ModelCompare => MODEL_COMPARE_SHEET_WIDTH,
            ToolSection::MockProxy => MOCK_PROXY_SHEET_WIDTH,
            ToolSection::FolderSettings => FOLDER_SETTINGS_SHEET_WIDTH,
            ToolSection::Compare => COMPARE_SHEET_WIDTH,
            ToolSection::GlobalHeaders => GLOBAL_HEADERS_SHEET_WIDTH,
        }
    }

    fn icon(self) -> Icon {
        match self {
            ToolSection::CodeGen => Icon::new(IconName::SquareTerminal),
            // 内置图标集里没有合适的「导入」图形，用补进 AppAssets 的那枚
            ToolSection::ImportCurl => Icon::empty().path(ICON_FILE_INPUT),
            ToolSection::ImportCollection => Icon::empty().path(ICON_FOLDER_INPUT),
            ToolSection::Variables => Icon::empty().path(ICON_BRACES),
            ToolSection::Cookies => Icon::empty().path(ICON_COOKIE),
            ToolSection::Runner => Icon::new(IconName::Play),
            ToolSection::Schedules => Icon::new(gpui_kit::assets::IconName::Clock),
            ToolSection::ModelCompare => Icon::empty().path(ICON_COLUMNS),
            ToolSection::MockProxy => Icon::new(IconName::Network),
            ToolSection::FolderSettings => Icon::new(IconName::Settings),
            ToolSection::Compare => Icon::new(IconName::Copy),
            ToolSection::GlobalHeaders => Icon::new(IconName::Globe),
        }
    }
}

impl Workspace {
    pub fn render_tool_rail(&self, cx: &mut Context<Self>) -> impl IntoElement {
        // 只在「有新版本」与「已装好待重启」时出现；下载 / 安装进度只在「检查更新」页显示，
        // 离线启动得到的错误也不在这里冒出来
        let update_hint = update::hint_version(self.update_status())
            .map(|(version, staged)| (version.to_string(), staged));
        let active_tool = self.open_tool();
        v_flex()
            .id("tool-rail")
            .debug_selector(|| "tool-rail".into())
            .role(Role::Group)
            .aria_label(tr!("tools.rail_aria"))
            // 比左侧图标栏（48 px）窄：这边只有一列图标，没有 logo 撑宽度；
            // 栏宽 = 按钮宽，再窄按钮就被挤压了
            .w_8()
            .h_full()
            .flex_none()
            .items_center()
            .py_2()
            .gap_1()
            .bg(cx.theme().sidebar)
            .children(ToolSection::ALL.iter().map(|section| {
                let section = *section;
                let status_dot = if section == ToolSection::Schedules {
                    let s = self.schedules.read(cx);
                    if s.has_recent_failure() {
                        Some(cx.theme().danger)
                    } else if s.enabled_count() > 0 {
                        Some(cx.theme().success)
                    } else {
                        None
                    }
                } else if section == ToolSection::MockProxy {
                    self.mock_proxy_sheet
                        .as_ref()
                        .is_some_and(|s| s.read(cx).is_any_running())
                        .then_some(cx.theme().success)
                } else {
                    None
                };
                let btn = Button::new(("rail-tool", section as usize))
                    .ghost()
                    .selected(active_tool == Some(section))
                    .icon(section.icon().size_4())
                    // 纯图标按钮：gpui-component 的可访问名称取 accessibility_label.or(label)，
                    // 不会退回 tooltip，必须显式给一份，否则屏幕阅读器读不到名字。
                    .accessibility_label(section.title())
                    .tooltip(section.title())
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.open_tool_section(section, window, cx)
                    }));
                div()
                    .relative()
                    .child(btn)
                    .when_some(status_dot, |d, color| {
                        d.child(
                            div()
                                .absolute()
                                .top_1()
                                .right_1()
                                .size_1p5()
                                .rounded_full_style(cx)
                                .bg(color),
                        )
                    })
            }))
            .child(div().flex_1())
            .when_some(update_hint, |rail, (version, staged)| {
                rail.child(self.render_update_button(version, staged, cx))
            })
            .child(self.render_split_toggle(cx))
    }

    /// 紧贴右侧图标栏左侧边弹出的工具抽屉（半透明遮罩 + 右对齐抽屉面）。
    ///
    /// 挂在右侧栏左侧的 `.relative().overflow_hidden()` 容器内，因此：
    /// - 遮罩与抽屉本体都不会覆盖 `#tool-rail`，右侧栏始终可见、可随时切换或收起；
    /// - 滑入动画从 `right(-100px)` 到 `right(0)` 时，超出容器右边界的部分被裁掉，
    ///   视觉上严格从右侧栏的左侧边滑出；
    /// - 窗口级 `Dialog` / 通知 / 下拉菜单仍由 `Root` 托管在更高层，抽屉里弹确认框不会被压住。
    pub fn render_tool_drawer(
        &self,
        section: ToolSection,
        motion: crate::ui::DrawerMotion,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let body: AnyElement = match section {
            ToolSection::CodeGen => self
                .code_sheet
                .clone()
                .map_or_else(|| div().into_any_element(), |s| s.into_any_element()),
            ToolSection::ImportCurl => self
                .curl_sheet
                .clone()
                .map_or_else(|| div().into_any_element(), |s| s.into_any_element()),
            ToolSection::ImportCollection => self
                .import_sheet
                .clone()
                .map_or_else(|| div().into_any_element(), |s| s.into_any_element()),
            ToolSection::Variables => self
                .variables_sheet
                .clone()
                .map_or_else(|| div().into_any_element(), |s| s.into_any_element()),
            ToolSection::Cookies => self
                .cookies_sheet
                .clone()
                .map_or_else(|| div().into_any_element(), |s| s.into_any_element()),
            ToolSection::Runner => self
                .runner_sheet
                .clone()
                .map_or_else(|| div().into_any_element(), |s| s.into_any_element()),
            ToolSection::Schedules => self
                .schedules_sheet
                .clone()
                .map_or_else(|| div().into_any_element(), |s| s.into_any_element()),
            ToolSection::ModelCompare => self
                .model_compare_sheet
                .clone()
                .map_or_else(|| div().into_any_element(), |s| s.into_any_element()),
            ToolSection::MockProxy => self
                .mock_proxy_sheet
                .clone()
                .map_or_else(|| div().into_any_element(), |s| s.into_any_element()),
            ToolSection::FolderSettings => self
                .folder_settings_sheet
                .clone()
                .map_or_else(|| div().into_any_element(), |s| s.into_any_element()),
            ToolSection::Compare => self
                .compare_sheet
                .clone()
                .map_or_else(|| div().into_any_element(), |s| s.into_any_element()),
            ToolSection::GlobalHeaders => self
                .global_headers_sheet
                .clone()
                .map_or_else(|| div().into_any_element(), |s| s.into_any_element()),
        };
        let footer: Option<AnyElement> = match section {
            ToolSection::ImportCurl => {
                let ready = self
                    .curl_sheet
                    .as_ref()
                    .is_some_and(|s| s.read(cx).draft().is_some());
                Some(
                    import_button(
                        ready,
                        cx.listener(|this, _, window, cx| this.import_curl(window, cx)),
                    )
                    .into_any_element(),
                )
            }
            ToolSection::ImportCollection => {
                let ready = self
                    .import_sheet
                    .as_ref()
                    .is_some_and(|s| s.read(cx).bundle().is_some());
                Some(
                    collection_import_button(
                        ready,
                        cx.listener(|this, _, window, cx| this.import_collection(window, cx)),
                    )
                    .into_any_element(),
                )
            }
            _ => None,
        };

        let surface = v_flex()
            .id("tool-drawer")
            .debug_selector(|| "tool-drawer".into())
            .role(Role::Dialog)
            .aria_label(section.title())
            .absolute()
            .top_0()
            .bottom_0()
            .right_0()
            .w(px(section.width()))
            .max_w_full()
            .when(!motion.exiting, |d| d.occlude())
            .bg(cx.theme().background)
            .border_l_1()
            .border_r_1()
            .border_color(cx.theme().border)
            .shadow_xl()
            .key_context("Sheet")
            .when(!motion.exiting, |d| d.track_focus(&self.tool_drawer_focus))
            .on_action(cx.listener(|this, _: &Cancel, window, cx| {
                this.close_tool_sheet(window, cx);
            }))
            .on_action(cx.listener(|this, _: &Escape, window, cx| {
                this.close_tool_sheet(window, cx);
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
                    .child(div().flex_1().min_w_0().truncate().child(section.title()))
                    .child(
                        Button::new("tool-drawer-close")
                            .small()
                            .ghost()
                            .icon(IconName::Close)
                            .accessibility_label(tr!("common.close"))
                            .tooltip(tr!("common.close"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.close_tool_sheet(window, cx);
                            })),
                    ),
            )
            .child(if section == ToolSection::MockProxy {
                div()
                    .flex_1()
                    .min_h_0()
                    .overflow_hidden()
                    .child(v_flex().size_full().min_h_0().px_4().child(body))
            } else {
                div().flex_1().min_h_0().overflow_hidden().child(
                    v_flex()
                        .size_full()
                        .overflow_y_scrollbar()
                        .px_4()
                        .child(body),
                )
            })
            .when_some(footer, |this, footer| {
                this.child(
                    h_flex()
                        .flex_none()
                        .justify_between()
                        .px_4()
                        .py_3()
                        .w_full()
                        .child(footer),
                )
            });

        let surface = surface
            .right(px(-100.) * (1.0 - motion.progress))
            .opacity(motion.progress);

        div()
            .id("tool-drawer-layer")
            .absolute()
            .inset_0()
            .child(
                div()
                    .id("tool-drawer-overlay")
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
                            cx.listener(|this, _, window, cx| this.close_tool_sheet(window, cx)),
                        )
                    }),
            )
            .child(surface)
    }

    /// 更新按钮：图标 + 右上角一个主色小圆点。名字带版本号；已装好待重启时点了就重启，
    /// 否则打开设置里的「检查更新」页。
    fn render_update_button(
        &self,
        version: String,
        staged: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let (label, hint) = if staged {
            (
                tr!("tools.update_restart", version = version),
                tr!("tools.update_restart_tooltip"),
            )
        } else {
            (
                tr!("tools.update_available", version = version),
                tr!("tools.update_available_tooltip"),
            )
        };
        let tooltip: SharedString = format!("{label} — {hint}").into();
        let button = Button::new(if staged {
            "update-restart"
        } else {
            "update-available"
        })
        .ghost()
        .icon(Icon::new(IconName::ArrowUp).size_4())
        .accessibility_label(label)
        .tooltip(tooltip);
        let button = if staged {
            button.on_click(|_, _, cx| update::restart(cx))
        } else {
            button.on_click(cx.listener(|this, _, window, cx| {
                this.open_settings_page(SettingsPage::Updates, window, cx)
            }))
        };
        div().relative().child(button).child(
            // 6 px 的提示点，贴着按钮右上角；纯装饰，名字已经在按钮上
            div()
                .absolute()
                .top_1()
                .right_1()
                .size_1p5()
                .rounded_full_style(cx)
                .bg(cx.theme().primary),
        )
    }

    /// 请求 / 响应分栏切换：宽屏下保持一键切换（图标画当前布局、名称说点下去会变成哪种）；
    /// 当焦点面板窄于 `NARROW_PANE_WIDTH` 而强制自动上下排列时，按钮同步展示实际的上下布局图标
    /// 与「自动上下」说明，点击弹出菜单允许调整宽屏偏好，避免用户点击后误以为按钮失灵。
    fn render_split_toggle(&self, cx: &mut Context<Self>) -> AnyElement {
        let pref = self.split();
        let auto_stacked = self.active_tab().read(cx).is_auto_stacked();
        if auto_stacked {
            let label = tr!("tools.layout_auto_vertical");
            let ws = cx.entity().downgrade();
            let btn = Button::new("split-toggle")
                .ghost()
                .icon(Icon::new(IconName::PanelBottom).size_4())
                .accessibility_label(label.clone())
                .tooltip(label)
                .dropdown_menu(move |menu, _, _| {
                    let ws_h = ws.clone();
                    let ws_v = ws.clone();
                    menu.item(PopupMenuItem::new(tr!("tools.layout_auto_reason")).disabled(true))
                        .separator()
                        .item(
                            PopupMenuItem::new(tr!("tools.layout_pref_horizontal"))
                                .checked(pref == SplitDirection::Horizontal)
                                .on_click(move |_, _, cx| {
                                    if let Some(ws) = ws_h.upgrade() {
                                        ws.update(cx, |ws, cx| {
                                            ws.set_split(SplitDirection::Horizontal, cx)
                                        });
                                    }
                                }),
                        )
                        .item(
                            PopupMenuItem::new(tr!("tools.layout_pref_vertical"))
                                .checked(pref == SplitDirection::Vertical)
                                .on_click(move |_, _, cx| {
                                    if let Some(ws) = ws_v.upgrade() {
                                        ws.update(cx, |ws, cx| {
                                            ws.set_split(SplitDirection::Vertical, cx)
                                        });
                                    }
                                }),
                        )
                });
            return div()
                .relative()
                .child(btn)
                .child(
                    div()
                        .absolute()
                        .top_1()
                        .right_1()
                        .size_1p5()
                        .rounded_full_style(cx)
                        .bg(cx.theme().muted_foreground),
                )
                .into_any_element();
        }
        let (icon, label, next) = match pref {
            SplitDirection::Horizontal => (
                IconName::PanelRight,
                tr!("tools.layout_to_vertical"),
                SplitDirection::Vertical,
            ),
            SplitDirection::Vertical => (
                IconName::PanelBottom,
                tr!("tools.layout_to_horizontal"),
                SplitDirection::Horizontal,
            ),
        };
        Button::new("split-toggle")
            .ghost()
            .icon(Icon::new(icon).size_4())
            .accessibility_label(label.clone())
            .tooltip(label)
            .on_click(cx.listener(move |this, _, _, cx| this.set_split(next, cx)))
            .into_any_element()
    }
}
