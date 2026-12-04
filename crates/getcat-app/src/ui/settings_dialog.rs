//! 设置对话框：左侧分类（gpui-component `Settings` 自带的侧栏 + 搜索），右侧是具体设置项。
//!
//! App preferences are read and written through [`crate::state::settings`].
//! 主题偏好仍记在 [`Workspace`]（它属于布局状态，写进 `workspace.json`）。

use getcat_core::model::{
    EDITOR_FONT_SIZE_RANGE, HISTORY_BODY_KB_RANGE, HISTORY_ENTRIES_RANGE, LanguagePref, ProxyMode,
    ThemePref, UpdateSourcePref,
};
use gpui_kit::component::{
    ActiveTheme, Disableable, Icon, IconName, IndexPath, Sizable, WindowExt,
    button::{Button, ButtonVariants},
    description_list::DescriptionList,
    dialog::DialogFooter,
    h_flex,
    link::Link,
    progress::Progress,
    select::{SearchableVec, Select, SelectEvent, SelectItem, SelectState},
    setting::{
        NumberFieldOptions, SelectIndex, SettingField, SettingGroup, SettingItem, SettingPage,
        Settings,
    },
    text::TextView,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, Entity, FontWeight, InteractiveElement, IntoElement, ParentElement,
    SharedString, StatefulInteractiveElement as _, Styled, WeakEntity, Window, div, img, px, rems,
};
use gpui_updater_core::UpdateStatus;

use crate::assets::logo_path;
use crate::brand;
use crate::i18n::tr;
use crate::state::settings;
use crate::state::update::{self, InstallKind};
use crate::state::workspace::Workspace;
use crate::theme;
use crate::ui::client_certs_editor::ClientCertsEditor;
use crate::ui::text::{language_label, theme_label, update_source_label};

// 对话框尺寸按像素定：Dialog 的 `w()` 只收 Pixels，内容高度要和它配套，
// 这是设计指南允许的「与外部表面匹配的几何」例外。
const DIALOG_WIDTH: f32 = 760.;
const CONTENT_HEIGHT: f32 = 460.;
/// 「关于」页的 logo 边长：位图资产是 512 px 见方，这里按对话框排版取值（同上，几何例外）。
const LOGO_SIZE: f32 = 56.;

/// 设置对话框的页。判别值必须等于它在 [`PAGE_ORDER`] 里的下标——`default_selected_index`
/// 用 `page as usize` 索引侧栏，错位就会跳到别的页，而编译器看不出来。
/// 目前只有「通用」（默认）与「检查更新」（状态栏更新提示）会被指定打开，其余变体留着对齐页序。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)]
pub enum SettingsPage {
    General = 0,
    Request = 1,
    Data = 2,
    Updates = 3,
    About = 4,
}

/// 侧栏里页的排列顺序，也是 [`render_settings`] 构建页的唯一依据。
/// 加一页 = 加一个枚举变体（判别值接在末尾）+ 在这里排好位置 + 在 `render_settings`
/// 的 match 里给出构造函数；漏了哪一步都有编译错误或测试失败兜住。
const PAGE_ORDER: [SettingsPage; 5] = [
    SettingsPage::General,
    SettingsPage::Request,
    SettingsPage::Data,
    SettingsPage::Updates,
    SettingsPage::About,
];

/// 打开设置对话框（⌘, / 侧栏齿轮），停在「通用」页。
pub fn open_settings(workspace: Entity<Workspace>, window: &mut Window, cx: &mut App) {
    open_settings_page(workspace, SettingsPage::General, window, cx);
}

/// 打开设置对话框并停在指定页（状态栏的更新提示直接跳到「检查更新」）。已有对话框时不叠加第二个。
pub fn open_settings_page(
    workspace: Entity<Workspace>,
    page: SettingsPage,
    window: &mut Window,
    cx: &mut App,
) {
    if window.has_active_dialog(cx) {
        return;
    }
    let weak = workspace.downgrade();
    window.open_dialog(cx, move |dialog, _, _| {
        let weak = weak.clone();
        dialog
            .title(tr!("settings.title"))
            .w(px(DIALOG_WIDTH))
            .content(move |content, _, cx| {
                content.child(div().w_full().h(px(CONTENT_HEIGHT)).child(render_settings(
                    weak.clone(),
                    page,
                    cx,
                )))
            })
            .footer(
                // 不用 DialogClose 包按钮：它外面套了一层 size_full 的 div，会把按钮拉成整行
                DialogFooter::new()
                    .w_full()
                    .justify_between()
                    .child(
                        Button::new("reset-settings")
                            .ghost()
                            .label(tr!("settings.reset"))
                            .on_click(|_, _, cx| settings::reset(cx)),
                    )
                    .child(
                        Button::new("close-settings")
                            .primary()
                            .label(tr!("common.done"))
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    ),
            )
    });
}

fn render_settings(workspace: WeakEntity<Workspace>, page: SettingsPage, _cx: &App) -> Settings {
    // id 按初始页区分：选中页记在按 id 索引的窗口状态里，同一个 id 会复用上一次的选择
    let mut settings = Settings::new(SharedString::from(format!(
        "app-settings-{}",
        page as usize
    )))
    .default_selected_index(SelectIndex {
        page_ix: page as usize,
        group_ix: None,
    })
    .sidebar_width(px(180.));

    // 按 PAGE_ORDER 迭代而不是手写一串 .page(..)：页序只有一个来源，
    // 判别值与下标的对应由 page_discriminants_match_sidebar_order 测试保证
    for entry in PAGE_ORDER {
        settings = settings.page(match entry {
            SettingsPage::General => general_page(workspace.clone()),
            SettingsPage::Request => request_page(),
            SettingsPage::Data => {
                crate::ui::data_directory::page().group(history_group(workspace.clone()))
            }
            SettingsPage::Updates => updates_page(),
            SettingsPage::About => about_page(),
        });
    }
    settings
}

fn general_page(workspace: WeakEntity<Workspace>) -> SettingPage {
    let theme_for_read = workspace.clone();
    let page = SettingPage::new(tr!("settings.general"))
        .icon(IconName::Settings)
        .group(
            SettingGroup::new()
                .title(tr!("settings.appearance"))
                .item(
                    SettingItem::new(
                        tr!("settings.theme"),
                        SettingField::dropdown(
                            ThemePref::ALL
                                .iter()
                                .map(|p| (theme_key(*p), theme_label(*p)))
                                .collect(),
                            move |cx| {
                                theme_for_read
                                    .upgrade()
                                    .map(|ws| theme_key(ws.read(cx).theme()))
                                    .unwrap_or_else(|| theme_key(ThemePref::System))
                            },
                            move |value, cx| {
                                if let Some(ws) = workspace.upgrade() {
                                    let pref = ThemePref::ALL
                                        .iter()
                                        .copied()
                                        .find(|p| theme_key(*p) == value)
                                        .unwrap_or_default();
                                    ws.update(cx, |ws, cx| ws.set_theme_global(pref, cx));
                                }
                            },
                        )
                        .default_value(theme_key(ThemePref::System)),
                    )
                    .description(tr!("settings.theme_desc")),
                )
                .item(
                    SettingItem::new(
                        tr!("settings.language"),
                        SettingField::dropdown(
                            LanguagePref::ALL
                                .iter()
                                .map(|p| (language_key(*p), language_label(*p)))
                                .collect(),
                            |cx| language_key(settings::settings(cx).language),
                            |value, cx| {
                                let pref = LanguagePref::ALL
                                    .iter()
                                    .copied()
                                    .find(|p| language_key(*p) == value)
                                    .unwrap_or_default();
                                settings::update(cx, |s| s.language = pref);
                            },
                        )
                        .default_value(language_key(LanguagePref::System)),
                    )
                    .description(tr!("settings.language_desc")),
                )
                .item(
                    SettingItem::new(
                        tr!("settings.editor_font_family"),
                        SettingField::render(|_, window, cx| editor_font_picker(window, cx)),
                    )
                    .description(tr!("settings.editor_font_family_desc")),
                )
                .item(
                    SettingItem::new(
                        tr!("settings.editor_font_size"),
                        SettingField::number_input(
                            NumberFieldOptions {
                                min: *EDITOR_FONT_SIZE_RANGE.start() as f64,
                                max: *EDITOR_FONT_SIZE_RANGE.end() as f64,
                                step: 1.0,
                            },
                            |cx| settings::settings(cx).editor_font_size as f64,
                            |value, cx| {
                                settings::update(cx, |s| s.editor_font_size = value.round() as u32)
                            },
                        )
                        .default_value(13.0),
                    )
                    .description(tr!("settings.editor_font_size_desc")),
                ),
        );
    #[cfg(target_os = "linux")]
    let page = page.group(linux_system_group());
    page
}

#[derive(Clone)]
struct EditorFontChoice(Option<SharedString>);

impl SelectItem for EditorFontChoice {
    type Value = Option<SharedString>;

    fn title(&self) -> SharedString {
        self.0
            .clone()
            .unwrap_or_else(|| tr!("settings.editor_font_default"))
    }

    fn value(&self) -> &Self::Value {
        &self.0
    }
}

fn editor_font_picker(window: &mut Window, cx: &mut App) -> impl IntoElement + use<> {
    let preferred = settings::settings(cx).editor_font_family;
    let families = theme::editor_font_families(cx);
    let selected_index = match preferred.as_deref() {
        None => Some(IndexPath::default()),
        Some(family) => families
            .iter()
            .position(|name| name == family)
            .map(|index| IndexPath::default().row(index + 1)),
    };
    let state = window.use_keyed_state("editor-font-picker", cx, |window, cx| {
        let items = std::iter::once(EditorFontChoice(None))
            .chain(
                theme::editor_font_families(cx)
                    .iter()
                    .map(|name| EditorFontChoice(Some(name.clone().into()))),
            )
            .collect::<Vec<_>>();
        cx.subscribe_self(
            |_, event: &SelectEvent<SearchableVec<EditorFontChoice>>, cx| {
                if let SelectEvent::Confirm(Some(family)) = event {
                    settings::update(cx, |settings| {
                        settings.editor_font_family = family.as_ref().map(ToString::to_string);
                    });
                }
            },
        )
        .detach();
        SelectState::new(SearchableVec::from(items), selected_index, window, cx).searchable(true)
    });

    let selected_value = selected_index.map(|_| preferred.clone().map(SharedString::from));
    if state.read(cx).selected_value() != selected_value.as_ref() {
        state.update(cx, |state, cx| match &selected_value {
            Some(value) => state.set_selected_value(value, window, cx),
            None => state.set_selected_index(None, window, cx),
        });
    }

    let unavailable = preferred.filter(|_| selected_index.is_none());
    v_flex()
        .w(px(192.))
        .gap_1()
        .child(
            Select::new(&state)
                .id("editor-font")
                .w_full()
                .menu_width(px(240.))
                .accessibility_label(tr!("settings.editor_font_family"))
                .placeholder(tr!("settings.editor_font_default"))
                .search_placeholder(tr!("settings.editor_font_search")),
        )
        .when_some(unavailable, |field, font| {
            field.child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(tr!("settings.editor_font_unavailable", font = font)),
            )
        })
}

/// Linux 专属：「加入应用菜单」开关。真值是 .desktop 文件存不存在，不进 settings.json，
/// 所以「恢复默认」不会碰它——它是对系统做的一件事，不是偏好。
#[cfg(target_os = "linux")]
fn linux_system_group() -> SettingGroup {
    use crate::state::desktop_entry;
    SettingGroup::new().title(tr!("settings.system")).item(
        SettingItem::new(
            tr!("settings.app_menu_entry"),
            SettingField::switch(desktop_entry::installed, |value, cx| {
                desktop_entry::set_installed(cx, value)
            })
            .default_value(false),
        )
        .description(tr!("settings.app_menu_entry_desc")),
    )
}

fn request_page() -> SettingPage {
    SettingPage::new(tr!("settings.request"))
        .icon(IconName::Globe)
        .group(
            SettingGroup::new().title(tr!("settings.timeout")).item(
                SettingItem::new(
                    tr!("settings.timeout_total"),
                    SettingField::number_input(
                        NumberFieldOptions {
                            min: 0.0,
                            max: 3600.0,
                            step: 5.0,
                        },
                        |cx| settings::settings(cx).request.timeout_secs as f64,
                        |value, cx| {
                            settings::update(cx, |s| {
                                s.request.timeout_secs = value.max(0.0).round() as u64
                            })
                        },
                    )
                    .default_value(30.0),
                )
                .description(tr!("settings.timeout_desc")),
            ),
        )
        .group(
            SettingGroup::new()
                .title(tr!("settings.redirects"))
                .item(
                    SettingItem::new(
                        tr!("settings.follow_redirects"),
                        SettingField::switch(
                            |cx| settings::settings(cx).request.follow_redirects,
                            |value, cx| {
                                settings::update(cx, |s| s.request.follow_redirects = value)
                            },
                        )
                        .default_value(true),
                    )
                    .description(tr!("settings.follow_redirects_desc")),
                )
                .item(SettingItem::new(
                    tr!("settings.max_redirects"),
                    SettingField::number_input(
                        NumberFieldOptions {
                            min: 1.0,
                            max: 50.0,
                            step: 1.0,
                        },
                        |cx| settings::settings(cx).request.max_redirects as f64,
                        |value, cx| {
                            settings::update(cx, |s| {
                                s.request.max_redirects = value.clamp(1.0, 50.0).round() as u32
                            })
                        },
                    )
                    .default_value(10.0),
                )),
        )
        .group(
            SettingGroup::new().title(tr!("settings.security")).item(
                SettingItem::new(
                    tr!("settings.verify_tls"),
                    SettingField::switch(
                        |cx| settings::settings(cx).request.verify_tls,
                        |value, cx| settings::update(cx, |s| s.request.verify_tls = value),
                    )
                    .default_value(false),
                )
                .description(tr!("settings.verify_tls_desc")),
            ),
        )
        .group(
            SettingGroup::new().title(tr!("settings.cookies")).item(
                SettingItem::new(
                    tr!("settings.cookies_enabled"),
                    SettingField::switch(
                        |cx| settings::settings(cx).request.cookies_enabled,
                        |value, cx| settings::update(cx, |s| s.request.cookies_enabled = value),
                    )
                    .default_value(true),
                )
                .description(tr!("settings.cookies_enabled_desc")),
            ),
        )
        .group(proxy_group())
        .group(
            SettingGroup::new()
                .title(tr!("settings.client_certs"))
                .description(tr!("settings.client_certs_desc"))
                .item(SettingItem::render(|_, window, cx| {
                    window
                        .use_keyed_state("client-certs-editor", cx, |window, cx| {
                            ClientCertsEditor::new(window, cx)
                        })
                        .into_any_element()
                })),
        )
}

/// 「数据」页里的历史分组：保留条数、保存响应（开关 + 正文上限）、清空历史。
fn history_group(workspace: WeakEntity<Workspace>) -> SettingGroup {
    SettingGroup::new()
        .title(tr!("settings.history"))
        .item(SettingItem::new(
            tr!("settings.history_max_entries"),
            SettingField::number_input(
                NumberFieldOptions {
                    min: *HISTORY_ENTRIES_RANGE.start() as f64,
                    max: *HISTORY_ENTRIES_RANGE.end() as f64,
                    step: 10.0,
                },
                |cx| settings::settings(cx).history.clamped().max_entries as f64,
                |value, cx| {
                    settings::update(cx, |s| {
                        s.history.max_entries = value.max(0.0).round() as usize;
                        s.history = s.history.clamped();
                    })
                },
            )
            .default_value(200.0),
        ))
        .item(
            SettingItem::new(
                tr!("settings.history_save_responses"),
                SettingField::switch(
                    |cx| settings::settings(cx).history.save_responses,
                    |value, cx| settings::update(cx, |s| s.history.save_responses = value),
                )
                .default_value(false),
            )
            .description(tr!("settings.history_save_responses_desc")),
        )
        .item(SettingItem::new(
            tr!("settings.history_max_body_kb"),
            SettingField::number_input(
                NumberFieldOptions {
                    min: *HISTORY_BODY_KB_RANGE.start() as f64,
                    max: *HISTORY_BODY_KB_RANGE.end() as f64,
                    step: 256.0,
                },
                |cx| settings::settings(cx).history.clamped().max_body_kb as f64,
                |value, cx| {
                    settings::update(cx, |s| {
                        s.history.max_body_kb = value.max(0.0).round() as u32;
                        s.history = s.history.clamped();
                    })
                },
            )
            .default_value(1024.0),
        ))
        .item(SettingItem::render(move |_, window, cx| {
            // 两步确认：设置本身就是对话框，不再叠一层确认框
            let armed = window.use_keyed_state("clear-history-armed", cx, |_, _| false);
            let is_armed = *armed.read(cx);
            let count = workspace
                .upgrade()
                .map_or(0, |ws| ws.read(cx).history().len());
            let ws = workspace.clone();
            let label = if is_armed {
                tr!("settings.history_clear_confirm")
            } else {
                tr!("settings.history_clear", count = count)
            };
            h_flex().w_full().justify_end().child(
                Button::new("settings-clear-history")
                    .small()
                    .when(is_armed, |b| b.danger())
                    .when(!is_armed, |b| b.outline())
                    .label(label.clone())
                    .accessibility_label(label)
                    .disabled(count == 0)
                    .on_click(move |_, _, cx| {
                        if *armed.read(cx) {
                            if let Some(ws) = ws.upgrade() {
                                ws.update(cx, |ws, cx| ws.clear_history(cx));
                            }
                            armed.update(cx, |a, _| *a = false);
                        } else {
                            armed.update(cx, |a, _| *a = true);
                        }
                        cx.refresh_windows();
                    }),
            )
        }))
}

fn proxy_mode_key(mode: ProxyMode) -> SharedString {
    match mode {
        ProxyMode::System => "system".into(),
        ProxyMode::Manual => "manual".into(),
        ProxyMode::None => "none".into(),
    }
}

fn proxy_mode_label(mode: ProxyMode) -> SharedString {
    match mode {
        ProxyMode::System => tr!("settings.proxy_system"),
        ProxyMode::Manual => tr!("settings.proxy_manual"),
        ProxyMode::None => tr!("settings.proxy_none"),
    }
}

/// 代理：模式 + 手动模式下的地址与直连例外。地址不合法时在下方给出错误（请求会失败而不是悄悄直连）。
fn proxy_group() -> SettingGroup {
    SettingGroup::new()
        .title(tr!("settings.proxy"))
        .item(
            SettingItem::new(
                tr!("settings.proxy_mode"),
                SettingField::dropdown(
                    ProxyMode::ALL
                        .iter()
                        .map(|m| (proxy_mode_key(*m), proxy_mode_label(*m)))
                        .collect(),
                    |cx| proxy_mode_key(settings::settings(cx).request.proxy.mode),
                    |value, cx| {
                        let mode = ProxyMode::ALL
                            .iter()
                            .copied()
                            .find(|m| proxy_mode_key(*m) == value)
                            .unwrap_or_default();
                        settings::update(cx, |s| s.request.proxy.mode = mode);
                    },
                )
                .default_value(proxy_mode_key(ProxyMode::System)),
            )
            .description(tr!("settings.proxy_mode_desc")),
        )
        .item(
            SettingItem::new(
                tr!("settings.proxy_url"),
                SettingField::input(
                    |cx| settings::settings(cx).request.proxy.url.into(),
                    |value, cx| settings::update(cx, |s| s.request.proxy.url = value.to_string()),
                ),
            )
            .description(tr!("settings.proxy_url_desc")),
        )
        .item(
            SettingItem::new(
                tr!("settings.proxy_no_proxy"),
                SettingField::input(
                    |cx| settings::settings(cx).request.proxy.no_proxy.into(),
                    |value, cx| {
                        settings::update(cx, |s| s.request.proxy.no_proxy = value.to_string())
                    },
                ),
            )
            .description(tr!("settings.proxy_no_proxy_desc")),
        )
        .item(SettingItem::render(|_, _, cx| {
            let error = settings::settings(cx).request.proxy.validate().err();
            div()
                .id("proxy-error")
                .text_xs()
                .text_color(cx.theme().danger)
                .when_some(error, |d, e| {
                    d.child(tr!("settings.proxy_invalid", error = e.to_string()))
                })
        }))
}

/// 「检查更新」页：启动时自动检查的开关 + 当前状态与动作。
///
/// group 不给标题：页名已经是「检查更新」，再套一层「更新」只是重复。
fn updates_page() -> SettingPage {
    SettingPage::new(tr!("settings.updates_page"))
        .icon(IconName::ArrowDown)
        .group(
            SettingGroup::new()
                .item(
                    SettingItem::new(
                        tr!("settings.check_on_launch"),
                        SettingField::switch(
                            |cx| settings::settings(cx).check_updates_on_launch,
                            |value, cx| settings::update(cx, |s| s.check_updates_on_launch = value),
                        )
                        .default_value(true),
                    )
                    .description(tr!("settings.check_on_launch_desc")),
                )
                .item(
                    SettingItem::new(
                        tr!("settings.update_source"),
                        SettingField::dropdown(
                            UpdateSourcePref::ALL
                                .iter()
                                .map(|p| (update_source_key(*p), update_source_label(*p)))
                                .collect(),
                            |cx| update_source_key(settings::settings(cx).update_source),
                            |value, cx| {
                                let pref = UpdateSourcePref::ALL
                                    .iter()
                                    .copied()
                                    .find(|p| update_source_key(*p) == value)
                                    .unwrap_or_default();
                                settings::update(cx, |s| s.update_source = pref);
                            },
                        )
                        .default_value(update_source_key(UpdateSourcePref::Auto)),
                    )
                    .description(tr!("settings.update_source_desc")),
                )
                .item(SettingItem::render(|_, _, cx| render_update_row(cx)))
                // 应用内更新失败（网络、权限、签名校验…）时的退路：官网下载页始终可达，
                // 不依赖 GitHub，常驻显示而不是只在出错时出现
                .item(SettingItem::render(|_, _, cx| {
                    h_flex()
                        .w_full()
                        .gap_3()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .min_w_0()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(tr!("settings.update_trouble")),
                        )
                        .child(download_link())
                })),
        )
}

fn about_page() -> SettingPage {
    SettingPage::new(tr!("settings.about"))
        .icon(IconName::Info)
        .group(
            SettingGroup::new()
                .title(brand::APP_NAME)
                .item(SettingItem::render(|_, _, cx| {
                    let muted = cx.theme().muted_foreground;
                    v_flex()
                        .gap_4()
                        .text_sm()
                        .child(
                            h_flex()
                                .gap_3()
                                .items_center()
                                // 位图 logo 走 img()：svg() 是单色蒙版，多色 logo 用不了
                                .child(
                                    img(logo_path(cx.theme().is_dark()))
                                        .size(px(LOGO_SIZE))
                                        .flex_none(),
                                )
                                .child(
                                    v_flex()
                                        .min_w_0()
                                        .gap_0p5()
                                        .child(
                                            div()
                                                .text_base()
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .child(brand::APP_NAME),
                                        )
                                        .child(
                                            div()
                                                .text_xs()
                                                .text_color(muted)
                                                .child(tr!("settings.about_blurb")),
                                        ),
                                ),
                        )
                        .child(
                            DescriptionList::new()
                                .columns(1)
                                .bordered(false)
                                .small()
                                .label_width(rems(4.))
                                .item(tr!("settings.version"), env!("CARGO_PKG_VERSION"), 1)
                                .item(tr!("settings.author"), brand::AUTHOR, 1)
                                .item(tr!("settings.license"), brand::LICENSE, 1),
                        )
                        // 加星邀请：一句话 + 加星按钮，项目主页链接并排放在按钮右侧
                        .child(
                            v_flex()
                                .gap_2()
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(muted)
                                        .child(tr!("settings.star_prompt")),
                                )
                                .child(
                                    h_flex()
                                        .gap_3()
                                        .items_center()
                                        .child(star_button())
                                        .child(website_link())
                                        .child(repo_link()),
                                ),
                        )
                })),
        )
}

/// 「在 GitHub 上加星」按钮：GitHub 的加星入口就在仓库首页，所以直接打开 [`brand::REPO_URL`]。
fn star_button() -> Button {
    Button::new("star-repo")
        .outline()
        .small()
        .icon(IconName::Star)
        .label(tr!("settings.star_button"))
        .on_click(|_, _, cx| cx.open_url(brand::REPO_URL))
}

/// 项目主页链接：和发布页链接同一个形状（`Link` + 外链图标），只是换了图标与地址。
fn repo_link() -> Link {
    Link::new("repo-link")
        .href(brand::REPO_URL)
        .text_sm()
        .child(
            h_flex()
                .gap_1()
                .items_center()
                .child(Icon::new(IconName::Github).size_3p5())
                .child(tr!("settings.repository")),
        )
}

/// 官网链接：与项目主页链接同形（前置图标），放在它前面。
fn website_link() -> Link {
    Link::new("website-link")
        .href(brand::WEBSITE_URL)
        .text_sm()
        .child(
            h_flex()
                .gap_1()
                .items_center()
                .child(Icon::new(IconName::Globe).size_3p5())
                .child(tr!("settings.website")),
        )
}

/// 官网下载页链接：与发布页链接同形（后置外链图标）。
fn download_link() -> Link {
    Link::new("official-download")
        .href(brand::DOWNLOAD_URL)
        .text_sm()
        .flex_shrink_0()
        .child(
            h_flex()
                .gap_1()
                .items_center()
                .child(tr!("settings.official_download"))
                .child(Icon::new(IconName::ExternalLink).size_3p5()),
        )
}

/// 「更新」组的状态行：左侧一句话状态，右侧按当前状态给出动作；下载中在下方画进度条。
pub(crate) fn render_update_row(cx: &App) -> AnyElement {
    let muted = cx.theme().muted_foreground;
    let danger = cx.theme().danger;

    let releases_href = update::release_page_url(cx);

    if !update::supported(cx) {
        return h_flex()
            .w_full()
            .gap_3()
            .items_center()
            .justify_between()
            .child(
                div()
                    .text_sm()
                    .text_color(muted)
                    .child(tr!("settings.update_unsupported")),
            )
            .child(releases_button("open-releases", releases_href))
            .into_any_element();
    }

    let status = update::status(cx);
    let kind = update::install_kind_of(cx);
    let line = update::status_line(&status, env!("CARGO_PKG_VERSION"));
    let is_error = matches!(status, UpdateStatus::Errored(_));

    let mut actions = h_flex().gap_2().items_center().flex_shrink_0();
    match &status {
        UpdateStatus::Idle | UpdateStatus::UpToDate => actions = actions.child(check_button(false)),
        UpdateStatus::Checking => actions = actions.child(check_button(true)),
        UpdateStatus::Available(_) => {
            let install = Button::new("install-update")
                .small()
                .label(tr!("settings.install_update"));
            actions = actions
                .child(if kind == InstallKind::Installed {
                    install
                        .primary()
                        .on_click(|_, _, cx| update::download_and_install(cx))
                } else {
                    install.outline().disabled(true)
                })
                .child(releases_button("open-releases", releases_href.clone()));
        }
        UpdateStatus::Downloading { .. } | UpdateStatus::Installing => {}
        UpdateStatus::Staged(_) => {
            actions = actions.child(
                Button::new("restart-update")
                    .primary()
                    .small()
                    .label(tr!("settings.restart"))
                    .on_click(|_, _, cx| update::restart(cx)),
            );
        }
        UpdateStatus::Errored(_) => {
            actions = actions
                .child(
                    Button::new("retry-update")
                        .outline()
                        .small()
                        .label(tr!("settings.retry"))
                        .on_click(|_, _, cx| update::check(cx)),
                )
                .child(releases_button("open-releases", releases_href.clone()));
        }
        _ => {}
    }

    let note = match (&status, kind) {
        (UpdateStatus::Available(_), InstallKind::DevBuild) => {
            Some(tr!("settings.update_dev_build"))
        }
        (UpdateStatus::Available(_), InstallKind::Translocated) => {
            Some(tr!("settings.update_translocated"))
        }
        _ => None,
    };
    let percent = update::progress_percent(&status);
    let indeterminate = matches!(
        status,
        UpdateStatus::Downloading { total: None, .. } | UpdateStatus::Installing
    );

    let release_notes = update::available_release_notes(cx);

    v_flex()
        .w_full()
        .gap_2()
        .child(
            h_flex()
                .w_full()
                .gap_3()
                .items_center()
                .justify_between()
                .child(
                    v_flex()
                        .min_w_0()
                        .gap_0p5()
                        .child(
                            div()
                                .text_sm()
                                .when(is_error, |d| d.text_color(danger))
                                .child(line),
                        )
                        .when_some(note, |v, note| {
                            v.child(div().text_xs().text_color(muted).child(note))
                        }),
                )
                .child(actions),
        )
        .when_some(percent, |v, pct| {
            v.child(Progress::new("update-progress").value(pct))
        })
        .when(indeterminate, |v| {
            v.child(Progress::new("update-progress").loading(true))
        })
        .when_some(release_notes, |v, (version, notes)| {
            v.child(render_release_notes_card(&version, notes, cx))
        })
        .into_any_element()
}

/// 新版本更新说明卡片：按当前界面语言展示提取出的 Markdown，独立滚动以免挤压设置页。
fn render_release_notes_card(
    version: &gpui_updater_core::Version,
    notes: String,
    cx: &App,
) -> AnyElement {
    let locale = crate::i18n::current(cx);
    // id 同时包含版本号与语言：用户在设置里切换语言时强制重新解析 Markdown，不复用旧语种缓存
    let markdown_id = SharedString::from(format!("update-release-notes-{version}-{locale}"));

    v_flex()
        .w_full()
        .mt_1()
        .rounded(cx.theme().radius)
        .border_1()
        .border_color(cx.theme().border)
        .bg(cx.theme().secondary)
        .overflow_hidden()
        .child(
            h_flex()
                .w_full()
                .px_3()
                .py_2()
                .border_b_1()
                .border_color(cx.theme().border)
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(cx.theme().foreground)
                        .child(tr!("settings.whats_new", version = version)),
                ),
        )
        .child(
            div()
                .id("update-release-notes-scroll")
                .w_full()
                .max_h(px(220.))
                .overflow_y_scroll()
                .p_3()
                .text_xs()
                .child(TextView::markdown(markdown_id, notes).selectable(true)),
        )
        .into_any_element()
}

fn check_button(checking: bool) -> Button {
    Button::new("check-updates")
        .outline()
        .small()
        .label(tr!("settings.check_updates"))
        .loading(checking)
        .on_click(|_, _, cx| update::check(cx))
}

/// 发布页是外部网页：按设计指南用 `Link`（手型光标、下划线），不是 Button。
fn releases_button(id: &'static str, href: SharedString) -> Link {
    Link::new(id).href(href).text_sm().child(
        h_flex()
            .gap_1()
            .items_center()
            .child(tr!("settings.releases"))
            .child(Icon::new(IconName::ExternalLink).size_3p5()),
    )
}

fn language_key(pref: LanguagePref) -> SharedString {
    match pref {
        LanguagePref::System => "system".into(),
        LanguagePref::English => "en".into(),
        LanguagePref::Chinese => "zh-CN".into(),
        LanguagePref::TraditionalChinese => "zh-TW".into(),
        LanguagePref::Japanese => "ja".into(),
        LanguagePref::French => "fr".into(),
    }
}

fn update_source_key(pref: UpdateSourcePref) -> SharedString {
    match pref {
        UpdateSourcePref::Auto => "auto".into(),
        UpdateSourcePref::Global => "global".into(),
        UpdateSourcePref::ChinaMirror => "china_mirror".into(),
    }
}

fn theme_key(pref: ThemePref) -> SharedString {
    match pref {
        ThemePref::System => "system".into(),
        ThemePref::Light => "light".into(),
        ThemePref::Dark => "dark".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `default_selected_index` 拿 `page as usize` 当侧栏下标，而侧栏顺序来自 `PAGE_ORDER`。
    /// 两者一旦错位，「跳到检查更新」会打开别的页，且没有任何编译期提示——所以在这里钉住。
    #[test]
    fn page_discriminants_match_sidebar_order() {
        for (ix, page) in PAGE_ORDER.iter().enumerate() {
            assert_eq!(
                *page as usize, ix,
                "{page:?} 的判别值与它在 PAGE_ORDER 里的位置对不上"
            );
        }
    }

    /// 右侧图标栏的更新按钮跳的是「检查更新」页；这一条同时确认该页确实还在 PAGE_ORDER 里。
    #[test]
    fn updates_page_is_reachable_from_the_update_button() {
        assert!(PAGE_ORDER.contains(&SettingsPage::Updates));
        assert!(PAGE_ORDER.contains(&SettingsPage::About));
    }

    /// 更新源下拉的 key 一一对应且能回读；label 两种语言都有文案（缺 key 时 rust-i18n
    /// 会原样返回 key，据此兜住漏配翻译）。
    #[test]
    fn update_source_keys_round_trip_and_labels_are_translated() {
        let _locale = crate::i18n::locale_test_lock();
        for pref in UpdateSourcePref::ALL {
            let key = update_source_key(pref);
            let back = UpdateSourcePref::ALL
                .iter()
                .copied()
                .find(|p| update_source_key(*p) == key);
            assert_eq!(back, Some(pref));
            let label = crate::ui::text::update_source_label(pref);
            assert!(
                !label.contains("update_source"),
                "{pref:?} 的 label 疑似缺翻译：{label}"
            );
        }
    }
}
