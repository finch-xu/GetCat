//! 设置对话框：双栏布局（左栏仅一级分类 + 搜索、右侧卡片分组设置项与「关于」子视图）。
//!
//! App preferences are read and written through [`crate::state::settings`].
//! 主题偏好仍记在 [`Workspace`]（它属于布局状态，写进 `workspace.json`）。

use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use getcat_core::model::{
    AppSettings, ColorScheme, DnsMode, EDITOR_FONT_SIZE_RANGE, HISTORY_BODY_KB_RANGE,
    HISTORY_ENTRIES_RANGE, HttpVersionPref, KeyValue, LanguagePref, LlmContentMode, LlmViewMode,
    ProxyMode, RenderMode, ThemePref, UI_FONT_SIZE_RANGE, UpdateSourcePref,
};
use gpui_kit::base::SelectableText;
use gpui_kit::component::{
    ActiveTheme, Disableable, Icon, IconName, IndexPath, Sizable, ThemeStyled as _, WindowExt,
    button::{Button, ButtonVariants},
    checkbox::Checkbox,
    dialog::DialogFooter,
    h_flex,
    input::{Escape, Input, InputEvent, InputState, NumberInput},
    kbd::Kbd,
    link::Link,
    menu::{DropdownMenu, PopupMenuItem},
    progress::Progress,
    scroll::Scrollbar,
    select::{SearchableVec, Select, SelectEvent, SelectItem, SelectState},
    switch::Switch,
    tab::{Tab, TabBar},
    tag::Tag,
    text::TextView,
    tooltip::Tooltip,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    Anchor, AnyElement, App, AppContext as _, ClipboardItem, Context, Entity, FontWeight, Global,
    InteractiveElement, IntoElement, Keystroke, ParentElement, PathPromptOptions, Render, Role,
    ScrollHandle, ScrollStrategy, SharedString, StatefulInteractiveElement as _, Styled,
    Subscription, UniformListScrollHandle, WeakEntity, Window, WindowId, div, img, point, px, rems,
};
use gpui_updater_core::UpdateStatus;

use crate::assets::logo_path;
use crate::brand;
use crate::i18n::{Locale, tr};
use crate::shortcuts::{self, ShortcutGroup, ShortcutValidationError};
use crate::state::settings;
use crate::state::update::{self, InstallKind};
use crate::state::workspace::Workspace;
use crate::state::workspaces::{self, KeychainMigrationStatus};
use crate::theme;
use crate::ui::client_certs_editor::ClientCertsEditor;
use crate::ui::data_directory;
use crate::ui::dns_editor::DnsConfigEditor;
use crate::ui::text::{
    color_scheme_label, language_label, render_mode_label, theme_label, update_source_label,
};
use crate::ui::third_party;

// 对话框尺寸按像素定：Dialog 的 `w()` 只收 Pixels，内容高度要和它配套，
// 这是设计指南允许的「与外部表面匹配的几何」例外。
const DIALOG_WIDTH: f32 = 800.;
const CONTENT_HEIGHT: f32 = 540.;
const LEFT_NAV_WIDTH: f32 = 160.;
/// Extra right padding for scrollable content areas so the gap between cards and the
/// overlay vertical scrollbar thumb (`4px` inset + `6..8px` thumb width in `gpui-base`)
/// stays balanced with the left padding.
pub(crate) const SCROLLBAR_RIGHT_RESERVE: f32 = 12.;

/// Inner corner radius for the left sidebar inside the outer `border_1` + `radius_lg` frame.
fn sidebar_inner_radius(outer_radius: gpui_kit::Pixels) -> gpui_kit::Pixels {
    (outer_radius - px(1.)).max(px(0.))
}

/// Left and right padding for scrollable Settings pages (`pl` matches header `px_5`,
/// while `pr` adds [`SCROLLBAR_RIGHT_RESERVE`] for the overlay vertical scrollbar).
fn scroll_content_paddings(rem_size: gpui_kit::Pixels) -> (gpui_kit::Pixels, gpui_kit::Pixels) {
    let left = rem_size * 1.25;
    (left, left + px(SCROLLBAR_RIGHT_RESERVE))
}
/// 「关于」页的 logo 边长：位图资产是 512 px 见方，这里按对话框排版取值（同上，几何例外）。
const LOGO_SIZE: f32 = 44.;

/// 设置对话框的一级页面。判别值必须等于它在 [`PAGE_ORDER`] 里的下标。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsPage {
    General = 0,
    Request = 1,
    Data = 2,
    Shortcuts = 3,
    Updates = 4,
    About = 5,
}

impl SettingsPage {
    fn label(self) -> SharedString {
        match self {
            SettingsPage::General => tr!("settings.general"),
            SettingsPage::Request => tr!("settings.request"),
            SettingsPage::Data => tr!("settings.data"),
            SettingsPage::Shortcuts => tr!("settings.shortcuts"),
            SettingsPage::Updates => tr!("settings.updates_page"),
            SettingsPage::About => tr!("settings.about"),
        }
    }

    fn subtitle(self) -> SharedString {
        match self {
            SettingsPage::General => tr!("settings.general_subtitle"),
            SettingsPage::Request => tr!("settings.request_subtitle"),
            SettingsPage::Data => tr!("settings.data_subtitle"),
            SettingsPage::Shortcuts => tr!("settings.shortcuts_subtitle"),
            SettingsPage::Updates => tr!("settings.updates_subtitle"),
            SettingsPage::About => tr!("settings.about_subtitle"),
        }
    }

    fn icon(self) -> gpui_kit::assets::IconName {
        match self {
            SettingsPage::General => IconName::Settings.into(),
            SettingsPage::Request => IconName::Globe.into(),
            SettingsPage::Data => IconName::HardDrive.into(),
            SettingsPage::Shortcuts => gpui_kit::assets::IconName::Keyboard,
            SettingsPage::Updates => IconName::ArrowDown.into(),
            SettingsPage::About => IconName::Info.into(),
        }
    }
}

/// 侧栏一级菜单的排列顺序，也是设置页构建的唯一依据。
const PAGE_ORDER: [SettingsPage; 6] = [
    SettingsPage::General,
    SettingsPage::Request,
    SettingsPage::Data,
    SettingsPage::Shortcuts,
    SettingsPage::Updates,
    SettingsPage::About,
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AboutSubview {
    None,
    AppLicense,
    ThirdParty,
}

#[derive(Default)]
struct ActiveSettingsDialog {
    window_id: Option<WindowId>,
    view: Option<WeakEntity<SettingsDialogView>>,
}

impl Global for ActiveSettingsDialog {}

#[cfg(all(test, target_os = "macos"))]
pub(crate) fn active_settings_page(cx: &App) -> Option<SettingsPage> {
    let active = cx.try_global::<ActiveSettingsDialog>()?;
    let view = active.view.as_ref()?.upgrade()?;
    Some(view.read(cx).active_page)
}

/// 打开设置对话框（⌘, / 侧栏齿轮），停在「通用」页。
pub fn open_settings(workspace: Entity<Workspace>, window: &mut Window, cx: &mut App) {
    open_settings_page(workspace, SettingsPage::General, window, cx);
}

/// 打开设置对话框并停在指定页（状态栏的更新提示直接跳到「检查更新」）。已有设置弹窗时切页，有其它对话框时不叠加第二个。
pub fn open_settings_page(
    workspace: Entity<Workspace>,
    page: SettingsPage,
    window: &mut Window,
    cx: &mut App,
) {
    if window.has_active_dialog(cx) {
        let current_window_id = window.window_handle().window_id();
        if let Some(active) = cx.try_global::<ActiveSettingsDialog>()
            && active.window_id == Some(current_window_id)
            && let Some(view) = active.view.as_ref().and_then(WeakEntity::upgrade)
        {
            view.update(cx, |v, cx| v.set_page(page, cx));
        }
        return;
    }
    let weak = workspace.downgrade();
    let view = cx.new(|cx| SettingsDialogView::new(weak, page, window, cx));
    cx.set_global(ActiveSettingsDialog {
        window_id: Some(window.window_handle().window_id()),
        view: Some(view.downgrade()),
    });
    window.open_dialog(cx, move |dialog, _, _| {
        let view = view.clone();
        dialog
            .title(tr!("settings.title"))
            .w(px(DIALOG_WIDTH))
            .content(move |content, _, _| content.child(view.clone()))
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

#[derive(Debug, Clone, PartialEq, Eq)]
struct ShortcutConflict {
    target_id: &'static str,
    conflict_id: &'static str,
    keystroke: String,
}

/// 设置对话框内容主体：左侧一级菜单、右侧卡片分组设置项与「关于」子视图。
pub(crate) struct SettingsDialogView {
    workspace: WeakEntity<Workspace>,
    active_page: SettingsPage,
    about_subview: AboutSubview,
    search_input: Entity<InputState>,
    third_party_search: Entity<InputState>,
    third_party_cache: Option<(SharedString, Arc<[usize]>)>,
    content_scroll: ScrollHandle,
    license_scroll: ScrollHandle,
    third_party_scroll: UniformListScrollHandle,
    recording_shortcut: Option<&'static str>,
    shortcut_error: Option<(&'static str, ShortcutValidationError)>,
    shortcut_conflict: Option<ShortcutConflict>,
    recorder_sub: Option<Subscription>,
    _subs: Vec<Subscription>,
}

impl SettingsDialogView {
    pub(crate) fn new(
        workspace: WeakEntity<Workspace>,
        initial_page: SettingsPage,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let search_input = cx
            .new(|cx| InputState::new(window, cx).placeholder(tr!("settings.search_placeholder")));
        let third_party_search = cx
            .new(|cx| InputState::new(window, cx).placeholder(tr!("settings.third_party_search")));
        let subs = vec![
            cx.subscribe(&search_input, |this, _, ev: &InputEvent, cx| {
                if matches!(ev, InputEvent::Change) {
                    this.about_subview = AboutSubview::None;
                    this.clear_shortcut_interaction();
                    this.content_scroll.set_offset(point(px(0.), px(0.)));
                    cx.notify();
                }
            }),
            cx.subscribe(&third_party_search, |this, _, ev: &InputEvent, cx| {
                if matches!(ev, InputEvent::Change) {
                    this.third_party_scroll
                        .scroll_to_item(0, ScrollStrategy::Top);
                    cx.notify();
                }
            }),
            cx.observe_global_in::<Locale>(window, |this, window, cx| {
                this.search_input.update(cx, |s, cx| {
                    s.set_placeholder(tr!("settings.search_placeholder"), window, cx)
                });
                this.third_party_search.update(cx, |s, cx| {
                    s.set_placeholder(tr!("settings.third_party_search"), window, cx)
                });
            }),
        ];
        Self {
            workspace,
            active_page: initial_page,
            about_subview: AboutSubview::None,
            search_input,
            third_party_search,
            third_party_cache: None,
            content_scroll: ScrollHandle::new(),
            license_scroll: ScrollHandle::new(),
            third_party_scroll: UniformListScrollHandle::new(),
            recording_shortcut: None,
            shortcut_error: None,
            shortcut_conflict: None,
            recorder_sub: None,
            _subs: subs,
        }
    }

    pub(crate) fn set_page(&mut self, page: SettingsPage, cx: &mut Context<Self>) {
        self.active_page = page;
        self.about_subview = AboutSubview::None;
        self.clear_shortcut_interaction();
        self.content_scroll.set_offset(point(px(0.), px(0.)));
        cx.notify();
    }

    fn clear_shortcut_interaction(&mut self) {
        self.recording_shortcut = None;
        self.shortcut_error = None;
        self.shortcut_conflict = None;
        self.recorder_sub = None;
    }

    fn start_shortcut_recording(
        &mut self,
        id: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.recording_shortcut == Some(id) {
            self.clear_shortcut_interaction();
            cx.notify();
            return;
        }
        self.recording_shortcut = Some(id);
        self.shortcut_error = None;
        self.shortcut_conflict = None;
        let weak = cx.entity().downgrade();
        let target_window = window.window_handle().window_id();
        self.recorder_sub = Some(cx.intercept_keystrokes(move |event, win, cx| {
            if win.window_handle().window_id() != target_window {
                return;
            }
            if event.keystroke.is_modifier_key() {
                return;
            }
            cx.stop_propagation();
            let Some(view) = weak.upgrade() else {
                return;
            };
            view.update(cx, |this, cx| {
                this.handle_recorded_keystroke(id, &event.keystroke, cx);
            });
        }));
        cx.notify();
    }

    fn handle_recorded_keystroke(
        &mut self,
        id: &'static str,
        ks: &Keystroke,
        cx: &mut Context<Self>,
    ) {
        if self.recording_shortcut != Some(id) {
            return;
        }
        if !ks.modifiers.modified() && ks.key.eq_ignore_ascii_case("escape") {
            self.clear_shortcut_interaction();
            cx.notify();
            return;
        }
        if !ks.modifiers.modified()
            && (ks.key.eq_ignore_ascii_case("backspace") || ks.key.eq_ignore_ascii_case("delete"))
        {
            settings::update(cx, |s| apply_shortcut_override(s, id, String::new()));
            self.clear_shortcut_interaction();
            cx.notify();
            return;
        }

        match shortcuts::normalize_recorded_keystroke(ks) {
            Err(err) => {
                self.shortcut_error = Some((id, err));
                cx.notify();
            }
            Ok(normalized) => {
                if let Some(conflict) =
                    shortcuts::find_conflict(id, &normalized, &settings::current(cx).shortcuts)
                {
                    self.recording_shortcut = None;
                    self.shortcut_error = None;
                    self.recorder_sub = None;
                    self.shortcut_conflict = Some(ShortcutConflict {
                        target_id: id,
                        conflict_id: conflict.id,
                        keystroke: normalized,
                    });
                    cx.notify();
                } else {
                    settings::update(cx, |s| apply_shortcut_override(s, id, normalized));
                    self.clear_shortcut_interaction();
                    cx.notify();
                }
            }
        }
    }

    fn resolve_shortcut_conflict(&mut self, cx: &mut Context<Self>) {
        let Some(conflict) = self.shortcut_conflict.take() else {
            return;
        };
        settings::update(cx, |s| {
            apply_shortcut_override(s, conflict.conflict_id, String::new());
            apply_shortcut_override(s, conflict.target_id, conflict.keystroke);
        });
        cx.notify();
    }

    fn cancel_shortcut_conflict(&mut self, cx: &mut Context<Self>) {
        self.shortcut_conflict = None;
        cx.notify();
    }

    fn open_about_subview(&mut self, subview: AboutSubview, cx: &mut Context<Self>) {
        self.about_subview = subview;
        match subview {
            AboutSubview::AppLicense => self.license_scroll.set_offset(point(px(0.), px(0.))),
            AboutSubview::ThirdParty => self
                .third_party_scroll
                .scroll_to_item(0, ScrollStrategy::Top),
            AboutSubview::None => {}
        }
        cx.notify();
    }

    fn third_party_indices(&mut self, cx: &App) -> Arc<[usize]> {
        let query = self.third_party_search.read(cx).value();
        if let Some((cached_query, indices)) = &self.third_party_cache
            && *cached_query == query
        {
            return indices.clone();
        }
        let indices: Arc<[usize]> = Arc::from(third_party::catalog().filter(&query));
        self.third_party_cache = Some((query, indices.clone()));
        indices
    }

    fn page_groups(&self, page: SettingsPage, cx: &App) -> Vec<GroupSpec> {
        match page {
            SettingsPage::General => general_groups(self.workspace.clone()),
            SettingsPage::Request => request_groups(),
            SettingsPage::Data => data_groups(self.workspace.clone()),
            SettingsPage::Shortcuts => shortcuts_groups(
                self.recording_shortcut,
                self.shortcut_error,
                self.shortcut_conflict.as_ref(),
                cx,
            ),
            SettingsPage::Updates => updates_groups(),
            SettingsPage::About => about_groups(),
        }
    }

    fn visible_groups(&self, page: SettingsPage, query: &str, cx: &App) -> Vec<GroupSpec> {
        let needle = query.trim().to_ascii_lowercase();
        self.page_groups(page, cx)
            .into_iter()
            .filter_map(|mut group| {
                if needle.is_empty() {
                    return Some(group);
                }
                let group_hit = group
                    .title
                    .as_ref()
                    .is_some_and(|t| t.to_ascii_lowercase().contains(&needle))
                    || group
                        .description
                        .as_ref()
                        .is_some_and(|d| d.to_ascii_lowercase().contains(&needle));
                if !group_hit {
                    group
                        .items
                        .retain(|item| item.search_text.to_ascii_lowercase().contains(&needle));
                }
                (!group.items.is_empty()).then_some(group)
            })
            .collect()
    }

    fn match_count(&self, page: SettingsPage, query: &str, cx: &App) -> usize {
        self.visible_groups(page, query, cx)
            .iter()
            .map(|g| g.items.len())
            .sum()
    }

    fn render_left_sidebar(&self, query: &str, cx: &mut Context<Self>) -> AnyElement {
        let border = cx.theme().border;
        let muted = cx.theme().muted_foreground;
        let radius = cx.theme().radius;
        let searching = !query.trim().is_empty();
        let search_input = self.search_input.clone();

        let nav_items = PAGE_ORDER.iter().copied().map(|page| {
            let active = self.active_page == page;
            let count = searching.then(|| self.match_count(page, query, cx));
            let dimmed = count == Some(0) && !active;
            h_flex()
                .id(("settings-nav", page as usize))
                .role(Role::Tab)
                .aria_label(page.label())
                .w_full()
                .px_2p5()
                .py_1p5()
                .gap_2()
                .items_center()
                .justify_between()
                .rounded(radius)
                .cursor_pointer()
                .when(active, |h| {
                    h.bg(cx.theme().accent).text_color(cx.theme().foreground)
                })
                .when(!active, |h| {
                    h.text_color(muted)
                        .hover(|s| s.bg(cx.theme().secondary).text_color(cx.theme().foreground))
                })
                .when(dimmed, |h| h.opacity(0.45))
                .on_click(cx.listener(move |this, _, _, cx| this.set_page(page, cx)))
                .child(
                    h_flex()
                        .min_w_0()
                        .gap_2()
                        .items_center()
                        .child(Icon::new(page.icon()).size_3p5().text_color(if active {
                            theme::accent_foreground(cx)
                        } else {
                            muted
                        }))
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_xs()
                                .when(active, |d| d.font_weight(FontWeight::SEMIBOLD))
                                .child(page.label()),
                        ),
                )
                .when_some(count.filter(|&n| n > 0), |h, n| {
                    h.child(
                        div()
                            .px_1p5()
                            .rounded(radius)
                            .bg(cx.theme().muted)
                            .text_xs()
                            .text_color(muted)
                            .child(n.to_string()),
                    )
                })
        });

        // GPUI's `overflow_hidden` clips to a rectangular `ContentMask` rather than
        // rounded corners, so the sidebar background must match the parent's inner
        // corner radius (`radius_lg - 1px` border) to prevent square corners bleeding out.
        let inner_radius = sidebar_inner_radius(cx.theme().radius_lg);

        v_flex()
            .id("settings-left-nav")
            .w(px(LEFT_NAV_WIDTH))
            .flex_none()
            .h_full()
            .rounded_tl(inner_radius)
            .rounded_bl(inner_radius)
            .border_r_1()
            .border_color(border)
            .bg(cx.theme().sidebar)
            .p_2p5()
            .gap_2p5()
            .child(
                div()
                    .w_full()
                    .on_action(move |_: &Escape, window, cx| {
                        if search_input.read(cx).value().is_empty() {
                            cx.propagate();
                            return;
                        }
                        search_input.update(cx, |input, cx| input.clean(window, cx));
                    })
                    .child(
                        Input::new(&self.search_input)
                            .small()
                            .prefix(IconName::Search)
                            .aria_label(tr!("settings.search_placeholder")),
                    ),
            )
            .child(v_flex().w_full().gap_1().children(nav_items))
            .into_any_element()
    }
}

impl Render for SettingsDialogView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let border = cx.theme().border;
        let muted = cx.theme().muted_foreground;
        let query = self.search_input.read(cx).value();
        let left_nav = self.render_left_sidebar(&query, cx);

        let right_area = if self.active_page == SettingsPage::About
            && self.about_subview != AboutSubview::None
        {
            match self.about_subview {
                AboutSubview::AppLicense => third_party::render_app_license_view(
                    &self.license_scroll,
                    cx.listener(|this, _, _, cx| this.open_about_subview(AboutSubview::None, cx)),
                    cx,
                ),
                AboutSubview::ThirdParty => {
                    let indices = self.third_party_indices(cx);
                    third_party::render_third_party_view(
                        &self.third_party_search,
                        indices,
                        &self.third_party_scroll,
                        cx.listener(|this, _, _, cx| {
                            this.open_about_subview(AboutSubview::None, cx)
                        }),
                        cx,
                    )
                }
                AboutSubview::None => unreachable!(),
            }
        } else {
            let groups = self.visible_groups(self.active_page, &query, cx);

            let body = if groups.is_empty() {
                div()
                    .flex_1()
                    .size_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_sm()
                    .text_color(muted)
                    .child(tr!("settings.no_results"))
                    .into_any_element()
            } else {
                let mut group_views = Vec::with_capacity(groups.len());
                for (ix, group) in groups.into_iter().enumerate() {
                    group_views.push(render_group_card(ix, group, window, cx));
                }
                let (pad_left, pad_right) = scroll_content_paddings(window.rem_size());
                div()
                    .relative()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .child(
                        v_flex()
                            .id(("settings-page-scroll", self.active_page as usize))
                            .size_full()
                            .min_w_0()
                            .overflow_y_scroll()
                            .track_scroll(&self.content_scroll)
                            .pl(pad_left)
                            .pr(pad_right)
                            .py_4()
                            .gap_4()
                            .children(group_views),
                    )
                    .child(Scrollbar::vertical(&self.content_scroll))
                    .into_any_element()
            };

            v_flex()
                .size_full()
                .min_w_0()
                .min_h_0()
                .child(
                    h_flex()
                        .flex_none()
                        .px_5()
                        .py_3()
                        .gap_3()
                        .items_center()
                        .justify_between()
                        .border_b_1()
                        .border_color(border)
                        .child(
                            v_flex()
                                .min_w_0()
                                .gap_0p5()
                                .child(
                                    div()
                                        .text_sm()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .child(self.active_page.label()),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(muted)
                                        .child(self.active_page.subtitle()),
                                ),
                        )
                        .when(
                            self.active_page == SettingsPage::Shortcuts
                                && !settings::current(cx).shortcuts.is_empty(),
                            |h| {
                                h.child(
                                    Button::new("reset-all-shortcuts")
                                        .ghost()
                                        .xsmall()
                                        .label(tr!("settings.shortcuts_reset_all"))
                                        .accessibility_label(tr!("settings.shortcuts_reset_all"))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.clear_shortcut_interaction();
                                            settings::update(cx, |s| s.shortcuts.clear());
                                            cx.notify();
                                        })),
                                )
                            },
                        ),
                )
                .child(body)
                .into_any_element()
        };

        h_flex()
            .w_full()
            .h(px(CONTENT_HEIGHT))
            .rounded(cx.theme().radius_lg)
            .border_1()
            .border_color(border)
            .bg(cx.theme().background)
            .overflow_hidden()
            .child(left_nav)
            .child(div().flex_1().min_w_0().h_full().child(right_area))
    }
}

struct GroupSpec {
    title: Option<SharedString>,
    description: Option<SharedString>,
    /// 自定义整卡渲染：比如「关于」页需要顶部品牌条与对齐 KV 行共处一张卡片。
    custom_card: bool,
    items: Vec<ItemSpec>,
}

impl GroupSpec {
    fn new() -> Self {
        Self {
            title: None,
            description: None,
            custom_card: false,
            items: Vec::new(),
        }
    }

    fn title(mut self, title: impl Into<SharedString>) -> Self {
        self.title = Some(title.into());
        self
    }

    fn description(mut self, description: impl Into<SharedString>) -> Self {
        self.description = Some(description.into());
        self
    }

    fn custom_card(mut self) -> Self {
        self.custom_card = true;
        self
    }

    fn item(mut self, item: ItemSpec) -> Self {
        self.items.push(item);
        self
    }
}

type RenderItemFn = Box<dyn FnOnce(&mut Window, &mut Context<SettingsDialogView>) -> AnyElement>;

struct ItemSpec {
    search_text: String,
    render: RenderItemFn,
}

impl ItemSpec {
    fn labeled(
        title: impl Into<SharedString>,
        description: Option<SharedString>,
        control: impl FnOnce(&mut Window, &mut Context<SettingsDialogView>) -> AnyElement + 'static,
    ) -> Self {
        Self::labeled_inner(title.into(), description, Box::new(control))
    }

    fn labeled_inner(
        title: SharedString,
        description: Option<SharedString>,
        control: RenderItemFn,
    ) -> Self {
        let mut search_text = title.to_string();
        if let Some(desc) = &description {
            search_text.push(' ');
            search_text.push_str(desc.as_ref());
        }
        Self {
            search_text,
            render: Box::new(move |window, cx| {
                let ctrl = control(window, cx);
                let muted = cx.theme().muted_foreground;
                h_flex()
                    .w_full()
                    .px_3p5()
                    .py_2p5()
                    .gap_4()
                    .items_center()
                    .justify_between()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_0p5()
                            .child(div().text_sm().child(title))
                            .when_some(description, |v, desc| {
                                v.child(div().text_xs().text_color(muted).child(desc))
                            }),
                    )
                    .child(div().flex_none().child(ctrl))
                    .into_any_element()
            }),
        }
    }

    fn custom(
        search_text: impl Into<String>,
        render: impl FnOnce(&mut Window, &mut Context<SettingsDialogView>) -> AnyElement + 'static,
    ) -> Self {
        Self {
            search_text: search_text.into(),
            render: Box::new(render),
        }
    }
}

fn render_group_card(
    ix: usize,
    group: GroupSpec,
    window: &mut Window,
    cx: &mut Context<SettingsDialogView>,
) -> AnyElement {
    let border = cx.theme().border;
    let muted = cx.theme().muted_foreground;
    let radius = cx.theme().radius_lg;
    let custom_card = group.custom_card;
    let items_len = group.items.len();

    let mut card = v_flex()
        .w_full()
        .rounded(radius)
        .border_1()
        .border_color(border)
        .bg(cx.theme().group_box)
        .overflow_hidden();

    for (item_ix, item) in group.items.into_iter().enumerate() {
        let row = (item.render)(window, cx);
        if custom_card {
            card = card.child(row);
        } else {
            let is_last = item_ix + 1 == items_len;
            card = card.child(
                div()
                    .w_full()
                    .when(!is_last, |d| {
                        d.border_b_1().border_color(border.opacity(0.7))
                    })
                    .child(row),
            );
        }
    }

    v_flex()
        .id(("settings-group", ix))
        .w_full()
        .gap_1p5()
        .when(group.title.is_some() || group.description.is_some(), |v| {
            v.child(
                v_flex()
                    .px_0p5()
                    .gap_0p5()
                    .when_some(group.title, |v, title| {
                        v.child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(muted)
                                .child(title),
                        )
                    })
                    .when_some(group.description, |v, desc| {
                        v.child(div().text_xs().text_color(muted).child(desc))
                    }),
            )
        })
        .child(card)
        .into_any_element()
}

// ---------------------------------------------------------------------------
// 通用控件构造器（与 gpui-component SettingField 等价，直接适配自建卡片行）
// ---------------------------------------------------------------------------

type BoolChangeFn = Box<dyn Fn(bool, &mut App)>;
type DropdownChangeFn = Rc<dyn Fn(SharedString, &mut App)>;
type NumberChangeFn = Box<dyn Fn(f64, &mut App)>;
type StringChangeFn = Box<dyn Fn(SharedString, &mut App)>;

fn setting_switch(
    id: &'static str,
    title: SharedString,
    checked: bool,
    on_change: impl Fn(bool, &mut App) + 'static,
) -> AnyElement {
    setting_switch_inner(id, title, checked, Box::new(on_change))
}

fn setting_switch_inner(
    id: &'static str,
    title: SharedString,
    checked: bool,
    on_change: BoolChangeFn,
) -> AnyElement {
    Switch::new(id)
        .small()
        .accessibility_label(title)
        .checked(checked)
        .on_click(move |value: &bool, _, cx| on_change(*value, cx))
        .into_any_element()
}

fn setting_dropdown(
    id: &'static str,
    title: SharedString,
    options: Vec<(SharedString, SharedString)>,
    current: SharedString,
    on_change: impl Fn(SharedString, &mut App) + 'static,
) -> AnyElement {
    setting_dropdown_inner(id, title, options, current, Rc::new(on_change))
}

fn setting_dropdown_inner(
    id: &'static str,
    title: SharedString,
    options: Vec<(SharedString, SharedString)>,
    current: SharedString,
    on_change: DropdownChangeFn,
) -> AnyElement {
    let current_label = options
        .iter()
        .find(|(value, _)| *value == current)
        .map(|(_, label)| label.clone())
        .unwrap_or_else(|| current.clone());
    Button::new(id)
        .small()
        .outline()
        .accessibility_label(format!("{title}: {current_label}"))
        .label(current_label)
        .dropdown_caret(true)
        .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, _, _| {
            let on_change = on_change.clone();
            let current = current.clone();
            options.iter().fold(menu, |menu, (value, label)| {
                let checked = *value == current;
                let value = value.clone();
                let on_change = on_change.clone();
                menu.item(
                    PopupMenuItem::new(label.clone())
                        .checked(checked)
                        .on_click(move |_, _, cx| on_change(value.clone(), cx)),
                )
            })
        })
        .into_any_element()
}

#[derive(Clone, Copy)]
struct NumberBounds {
    min: f64,
    max: f64,
    step: f64,
}

struct NumberFieldState {
    input: Entity<InputState>,
    last_value: f64,
    _sub: Subscription,
}

fn setting_number_input(
    key: &'static str,
    title: SharedString,
    value: f64,
    bounds: NumberBounds,
    on_change: impl Fn(f64, &mut App) + 'static,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    setting_number_input_inner(key, title, value, bounds, Box::new(on_change), window, cx)
}

fn setting_number_input_inner(
    key: &'static str,
    title: SharedString,
    value: f64,
    bounds: NumberBounds,
    on_change: NumberChangeFn,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let state_entity = window.use_keyed_state(SharedString::from(key), cx, |window, cx| {
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value(value.to_string())
                .step(bounds.step)
                .min(bounds.min)
                .max(bounds.max)
        });
        let _sub = cx.subscribe_in(
            &input,
            window,
            move |state: &mut NumberFieldState, input, event: &InputEvent, _, cx| {
                if matches!(event, InputEvent::Change) {
                    input.update(cx, |input, cx| {
                        let text = input.value();
                        if text == state.last_value.to_string() {
                            return;
                        }
                        if let Ok(parsed) = text.parse::<f64>() {
                            let clamped = parsed.clamp(bounds.min, bounds.max);
                            on_change(clamped, cx);
                            state.last_value = clamped;
                        }
                    });
                }
            },
        );
        NumberFieldState {
            input,
            last_value: value,
            _sub,
        }
    });

    if state_entity.read(cx).last_value != value {
        state_entity.update(cx, |state, cx| {
            state.last_value = value;
            state.input.update(cx, |input, cx| {
                input.set_value(SharedString::from(value.to_string()), window, cx);
            });
        });
    }

    let input = state_entity.read(cx).input.clone();
    NumberInput::new(&input)
        .small()
        .w_32()
        .accessibility_label(title)
        .into_any_element()
}

struct TextFieldState {
    input: Entity<InputState>,
    _sub: Subscription,
}

fn setting_text_input(
    key: &'static str,
    title: SharedString,
    value: SharedString,
    on_change: impl Fn(SharedString, &mut App) + 'static,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    setting_text_input_inner(key, title, value, Box::new(on_change), window, cx)
}

fn setting_text_input_inner(
    key: &'static str,
    title: SharedString,
    value: SharedString,
    on_change: StringChangeFn,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let initial = value.clone();
    let state_entity = window.use_keyed_state(SharedString::from(key), cx, |window, cx| {
        let input = cx.new(|cx| InputState::new(window, cx).default_value(initial));
        let _sub = cx.subscribe(&input, move |_, input, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                let value = input.read(cx).value();
                on_change(value, cx);
            }
        });
        TextFieldState { input, _sub }
    });

    state_entity.update(cx, |state, cx| {
        if state.input.read(cx).value() != value {
            state.input.update(cx, |input, cx| {
                input.set_value(value.clone(), window, cx);
            });
        }
    });

    let input = state_entity.read(cx).input.clone();
    Input::new(&input)
        .small()
        .w_56()
        .aria_label(title)
        .into_any_element()
}

fn render_color_scheme_row(cx: &mut Context<SettingsDialogView>) -> AnyElement {
    let prefs = settings::current(cx);
    let current = prefs.color_scheme;
    let a11y = crate::accessibility::state(cx);
    let system_hc_active = a11y.increase_contrast && prefs.follow_system_high_contrast;
    let effective = theme::effective_color_scheme(current, prefs.follow_system_high_contrast, a11y);
    let title = tr!("settings.color_scheme");
    let desc = tr!("settings.color_scheme_desc");
    let hc_desc = if system_hc_active {
        tr!("settings.color_scheme_system_hc_active")
    } else {
        tr!("color_scheme.high_contrast_desc")
    };
    let fg = cx.theme().foreground;
    let muted = cx.theme().muted_foreground;
    let border = cx.theme().border;
    let ring = cx.theme().ring;
    let card_bg = cx.theme().background;
    let hover_bg = cx.theme().secondary;
    let radius = cx.theme().radius;

    let make_chip = |ix: usize, scheme: ColorScheme| {
        let selected = scheme == effective;
        let label = color_scheme_label(scheme);
        let aria = format!("{title}: {label}");
        let (light_swatch, dark_swatch) = theme::scheme_swatches(scheme);
        h_flex()
            .id(("settings-color-scheme", ix))
            .role(Role::Button)
            .aria_label(aria)
            .px_2p5()
            .py_1()
            .gap_1p5()
            .items_center()
            .rounded(radius)
            .border_1()
            .cursor_pointer()
            .when(selected, |h| {
                h.border_color(ring)
                    .bg(card_bg)
                    .text_color(fg)
                    .font_weight(FontWeight::SEMIBOLD)
            })
            .when(!selected, |h| {
                h.border_color(border)
                    .bg(crate::ui::tint_bg(card_bg, 0.6, cx.theme().secondary, cx))
                    .text_color(muted)
                    .hover(move |s| s.bg(hover_bg).text_color(fg))
            })
            .on_click(move |_, _, cx| {
                let os_hc = crate::accessibility::state(cx).increase_contrast;
                settings::update(cx, |s| {
                    s.color_scheme = scheme;
                    // Choosing a non-high-contrast palette while macOS Increase Contrast is on
                    // explicitly disables auto-follow so the selection visibly takes effect.
                    if os_hc && scheme != ColorScheme::HighContrast {
                        s.follow_system_high_contrast = false;
                    }
                });
            })
            .child(
                h_flex()
                    .w(px(14.))
                    .h(px(14.))
                    .rounded_full()
                    .overflow_hidden()
                    .border_1()
                    .border_color(fg.opacity(0.24))
                    .flex_none()
                    .child(div().flex_1().h_full().bg(light_swatch))
                    .child(div().flex_1().h_full().bg(dark_swatch)),
            )
            .child(div().text_xs().child(label))
    };

    let standard_chips: Vec<_> = ColorScheme::STANDARD
        .into_iter()
        .enumerate()
        .map(|(ix, scheme)| make_chip(ix, scheme))
        .collect();
    let hc_chip = make_chip(ColorScheme::STANDARD.len(), ColorScheme::HighContrast);

    v_flex()
        .w_full()
        .px_3p5()
        .py_2p5()
        .gap_2()
        .child(
            v_flex()
                .gap_0p5()
                .child(div().text_sm().child(title))
                .child(div().text_xs().text_color(muted).child(desc)),
        )
        .child(h_flex().flex_wrap().gap_1p5().children(standard_chips))
        .child(
            h_flex()
                .w_full()
                .pt_2()
                .border_t_1()
                .border_color(border.opacity(0.6))
                .gap_2p5()
                .items_center()
                .flex_wrap()
                .child(hc_chip)
                .child(div().text_xs().text_color(muted).child(hc_desc)),
        )
        .into_any_element()
}

// ---------------------------------------------------------------------------
// 各一级页面的分组定义
// ---------------------------------------------------------------------------

fn general_groups(workspace: WeakEntity<Workspace>) -> Vec<GroupSpec> {
    let theme_ws_read = workspace.clone();
    let theme_ws_write = workspace;
    let appearance = GroupSpec::new()
        .title(tr!("settings.appearance"))
        .item(ItemSpec::labeled(
            tr!("settings.theme"),
            Some(tr!("settings.theme_desc")),
            move |_, cx| {
                let current = theme_ws_read
                    .upgrade()
                    .map(|ws| theme_key(ws.read(cx).theme()))
                    .unwrap_or_else(|| theme_key(ThemePref::System));
                let ws = theme_ws_write.clone();
                setting_dropdown(
                    "settings-theme",
                    tr!("settings.theme"),
                    ThemePref::ALL
                        .iter()
                        .map(|p| (theme_key(*p), theme_label(*p)))
                        .collect(),
                    current,
                    move |value, cx| {
                        if let Some(ws) = ws.upgrade() {
                            let pref = ThemePref::ALL
                                .iter()
                                .copied()
                                .find(|p| theme_key(*p) == value)
                                .unwrap_or_default();
                            ws.update(cx, |ws, cx| ws.set_theme_global(pref, cx));
                        }
                    },
                )
            },
        ))
        .item(ItemSpec::custom(
            {
                let mut text = format!(
                    "{} {} {}",
                    tr!("settings.color_scheme"),
                    tr!("settings.color_scheme_desc"),
                    tr!("color_scheme.high_contrast_desc")
                );
                for scheme in ColorScheme::ALL {
                    text.push(' ');
                    text.push_str(color_scheme_label(scheme).as_ref());
                }
                text
            },
            |_, cx| render_color_scheme_row(cx),
        ))
        .item(ItemSpec::labeled(
            tr!("settings.language"),
            Some(tr!("settings.language_desc")),
            |_, cx| {
                let current = language_key(settings::current(cx).language);
                setting_dropdown(
                    "settings-language",
                    tr!("settings.language"),
                    LanguagePref::ALL
                        .iter()
                        .map(|p| (language_key(*p), language_label(*p)))
                        .collect(),
                    current,
                    |value, cx| {
                        let pref = LanguagePref::ALL
                            .iter()
                            .copied()
                            .find(|p| language_key(*p) == value)
                            .unwrap_or_default();
                        settings::update(cx, |s| s.language = pref);
                    },
                )
            },
        ))
        .item(ItemSpec::labeled(
            tr!("settings.render_mode"),
            Some(tr!("settings.render_mode_desc")),
            |_, cx| {
                let current = settings::current(cx).render_mode;
                let selected_ix = RenderMode::ALL
                    .iter()
                    .position(|m| *m == current)
                    .unwrap_or(0);
                TabBar::new("settings-render-mode")
                    .segmented()
                    .small()
                    .selected_index(selected_ix)
                    .on_click(|ix: &usize, _, cx| {
                        let pref = RenderMode::ALL.get(*ix).copied().unwrap_or_default();
                        settings::update(cx, |s| s.render_mode = pref);
                    })
                    .children(RenderMode::ALL.iter().map(|m| render_mode_label(*m)))
                    .into_any_element()
            },
        ))
        .item(ItemSpec::labeled(
            tr!("settings.ui_font_family"),
            Some(tr!("settings.ui_font_family_desc")),
            |window, cx| ui_font_picker(window, cx).into_any_element(),
        ))
        .item(ItemSpec::labeled(
            tr!("settings.ui_font_size"),
            Some(tr!("settings.ui_font_size_desc")),
            |window, cx| {
                let value = settings::current(cx).ui_font_size as f64;
                setting_number_input(
                    "settings-ui-font-size",
                    tr!("settings.ui_font_size"),
                    value,
                    NumberBounds {
                        min: *UI_FONT_SIZE_RANGE.start() as f64,
                        max: *UI_FONT_SIZE_RANGE.end() as f64,
                        step: 1.0,
                    },
                    |value, cx| settings::update(cx, |s| s.ui_font_size = value.round() as u32),
                    window,
                    cx,
                )
            },
        ))
        .item(ItemSpec::labeled(
            tr!("settings.editor_font_family"),
            Some(tr!("settings.editor_font_family_desc")),
            |window, cx| editor_font_picker(window, cx).into_any_element(),
        ))
        .item(ItemSpec::labeled(
            tr!("settings.editor_font_size"),
            Some(tr!("settings.editor_font_size_desc")),
            |window, cx| {
                let value = settings::current(cx).editor_font_size as f64;
                setting_number_input(
                    "settings-editor-font-size",
                    tr!("settings.editor_font_size"),
                    value,
                    NumberBounds {
                        min: *EDITOR_FONT_SIZE_RANGE.start() as f64,
                        max: *EDITOR_FONT_SIZE_RANGE.end() as f64,
                        step: 1.0,
                    },
                    |value, cx| settings::update(cx, |s| s.editor_font_size = value.round() as u32),
                    window,
                    cx,
                )
            },
        ));

    let notifications =
        GroupSpec::new()
            .title(tr!("settings.notifications"))
            .item(ItemSpec::labeled(
                tr!("settings.system_notifications"),
                Some(tr!("settings.system_notifications_desc")),
                |_, cx| {
                    setting_switch(
                        "settings-system-notifications",
                        tr!("settings.system_notifications"),
                        settings::current(cx).system_notifications,
                        |value, cx| settings::update(cx, |s| s.system_notifications = value),
                    )
                },
            ));

    #[allow(unused_mut)]
    let mut groups = vec![appearance, notifications];
    #[cfg(target_os = "macos")]
    groups.push(macos_accessibility_group());
    #[cfg(target_os = "linux")]
    groups.push(linux_system_group());
    groups
}

#[cfg(target_os = "macos")]
fn macos_accessibility_group() -> GroupSpec {
    GroupSpec::new()
        .title(tr!("settings.accessibility"))
        .item(ItemSpec::labeled(
            tr!("settings.follow_system_high_contrast"),
            Some(tr!("settings.follow_system_high_contrast_desc")),
            |_, cx| {
                setting_switch(
                    "settings-follow-system-high-contrast",
                    tr!("settings.follow_system_high_contrast"),
                    settings::current(cx).follow_system_high_contrast,
                    |value, cx| settings::update(cx, |s| s.follow_system_high_contrast = value),
                )
            },
        ))
        .item(ItemSpec::custom(
            format!(
                "{} {}",
                tr!("settings.accessibility"),
                tr!("settings.accessibility_status_none")
            ),
            |_, cx| {
                let a11y = crate::accessibility::state(cx);
                let mut active: Vec<SharedString> = Vec::new();
                if a11y.increase_contrast {
                    active.push(tr!("settings.a11y_increase_contrast"));
                }
                if a11y.reduce_motion {
                    active.push(tr!("settings.a11y_reduce_motion"));
                }
                if a11y.differentiate_without_color {
                    active.push(tr!("settings.a11y_differentiate_without_color"));
                }
                if a11y.reduce_transparency {
                    active.push(tr!("settings.a11y_reduce_transparency"));
                }
                let text: SharedString = if active.is_empty() {
                    tr!("settings.accessibility_status_none")
                } else {
                    let list = active
                        .into_iter()
                        .map(|s| s.to_string())
                        .collect::<Vec<_>>()
                        .join(", ");
                    tr!("settings.accessibility_status_active", list = list)
                };
                div()
                    .w_full()
                    .px_3p5()
                    .py_2()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(text)
                    .into_any_element()
            },
        ))
}

#[derive(Clone)]
struct FontChoice {
    value: Option<SharedString>,
    title: SharedString,
}

impl SelectItem for FontChoice {
    type Value = Option<SharedString>;

    fn title(&self) -> SharedString {
        self.title.clone()
    }

    fn value(&self) -> &Self::Value {
        &self.value
    }
}

struct FontPickerConfig {
    state_key: &'static str,
    select_id: &'static str,
    label: SharedString,
    default_label: SharedString,
    default_family: &'static str,
    system_family: &'static str,
    unavailable_text: fn(String) -> SharedString,
    read_pref: fn(&AppSettings) -> Option<String>,
    write_pref: fn(&mut AppSettings, Option<String>),
    list_families: fn(&mut App) -> &[String],
}

fn font_picker(
    cfg: FontPickerConfig,
    window: &mut Window,
    cx: &mut App,
) -> impl IntoElement + use<> {
    let raw_preferred = (cfg.read_pref)(settings::current(cx));
    let preferred = raw_preferred.filter(|name| name != cfg.default_family);
    let system_family = cfg.system_family;
    let selected_index = match preferred.as_deref() {
        None => Some(IndexPath::default()),
        Some(family) if family == system_family => Some(IndexPath::default().row(1)),
        Some(family) => (cfg.list_families)(cx)
            .iter()
            .position(|name| name == family)
            .map(|index| IndexPath::default().row(index + 2)),
    };
    let state = window.use_keyed_state(cfg.state_key, cx, |window, cx| {
        let mut items = vec![
            FontChoice {
                value: None,
                title: cfg.default_label.clone(),
            },
            FontChoice {
                value: Some(system_family.into()),
                title: tr!("settings.font_system_default"),
            },
        ];
        items.extend((cfg.list_families)(cx).iter().map(|name| FontChoice {
            value: Some(name.clone().into()),
            title: name.clone().into(),
        }));
        let write_pref = cfg.write_pref;
        cx.subscribe_self(
            move |_, event: &SelectEvent<SearchableVec<FontChoice>>, cx| {
                if let SelectEvent::Confirm(Some(family)) = event {
                    settings::update(cx, |settings| {
                        write_pref(settings, family.as_ref().map(ToString::to_string));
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
                .id(cfg.select_id)
                .small()
                .w_full()
                .menu_width(px(240.))
                .accessibility_label(cfg.label)
                .placeholder(cfg.default_label)
                .search_placeholder(tr!("settings.editor_font_search")),
        )
        .when_some(unavailable, |field, font| {
            field.child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child((cfg.unavailable_text)(font)),
            )
        })
}

fn ui_font_picker(window: &mut Window, cx: &mut App) -> impl IntoElement + use<> {
    font_picker(
        FontPickerConfig {
            state_key: "ui-font-picker",
            select_id: "ui-font",
            label: tr!("settings.ui_font_family"),
            default_label: tr!("settings.ui_font_default"),
            default_family: theme::DEFAULT_UI_FONT_FAMILY,
            system_family: theme::SYSTEM_UI_FONT_FAMILY,
            unavailable_text: |font| tr!("settings.ui_font_unavailable", font = font),
            read_pref: |s| s.ui_font_family.clone(),
            write_pref: |s, value| s.ui_font_family = value,
            list_families: theme::ui_font_families,
        },
        window,
        cx,
    )
}

fn editor_font_picker(window: &mut Window, cx: &mut App) -> impl IntoElement + use<> {
    font_picker(
        FontPickerConfig {
            state_key: "editor-font-picker",
            select_id: "editor-font",
            label: tr!("settings.editor_font_family"),
            default_label: tr!("settings.editor_font_default"),
            default_family: theme::DEFAULT_EDITOR_FONT_FAMILY,
            system_family: theme::SYSTEM_EDITOR_FONT_FAMILY,
            unavailable_text: |font| tr!("settings.editor_font_unavailable", font = font),
            read_pref: |s| s.editor_font_family.clone(),
            write_pref: |s, value| s.editor_font_family = value,
            list_families: theme::editor_font_families,
        },
        window,
        cx,
    )
}

/// Linux 专属：「加入应用菜单」开关。真值是 .desktop 文件存不存在，不进 settings.json。
#[cfg(target_os = "linux")]
fn linux_system_group() -> GroupSpec {
    use crate::state::desktop_entry;
    GroupSpec::new()
        .title(tr!("settings.system"))
        .item(ItemSpec::labeled(
            tr!("settings.app_menu_entry"),
            Some(tr!("settings.app_menu_entry_desc")),
            |_, cx| {
                setting_switch(
                    "settings-app-menu-entry",
                    tr!("settings.app_menu_entry"),
                    desktop_entry::installed(cx),
                    |value, cx| desktop_entry::set_installed(cx, value),
                )
            },
        ))
}

fn llm_content_mode_label(mode: LlmContentMode) -> SharedString {
    match mode {
        LlmContentMode::Rendered => tr!("llm_view.content_rendered"),
        LlmContentMode::Extracted => tr!("llm_view.content_extracted"),
        LlmContentMode::Raw => tr!("llm_view.content_raw"),
    }
}

fn llm_view_mode_label(mode: LlmViewMode) -> SharedString {
    match mode {
        LlmViewMode::Concise => tr!("llm_view.view_concise"),
        LlmViewMode::Advanced => tr!("llm_view.view_advanced"),
    }
}

fn request_groups() -> Vec<GroupSpec> {
    vec![
        GroupSpec::new()
            .title(tr!("llm_view.settings_group"))
            .item(ItemSpec::labeled(
                tr!("llm_view.content_mode"),
                Some(tr!("llm_view.content_mode_desc")),
                |_, cx| {
                    let current = settings::current(cx).llm_content_mode;
                    div()
                        .id("settings-llm-content-mode-group")
                        .role(Role::Group)
                        .aria_label(tr!("llm_view.content_mode"))
                        .child(
                            TabBar::new("settings-llm-content-mode")
                                .segmented()
                                .small()
                                .selected_index(current.index())
                                .on_click(|ix: &usize, _, cx| {
                                    let mode = LlmContentMode::from_index(*ix);
                                    settings::update(cx, |s| s.llm_content_mode = mode);
                                })
                                .children(
                                    LlmContentMode::ALL
                                        .iter()
                                        .map(|m| llm_content_mode_label(*m)),
                                ),
                        )
                        .into_any_element()
                },
            ))
            .item(ItemSpec::labeled(
                tr!("llm_view.view_mode"),
                Some(tr!("llm_view.view_mode_desc")),
                |_, cx| {
                    let prefs = settings::current(cx);
                    let current = prefs.llm_view_mode;
                    let dimmed = prefs.llm_content_mode == LlmContentMode::Raw;
                    div()
                        .id("settings-llm-view-mode-group")
                        .role(Role::Group)
                        .aria_label(tr!("llm_view.view_mode"))
                        .when(dimmed, |d| d.opacity(0.5))
                        .child(
                            TabBar::new("settings-llm-view-mode")
                                .segmented()
                                .small()
                                .selected_index(current.index())
                                .on_click(|ix: &usize, _, cx| {
                                    let mode = LlmViewMode::from_index(*ix);
                                    settings::update(cx, |s| s.llm_view_mode = mode);
                                })
                                .children(LlmViewMode::ALL.iter().map(|m| llm_view_mode_label(*m))),
                        )
                        .into_any_element()
                },
            ))
            .item(ItemSpec::labeled(
                tr!("llm_view.parse_think_tags"),
                Some(tr!("llm_view.parse_think_tags_desc")),
                |_, cx| {
                    setting_switch(
                        "settings-llm-parse-think",
                        tr!("llm_view.parse_think_tags"),
                        settings::current(cx).llm_parse_think_tags,
                        |value, cx| settings::update(cx, |s| s.llm_parse_think_tags = value),
                    )
                },
            )),
        GroupSpec::new()
            .title(tr!("settings.http_version"))
            .item(ItemSpec::labeled(
                tr!("settings.http_version"),
                Some(tr!("settings.http_version_desc")),
                |_, cx| {
                    let current = http_version_key(settings::current(cx).request.http_version);
                    setting_dropdown(
                        "settings-http-version",
                        tr!("settings.http_version"),
                        HttpVersionPref::ALL
                            .iter()
                            .map(|v| (http_version_key(*v), http_version_label(*v)))
                            .collect(),
                        current,
                        |value, cx| {
                            let pref = HttpVersionPref::ALL
                                .iter()
                                .copied()
                                .find(|v| http_version_key(*v) == value)
                                .unwrap_or_default();
                            settings::update(cx, |s| s.request.http_version = pref);
                        },
                    )
                },
            )),
        GroupSpec::new()
            .title(tr!("settings.timeout"))
            .item(ItemSpec::labeled(
                tr!("settings.timeout_total"),
                Some(tr!("settings.timeout_desc")),
                |window, cx| {
                    let value = settings::current(cx).request.timeout_secs as f64;
                    setting_number_input(
                        "settings-timeout",
                        tr!("settings.timeout_total"),
                        value,
                        NumberBounds {
                            min: 0.0,
                            max: 3600.0,
                            step: 5.0,
                        },
                        |value, cx| {
                            settings::update(cx, |s| {
                                s.request.timeout_secs = value.max(0.0).round() as u64
                            })
                        },
                        window,
                        cx,
                    )
                },
            )),
        GroupSpec::new()
            .title(tr!("settings.redirects"))
            .item(ItemSpec::labeled(
                tr!("settings.follow_redirects"),
                Some(tr!("settings.follow_redirects_desc")),
                |_, cx| {
                    setting_switch(
                        "settings-follow-redirects",
                        tr!("settings.follow_redirects"),
                        settings::current(cx).request.follow_redirects,
                        |value, cx| settings::update(cx, |s| s.request.follow_redirects = value),
                    )
                },
            ))
            .item(ItemSpec::labeled(
                tr!("settings.max_redirects"),
                None,
                |window, cx| {
                    let value = settings::current(cx).request.max_redirects as f64;
                    setting_number_input(
                        "settings-max-redirects",
                        tr!("settings.max_redirects"),
                        value,
                        NumberBounds {
                            min: 1.0,
                            max: 50.0,
                            step: 1.0,
                        },
                        |value, cx| {
                            settings::update(cx, |s| {
                                s.request.max_redirects = value.clamp(1.0, 50.0).round() as u32
                            })
                        },
                        window,
                        cx,
                    )
                },
            )),
        GroupSpec::new()
            .title(tr!("settings.security"))
            .item(ItemSpec::labeled(
                tr!("settings.verify_tls"),
                Some(tr!("settings.verify_tls_desc")),
                |_, cx| {
                    setting_switch(
                        "settings-verify-tls",
                        tr!("settings.verify_tls"),
                        settings::current(cx).request.verify_tls,
                        |value, cx| settings::update(cx, |s| s.request.verify_tls = value),
                    )
                },
            )),
        GroupSpec::new()
            .title(tr!("settings.cookies"))
            .item(ItemSpec::labeled(
                tr!("settings.cookies_enabled"),
                Some(tr!("settings.cookies_enabled_desc")),
                |_, cx| {
                    setting_switch(
                        "settings-cookies-enabled",
                        tr!("settings.cookies_enabled"),
                        settings::current(cx).request.cookies_enabled,
                        |value, cx| settings::update(cx, |s| s.request.cookies_enabled = value),
                    )
                },
            )),
        proxy_group(),
        dns_group(),
        GroupSpec::new()
            .title(tr!("settings.client_certs"))
            .description(tr!("settings.client_certs_desc"))
            .item(ItemSpec::custom(
                format!(
                    "{} {}",
                    tr!("settings.client_certs"),
                    tr!("settings.client_certs_desc")
                ),
                |window, cx| {
                    div()
                        .w_full()
                        .p_3p5()
                        .child(
                            window.use_keyed_state("client-certs-editor", cx, |window, cx| {
                                ClientCertsEditor::new(window, cx)
                            }),
                        )
                        .into_any_element()
                },
            )),
        GroupSpec::new()
            .title(tr!("docs_auth_ui.custom_ca_title"))
            .description(tr!("docs_auth_ui.custom_ca_desc"))
            .item(ItemSpec::custom(
                format!(
                    "{} {} pem ca root tls certificate",
                    tr!("docs_auth_ui.custom_ca_title"),
                    tr!("docs_auth_ui.custom_ca_desc")
                ),
                |window, cx| {
                    div()
                        .w_full()
                        .p_3p5()
                        .child(
                            window.use_keyed_state("custom-ca-certs-editor", cx, |_, _| {
                                CustomCaCertsEditor::new()
                            }),
                        )
                        .into_any_element()
                },
            )),
    ]
}

struct CustomCaCertsEditor {
    error: Option<SharedString>,
}

impl CustomCaCertsEditor {
    fn new() -> Self {
        Self { error: None }
    }

    fn choose(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some(tr!("docs_auth_ui.custom_ca_add")),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = rx.await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                for path in paths {
                    this.add_path(path, cx);
                }
            });
        })
        .detach();
    }

    fn add_path(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if settings::current(cx)
            .request
            .custom_ca_certs
            .iter()
            .any(|p| p == &path)
        {
            self.error = Some(tr!("docs_auth_ui.custom_ca_error_duplicate"));
            cx.notify();
            return;
        }
        let bytes = match std::fs::read(&path) {
            Ok(bytes) => bytes,
            Err(err) => {
                self.error = Some(tr!(
                    "docs_auth_ui.custom_ca_error_read",
                    error = err.to_string()
                ));
                cx.notify();
                return;
            }
        };
        let text = String::from_utf8_lossy(&bytes);
        if !text.contains("-----BEGIN CERTIFICATE-----") {
            self.error = Some(tr!("docs_auth_ui.custom_ca_error_invalid"));
            cx.notify();
            return;
        }
        settings::update(cx, |s| s.request.custom_ca_certs.push(path));
        self.error = None;
        cx.notify();
    }

    fn remove(&mut self, index: usize, cx: &mut Context<Self>) {
        settings::update(cx, |s| {
            if index < s.request.custom_ca_certs.len() {
                s.request.custom_ca_certs.remove(index);
            }
        });
        self.error = None;
        cx.notify();
    }
}

impl Render for CustomCaCertsEditor {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let certs = settings::current(cx).request.custom_ca_certs.clone();
        v_flex()
            .id("custom-ca-certs")
            .w_full()
            .gap_2()
            .when(certs.is_empty(), |el| {
                el.child(
                    div()
                        .text_xs()
                        .text_color(muted)
                        .child(tr!("docs_auth_ui.custom_ca_empty")),
                )
            })
            .children(certs.iter().enumerate().map(|(ix, path)| {
                let name = path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| path.to_string_lossy().into_owned());
                let full_path = path.to_string_lossy().into_owned();
                h_flex()
                    .id(("custom-ca-row", ix))
                    .gap_2()
                    .items_center()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::MEDIUM)
                                    .child(name.clone()),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .text_xs()
                                    .text_color(muted)
                                    .child(full_path),
                            ),
                    )
                    .child(
                        Button::new(("custom-ca-remove", ix))
                            .ghost()
                            .xsmall()
                            .label(tr!("cookies.delete"))
                            .accessibility_label(tr!(
                                "docs_auth_ui.custom_ca_remove_aria",
                                name = name
                            ))
                            .on_click(cx.listener(move |this, _, _, cx| this.remove(ix, cx))),
                    )
            }))
            .when_some(self.error.clone(), |el, error| {
                el.child(div().text_xs().text_color(cx.theme().danger).child(error))
            })
            .child(
                h_flex().justify_start().child(
                    Button::new("custom-ca-add")
                        .outline()
                        .small()
                        .label(tr!("docs_auth_ui.custom_ca_add"))
                        .accessibility_label(tr!("docs_auth_ui.custom_ca_add"))
                        .on_click(cx.listener(|this, _, window, cx| this.choose(window, cx))),
                ),
            )
    }
}

struct ResolveOverridesEditor {
    host: Entity<InputState>,
    ip: Entity<InputState>,
    error: Option<SharedString>,
    _subscriptions: Vec<Subscription>,
}

impl ResolveOverridesEditor {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let host = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(tr!("docs_auth_ui.resolve_override_host_placeholder"))
        });
        let ip = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(tr!("docs_auth_ui.resolve_override_ip_placeholder"))
        });
        let subs = vec![cx.observe_global_in::<Locale>(window, |this, window, cx| {
            this.host.update(cx, |s, cx| {
                s.set_placeholder(
                    tr!("docs_auth_ui.resolve_override_host_placeholder"),
                    window,
                    cx,
                )
            });
            this.ip.update(cx, |s, cx| {
                s.set_placeholder(
                    tr!("docs_auth_ui.resolve_override_ip_placeholder"),
                    window,
                    cx,
                )
            });
        })];
        Self {
            host,
            ip,
            error: None,
            _subscriptions: subs,
        }
    }

    fn add_entry(&mut self, host: String, ip: String, cx: &mut Context<Self>) -> bool {
        let host = host.trim().to_string();
        let ip = ip.trim().to_string();
        if host.is_empty() {
            self.error = Some(tr!("docs_auth_ui.resolve_override_error_host"));
            cx.notify();
            return false;
        }
        if ip.parse::<std::net::IpAddr>().is_err() {
            self.error = Some(tr!("docs_auth_ui.resolve_override_error_ip"));
            cx.notify();
            return false;
        }
        settings::update(cx, |s| {
            s.request.resolve_overrides.push(KeyValue::new(host, ip));
        });
        self.error = None;
        cx.notify();
        true
    }

    fn add_from_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let host = self.host.read(cx).value().to_string();
        let ip = self.ip.read(cx).value().to_string();
        if self.add_entry(host, ip, cx) {
            self.host.update(cx, |s, cx| s.set_value("", window, cx));
            self.ip.update(cx, |s, cx| s.set_value("", window, cx));
        }
    }

    fn toggle(&mut self, index: usize, enabled: bool, cx: &mut Context<Self>) {
        settings::update(cx, |s| {
            if let Some(row) = s.request.resolve_overrides.get_mut(index) {
                row.enabled = enabled;
            }
        });
        cx.notify();
    }

    fn remove(&mut self, index: usize, cx: &mut Context<Self>) {
        settings::update(cx, |s| {
            if index < s.request.resolve_overrides.len() {
                s.request.resolve_overrides.remove(index);
            }
        });
        cx.notify();
    }
}

impl Render for ResolveOverridesEditor {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let mono = cx.theme().mono_font_family.clone();
        let rows = settings::current(cx).request.resolve_overrides.clone();

        v_flex()
            .id("resolve-overrides")
            .w_full()
            .gap_2p5()
            .when(rows.is_empty(), |el| {
                el.child(
                    div()
                        .text_xs()
                        .text_color(muted)
                        .child(tr!("docs_auth_ui.resolve_overrides_empty")),
                )
            })
            .children(rows.iter().enumerate().map(|(ix, row)| {
                let host = row.key.clone();
                let ip = row.value.clone();
                let enabled = row.enabled;
                h_flex()
                    .id(("resolve-override-row", ix))
                    .gap_2()
                    .items_center()
                    .child(
                        Checkbox::new(("resolve-override-enabled", ix))
                            .small()
                            .checked(enabled)
                            .accessibility_label(tr!(
                                "docs_auth_ui.resolve_override_toggle_aria",
                                host = host.clone()
                            ))
                            .on_click(cx.listener(move |this, val: &bool, _, cx| {
                                this.toggle(ix, *val, cx);
                            })),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_family(mono.clone())
                            .text_xs()
                            .when(!enabled, |d| d.text_color(muted))
                            .child(format!("{host} → {ip}")),
                    )
                    .child(
                        Button::new(("resolve-override-remove", ix))
                            .ghost()
                            .xsmall()
                            .label(tr!("cookies.delete"))
                            .accessibility_label(tr!(
                                "docs_auth_ui.resolve_override_remove_aria",
                                host = host
                            ))
                            .on_click(cx.listener(move |this, _, _, cx| this.remove(ix, cx))),
                    )
            }))
            .child(
                v_flex()
                    .gap_2()
                    .p_2()
                    .rounded(cx.theme().radius)
                    .border_1()
                    .border_color(cx.theme().border)
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(
                                div().flex_1().child(
                                    Input::new(&self.host)
                                        .small()
                                        .aria_label(tr!("docs_auth_ui.resolve_override_host")),
                                ),
                            )
                            .child(
                                div().w(px(150.)).child(
                                    Input::new(&self.ip)
                                        .small()
                                        .aria_label(tr!("docs_auth_ui.resolve_override_ip")),
                                ),
                            )
                            .child(
                                Button::new("resolve-override-add")
                                    .outline()
                                    .small()
                                    .label(tr!("docs_auth_ui.resolve_override_add"))
                                    .accessibility_label(tr!("docs_auth_ui.resolve_override_add"))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.add_from_inputs(window, cx)
                                    })),
                            ),
                    )
                    .when_some(self.error.clone(), |el, error| {
                        el.child(div().text_xs().text_color(cx.theme().danger).child(error))
                    }),
            )
    }
}

fn http_version_key(v: HttpVersionPref) -> SharedString {
    match v {
        HttpVersionPref::Auto => "auto",
        HttpVersionPref::Http1 => "http1",
        HttpVersionPref::Http2 => "http2",
        HttpVersionPref::Http3 => "http3",
    }
    .into()
}

fn http_version_label(v: HttpVersionPref) -> SharedString {
    match v {
        HttpVersionPref::Auto => tr!("settings.http_version_auto"),
        other => other.label().into(),
    }
}

fn dns_group() -> GroupSpec {
    GroupSpec::new()
        .title(tr!("dns.settings_title"))
        .description(tr!("dns.settings_desc"))
        .item(ItemSpec::custom(
            format!(
                "{} {} dns udp tcp dot doh doq doh3 tls quic nameserver resolver",
                tr!("dns.settings_title"),
                tr!("dns.settings_desc")
            ),
            |window, cx| {
                let dns_mode = settings::current(cx).request.dns.mode;
                let muted = cx.theme().muted_foreground;
                let mode_tabs = div()
                    .id("settings-dns-mode")
                    .role(Role::Group)
                    .aria_label(tr!("dns.mode"))
                    .child(
                        TabBar::new("settings-dns-mode-tabs")
                            .segmented()
                            .xsmall()
                            .selected_index(dns_mode.index())
                            .on_click(|ix: &usize, _, cx| {
                                let next = DnsMode::from_index(*ix);
                                settings::update(cx, |s| s.request.dns.mode = next);
                            })
                            .child(Tab::new().label(tr!("dns.mode_system")))
                            .child(Tab::new().label(tr!("dns.mode_custom"))),
                    );

                let editor = window.use_keyed_state("global-dns-editor", cx, |window, cx| {
                    let initial = settings::current(cx).request.dns.clone();
                    DnsConfigEditor::new(
                        "global-dns",
                        initial,
                        true,
                        |cx| settings::current(cx).request.dns.clone(),
                        |next, cx| settings::update(cx, |s| s.request.dns = next),
                        window,
                        cx,
                    )
                });

                let system_hint = (dns_mode == DnsMode::System).then(|| {
                    let servers = getcat_core::dns::system_nameservers();
                    let text: SharedString = if servers.is_empty() {
                        tr!("dns.system_hint_empty")
                    } else {
                        let list = servers
                            .iter()
                            .map(ToString::to_string)
                            .collect::<Vec<_>>()
                            .join(", ");
                        tr!("dns.system_hint_servers", servers = list)
                    };
                    div()
                        .text_xs()
                        .font_family(cx.theme().mono_font_family.clone())
                        .text_color(muted)
                        .child(text)
                });

                v_flex()
                    .w_full()
                    .p_3p5()
                    .gap_3()
                    .child(
                        h_flex()
                            .w_full()
                            .items_center()
                            .justify_between()
                            .gap_3()
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::MEDIUM)
                                    .child(tr!("dns.mode")),
                            )
                            .child(mode_tabs),
                    )
                    .when_some(system_hint, |v, hint| v.child(hint))
                    .when(dns_mode == DnsMode::Custom, |v| v.child(editor))
                    .into_any_element()
            },
        ))
        .item(ItemSpec::custom(
            format!(
                "{} {} dns hosts host ip resolve override",
                tr!("docs_auth_ui.resolve_overrides_title"),
                tr!("docs_auth_ui.resolve_overrides_desc")
            ),
            |window, cx| {
                let muted = cx.theme().muted_foreground;
                let editor = window.use_keyed_state(
                    "resolve-overrides-editor",
                    cx,
                    ResolveOverridesEditor::new,
                );
                v_flex()
                    .w_full()
                    .p_3p5()
                    .gap_2p5()
                    .child(
                        v_flex()
                            .gap_0p5()
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::MEDIUM)
                                    .child(tr!("docs_auth_ui.resolve_overrides_title")),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(muted)
                                    .child(tr!("docs_auth_ui.resolve_overrides_desc")),
                            ),
                    )
                    .child(editor)
                    .into_any_element()
            },
        ))
}

fn proxy_group() -> GroupSpec {
    GroupSpec::new()
        .title(tr!("settings.proxy"))
        .item(ItemSpec::labeled(
            tr!("settings.proxy_mode"),
            Some(tr!("settings.proxy_mode_desc")),
            |_, cx| {
                let current = proxy_mode_key(settings::current(cx).request.proxy.mode);
                setting_dropdown(
                    "settings-proxy-mode",
                    tr!("settings.proxy_mode"),
                    ProxyMode::ALL
                        .iter()
                        .map(|m| (proxy_mode_key(*m), proxy_mode_label(*m)))
                        .collect(),
                    current,
                    |value, cx| {
                        let mode = ProxyMode::ALL
                            .iter()
                            .copied()
                            .find(|m| proxy_mode_key(*m) == value)
                            .unwrap_or_default();
                        settings::update(cx, |s| s.request.proxy.mode = mode);
                    },
                )
            },
        ))
        .item(ItemSpec::labeled(
            tr!("settings.proxy_url"),
            Some(tr!("settings.proxy_url_desc")),
            |window, cx| {
                let value: SharedString = settings::current(cx).request.proxy.url.clone().into();
                setting_text_input(
                    "settings-proxy-url",
                    tr!("settings.proxy_url"),
                    value,
                    |value, cx| settings::update(cx, |s| s.request.proxy.url = value.to_string()),
                    window,
                    cx,
                )
            },
        ))
        .item(ItemSpec::labeled(
            tr!("settings.proxy_no_proxy"),
            Some(tr!("settings.proxy_no_proxy_desc")),
            |window, cx| {
                let value: SharedString =
                    settings::current(cx).request.proxy.no_proxy.clone().into();
                setting_text_input(
                    "settings-proxy-no-proxy",
                    tr!("settings.proxy_no_proxy"),
                    value,
                    |value, cx| {
                        settings::update(cx, |s| s.request.proxy.no_proxy = value.to_string())
                    },
                    window,
                    cx,
                )
            },
        ))
        .item(ItemSpec::custom(
            tr!("settings.proxy_url").to_string(),
            |_, cx| {
                let error = settings::current(cx).request.proxy.validate().err();
                let Some(err) = error else {
                    return div().id("proxy-error").into_any_element();
                };
                div()
                    .id("proxy-error")
                    .px_3p5()
                    .py_2()
                    .text_xs()
                    .text_color(cx.theme().danger)
                    .child(tr!("settings.proxy_invalid", error = err.to_string()))
                    .into_any_element()
            },
        ))
}

fn data_groups(workspace: WeakEntity<Workspace>) -> Vec<GroupSpec> {
    vec![
        GroupSpec::new()
            .title(tr!("settings.storage"))
            .description(tr!("settings.storage_desc"))
            .item(ItemSpec::custom(
                format!(
                    "{} {} {}",
                    tr!("settings.storage"),
                    tr!("settings.data_dir"),
                    tr!("settings.migrate_data_dir")
                ),
                |_, cx| {
                    div()
                        .w_full()
                        .p_3p5()
                        .child(data_directory::render_storage_body(cx))
                        .into_any_element()
                },
            )),
        key_storage_group(),
        external_secrets_group(),
        personal_identity_group(),
        mcp_server_group(workspace.clone()),
        history_group(workspace),
    ]
}

fn mcp_server_group(workspace: WeakEntity<Workspace>) -> GroupSpec {
    GroupSpec::new()
        .title(tr!("settings.mcp_server"))
        .description(tr!("settings.mcp_server_desc"))
        .item(ItemSpec::custom(
            format!(
                "{} {} {} getcat-cli mcp stdio claude cursor windsurf codex prompt",
                tr!("settings.mcp_server"),
                tr!("settings.mcp_server_desc"),
                tr!("settings.mcp_server_open"),
            ),
            move |_, cx| {
                let (cli_cmd, cli_found) = crate::ui::mcp_server_sheet::detect_cli_command();
                render_mcp_server_row(cli_cmd, cli_found, workspace.clone(), cx).into_any_element()
            },
        ))
}

fn render_mcp_server_row(
    cli_cmd: String,
    cli_found: bool,
    workspace: WeakEntity<Workspace>,
    cx: &App,
) -> gpui_kit::Div {
    let muted = cx.theme().muted_foreground;
    let status_color = if cli_found {
        cx.theme().success
    } else {
        cx.theme().warning
    };
    let status_text = if cli_found {
        tr!("settings.mcp_server_cli_found", command = cli_cmd)
    } else {
        tr!("settings.mcp_server_cli_missing")
    };
    let status_tip = status_text.clone();

    h_flex()
        .w_full()
        .p_3p5()
        .gap_3()
        .items_center()
        .justify_between()
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap_1()
                .child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .gap_2()
                        .items_center()
                        .child(
                            div()
                                .size_1p5()
                                .flex_none()
                                .rounded_full_style(cx)
                                .bg(status_color),
                        )
                        .child(
                            div()
                                .id("settings-mcp-cli-status")
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_xs()
                                .text_color(cx.theme().foreground)
                                .tooltip(move |window, cx| {
                                    Tooltip::new(status_tip.clone()).build(window, cx)
                                })
                                .child(status_text),
                        ),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(muted)
                        .child(tr!("settings.mcp_server_readonly_hint")),
                ),
        )
        .child(
            Button::new("settings-open-mcp-drawer")
                .outline()
                .small()
                .flex_none()
                .accessibility_label(tr!("settings.mcp_server_open"))
                .label(tr!("settings.mcp_server_open"))
                .on_click(move |_, window, cx| {
                    window.close_dialog(cx);
                    let _ = workspace.update(cx, |ws, cx| ws.open_mcp_server_drawer(window, cx));
                }),
        )
}

fn external_secrets_group() -> GroupSpec {
    GroupSpec::new()
        .title(tr!("docs_auth_ui.external_secrets_title"))
        .description(tr!("docs_auth_ui.external_secrets_desc"))
        .item(ItemSpec::labeled(
            tr!("docs_auth_ui.allow_1password"),
            Some(tr!("docs_auth_ui.allow_1password_desc")),
            |_, cx| {
                setting_switch(
                    "settings-allow-external-secrets",
                    tr!("docs_auth_ui.allow_1password"),
                    settings::current(cx).allow_external_secret_providers,
                    |value, cx| {
                        settings::update(cx, |s| s.allow_external_secret_providers = value);
                    },
                )
            },
        ))
}

fn key_storage_group() -> GroupSpec {
    let supported = getcat_core::crypto::keystore::OsKeyStore::supports_os_keychain();
    let desc = if supported {
        tr!("settings.use_os_keychain_desc")
    } else {
        tr!("settings.use_os_keychain_unsupported")
    };
    GroupSpec::new()
        .title(tr!("settings.key_storage"))
        .description(tr!("settings.key_storage_desc"))
        .item(ItemSpec::labeled(
            tr!("settings.use_os_keychain"),
            Some(desc),
            move |_, cx| {
                let migrating = workspaces::handle(cx).is_some_and(|h| {
                    matches!(h.keychain_migration, KeychainMigrationStatus::Migrating)
                });
                let checked = settings::current(cx).use_os_keychain;
                Switch::new("settings-use-os-keychain")
                    .small()
                    .accessibility_label(tr!("settings.use_os_keychain"))
                    .checked(checked)
                    .disabled(!supported || migrating)
                    .on_click(|value: &bool, _, cx| {
                        workspaces::set_use_os_keychain(*value, cx);
                    })
                    .into_any_element()
            },
        ))
        .item(ItemSpec::custom(
            format!(
                "{} {}",
                tr!("settings.key_storage"),
                tr!("settings.use_os_keychain")
            ),
            |_, cx| {
                let status = workspaces::handle(cx).map(|h| h.keychain_migration.clone());
                match status {
                    Some(KeychainMigrationStatus::Migrating) => div()
                        .w_full()
                        .px_3p5()
                        .py_2()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(tr!("settings.keychain_migrating"))
                        .into_any_element(),
                    Some(KeychainMigrationStatus::Done(count)) => div()
                        .w_full()
                        .px_3p5()
                        .py_2()
                        .text_xs()
                        .text_color(cx.theme().success)
                        .child(if count > 0 {
                            tr!("settings.keychain_migrated", count = count)
                        } else {
                            tr!("settings.keychain_switched")
                        })
                        .into_any_element(),
                    Some(KeychainMigrationStatus::Error(err)) => div()
                        .w_full()
                        .px_3p5()
                        .py_2()
                        .text_xs()
                        .text_color(cx.theme().danger)
                        .child(tr!("settings.keychain_migration_failed", error = err))
                        .into_any_element(),
                    Some(KeychainMigrationStatus::Idle) | None => div().into_any_element(),
                }
            },
        ))
}

fn personal_identity_group() -> GroupSpec {
    GroupSpec::new()
        .title(tr!("workspaces.device_identity_title"))
        .description(tr!("workspaces.device_identity_desc"))
        .item(ItemSpec::custom(
            format!(
                "{} {} {}",
                tr!("workspaces.device_identity_title"),
                tr!("workspaces.my_public_key"),
                tr!("workspaces.copy_public_key")
            ),
            |window, cx| {
                let notice = window.use_keyed_state("settings-identity-notice", cx, |_, _| {
                    Option::<(bool, SharedString)>::None
                });
                let notice_val = notice.read(cx).clone();
                let my_kem = workspaces::personal_kem_public_info(cx);
                let my_admin = workspaces::personal_admin_public_info(cx);
                let muted = cx.theme().muted_foreground;

                let body: AnyElement = match my_kem {
                    Some((kem_b64, kem_fp)) => {
                        let notice_kem = notice.clone();
                        let notice_admin = notice.clone();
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
                                            .flex_1()
                                            .min_w_0()
                                            .gap_0p5()
                                            .child(div().text_sm().child(tr!("workspaces.my_public_key")))
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .text_color(muted)
                                                    .child(match &my_admin {
                                                        Some((_, admin_fp)) => format!(
                                                            "ML-KEM-768+X25519 · {kem_fp}  |  ML-DSA-65 · {admin_fp}"
                                                        ),
                                                        None => format!("ML-KEM-768+X25519 · {kem_fp}"),
                                                    }),
                                            ),
                                    )
                                    .child(
                                        h_flex()
                                            .gap_2()
                                            .flex_none()
                                            .child(
                                                Button::new("settings-copy-kem-key")
                                                    .outline()
                                                    .small()
                                                    .accessibility_label(tr!(
                                                        "workspaces.copy_public_key"
                                                    ))
                                                    .label(tr!("workspaces.copy_public_key"))
                                                    .on_click(move |_, _, cx| {
                                                        cx.write_to_clipboard(
                                                            ClipboardItem::new_string(
                                                                kem_b64.clone(),
                                                            ),
                                                        );
                                                        notice_kem.update(cx, |n, cx| {
                                                            *n = Some((
                                                                false,
                                                                tr!("workspaces.copied_notice"),
                                                            ));
                                                            cx.notify();
                                                        });
                                                    }),
                                            )
                                            .when_some(my_admin, |row, (admin_b64, _)| {
                                                row.child(
                                                    Button::new("settings-copy-admin-key")
                                                        .ghost()
                                                        .small()
                                                        .accessibility_label(tr!(
                                                            "workspaces.copy_admin_key"
                                                        ))
                                                        .label(tr!("workspaces.copy_admin_key"))
                                                        .on_click(move |_, _, cx| {
                                                            cx.write_to_clipboard(
                                                                ClipboardItem::new_string(
                                                                    admin_b64.clone(),
                                                                ),
                                                            );
                                                            notice_admin.update(cx, |n, cx| {
                                                                *n = Some((
                                                                    false,
                                                                    tr!("workspaces.copied_notice"),
                                                                ));
                                                                cx.notify();
                                                            });
                                                        }),
                                                )
                                            }),
                                    ),
                            )
                            .into_any_element()
                    }
                    None => {
                        let notice_init = notice.clone();
                        h_flex()
                            .w_full()
                            .gap_3()
                            .items_center()
                            .justify_between()
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .gap_0p5()
                                    .child(
                                        div()
                                            .text_sm()
                                            .child(tr!("workspaces.identity_not_initialized")),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(muted)
                                            .child(tr!("workspaces.identity_not_initialized_desc")),
                                    ),
                            )
                            .child(
                                Button::new("settings-init-identity")
                                    .outline()
                                    .small()
                                    .accessibility_label(tr!("workspaces.generate_identity"))
                                    .label(tr!("workspaces.generate_identity"))
                                    .on_click(move |_, _, cx| {
                                        let notice_done = notice_init.clone();
                                        workspaces::initialize_personal_identity(
                                            cx,
                                            move |res, cx| {
                                                notice_done.update(cx, |n, cx| {
                                                    *n = Some(match res {
                                                        Ok(()) => (false, tr!("common.done")),
                                                        Err(e) => (true, SharedString::from(e)),
                                                    });
                                                    cx.notify();
                                                });
                                            },
                                        );
                                    }),
                            )
                            .into_any_element()
                    }
                };

                v_flex()
                    .w_full()
                    .px_3p5()
                    .py_2p5()
                    .gap_1p5()
                    .child(body)
                    .when_some(notice_val, |col, (is_err, msg)| {
                        col.child(
                            div()
                                .text_xs()
                                .text_color(if is_err {
                                    cx.theme().danger
                                } else {
                                    cx.theme().success
                                })
                                .child(msg),
                        )
                    })
                    .into_any_element()
            },
        ))
}

fn history_group(workspace: WeakEntity<Workspace>) -> GroupSpec {
    GroupSpec::new()
        .title(tr!("settings.history"))
        .item(ItemSpec::labeled(
            tr!("settings.history_max_entries"),
            None,
            |window, cx| {
                let value = settings::current(cx).history.clamped().max_entries as f64;
                setting_number_input(
                    "settings-history-max-entries",
                    tr!("settings.history_max_entries"),
                    value,
                    NumberBounds {
                        min: *HISTORY_ENTRIES_RANGE.start() as f64,
                        max: *HISTORY_ENTRIES_RANGE.end() as f64,
                        step: 10.0,
                    },
                    |value, cx| {
                        settings::update(cx, |s| {
                            s.history.max_entries = value.max(0.0).round() as usize;
                            s.history = s.history.clamped();
                        })
                    },
                    window,
                    cx,
                )
            },
        ))
        .item(ItemSpec::labeled(
            tr!("settings.history_save_responses"),
            Some(tr!("settings.history_save_responses_desc")),
            |_, cx| {
                setting_switch(
                    "settings-history-save-responses",
                    tr!("settings.history_save_responses"),
                    settings::current(cx).history.save_responses,
                    |value, cx| settings::update(cx, |s| s.history.save_responses = value),
                )
            },
        ))
        .item(ItemSpec::labeled(
            tr!("settings.history_max_body_kb"),
            None,
            |window, cx| {
                let value = settings::current(cx).history.clamped().max_body_kb as f64;
                setting_number_input(
                    "settings-history-max-body-kb",
                    tr!("settings.history_max_body_kb"),
                    value,
                    NumberBounds {
                        min: *HISTORY_BODY_KB_RANGE.start() as f64,
                        max: *HISTORY_BODY_KB_RANGE.end() as f64,
                        step: 256.0,
                    },
                    |value, cx| {
                        settings::update(cx, |s| {
                            s.history.max_body_kb = value.max(0.0).round() as u32;
                            s.history = s.history.clamped();
                        })
                    },
                    window,
                    cx,
                )
            },
        ))
        .item(ItemSpec::custom(
            tr!("settings.history_clear", count = 0).to_string(),
            move |window, cx| {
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
                h_flex()
                    .w_full()
                    .px_3p5()
                    .py_2p5()
                    .justify_end()
                    .child(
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
                    .into_any_element()
            },
        ))
}

fn updates_groups() -> Vec<GroupSpec> {
    vec![
        GroupSpec::new()
            .item(ItemSpec::labeled(
                tr!("settings.check_on_launch"),
                Some(tr!("settings.check_on_launch_desc")),
                |_, cx| {
                    setting_switch(
                        "settings-check-on-launch",
                        tr!("settings.check_on_launch"),
                        settings::current(cx).check_updates_on_launch,
                        |value, cx| settings::update(cx, |s| s.check_updates_on_launch = value),
                    )
                },
            ))
            .item(ItemSpec::labeled(
                tr!("settings.update_source"),
                Some(tr!("settings.update_source_desc")),
                |_, cx| {
                    let current = update_source_key(settings::current(cx).update_source);
                    setting_dropdown(
                        "settings-update-source",
                        tr!("settings.update_source"),
                        UpdateSourcePref::ALL
                            .iter()
                            .map(|p| (update_source_key(*p), update_source_label(*p)))
                            .collect(),
                        current,
                        |value, cx| {
                            let pref = UpdateSourcePref::ALL
                                .iter()
                                .copied()
                                .find(|p| update_source_key(*p) == value)
                                .unwrap_or_default();
                            settings::update(cx, |s| s.update_source = pref);
                        },
                    )
                },
            ))
            .item(ItemSpec::custom(
                tr!("settings.check_updates").to_string(),
                |_, cx| {
                    div()
                        .w_full()
                        .px_3p5()
                        .py_2p5()
                        .child(render_update_row(cx))
                        .into_any_element()
                },
            ))
            .item(ItemSpec::custom(
                format!(
                    "{} {}",
                    tr!("settings.update_trouble"),
                    tr!("settings.official_download")
                ),
                |_, cx| {
                    h_flex()
                        .w_full()
                        .px_3p5()
                        .py_2p5()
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
                        .into_any_element()
                },
            )),
    ]
}

fn about_kv_row(
    id: &'static str,
    label: impl Into<SharedString>,
    value: AnyElement,
    trailing: Option<AnyElement>,
    is_last: bool,
    cx: &App,
) -> AnyElement {
    let border = cx.theme().border;
    let muted = cx.theme().muted_foreground;
    h_flex()
        .w_full()
        .px_3p5()
        .py_2()
        .gap_3()
        .items_center()
        .when(!is_last, |h| {
            h.border_b_1().border_color(border.opacity(0.7))
        })
        .child(
            div()
                .w(rems(7.5))
                .flex_none()
                .text_xs()
                .text_color(muted)
                .child(SelectableText::new((id, 0usize), label)),
        )
        .child(div().flex_1().min_w_0().text_xs().child(value))
        .when_some(trailing, |h, extra| h.child(div().flex_none().child(extra)))
        .into_any_element()
}

fn about_groups() -> Vec<GroupSpec> {
    let app_search = format!(
        "{} {} {} {} {} {} {}",
        brand::APP_NAME,
        tr!("settings.version"),
        tr!("settings.author"),
        tr!("settings.license"),
        tr!("settings.website"),
        tr!("settings.repository"),
        tr!("settings.about_support")
    );
    let license_search = format!(
        "{} {} {} {} Apache-2.0",
        tr!("settings.open_source"),
        tr!("settings.app_license"),
        tr!("settings.third_party_components"),
        tr!("settings.third_party_note"),
    );

    vec![
        GroupSpec::new()
            .title(tr!("settings.about_app_info"))
            .custom_card()
            .item(ItemSpec::custom(app_search, |_, cx| {
                let border = cx.theme().border;
                let muted = cx.theme().muted_foreground;
                let mono = cx.theme().mono_font_family.clone();
                let website_label = brand::WEBSITE_URL.trim_start_matches("https://");
                let repo_label = brand::REPO_URL.trim_start_matches("https://");

                v_flex()
                    .w_full()
                    // 顶部品牌条：Logo + 标题 + 版本徽章 + 简介
                    .child(
                        h_flex()
                            .w_full()
                            .px_3p5()
                            .py_3()
                            .gap_3()
                            .items_center()
                            .border_b_1()
                            .border_color(border.opacity(0.7))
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
                                        h_flex()
                                            .gap_2()
                                            .items_center()
                                            .child(
                                                div()
                                                    .text_sm()
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .child(brand::APP_NAME),
                                            )
                                            .child(
                                                Tag::secondary().outline().xsmall().child(format!(
                                                    "v{}",
                                                    env!("CARGO_PKG_VERSION")
                                                )),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(muted)
                                            .child(tr!("settings.about_blurb")),
                                    ),
                            ),
                    )
                    // 统一单列 Key-Value 行：版本、作者、许可证、官网、仓库、支持
                    .child(about_kv_row(
                        "about-version",
                        tr!("settings.version"),
                        div()
                            .font_family(mono.clone())
                            .child(SelectableText::new(
                                ("about-version", 1usize),
                                env!("CARGO_PKG_VERSION"),
                            ))
                            .into_any_element(),
                        None,
                        false,
                        cx,
                    ))
                    .child(about_kv_row(
                        "about-author",
                        tr!("settings.author"),
                        SelectableText::new(("about-author", 1usize), brand::AUTHOR)
                            .into_any_element(),
                        None,
                        false,
                        cx,
                    ))
                    .child(about_kv_row(
                        "about-license",
                        tr!("settings.license"),
                        div()
                            .font_family(mono)
                            .child(SelectableText::new(
                                ("about-license", 1usize),
                                brand::LICENSE,
                            ))
                            .into_any_element(),
                        None,
                        false,
                        cx,
                    ))
                    .child(about_kv_row(
                        "about-website",
                        tr!("settings.website"),
                        Link::new("website-link")
                            .href(brand::WEBSITE_URL)
                            .text_xs()
                            .child(
                                h_flex()
                                    .gap_1()
                                    .items_center()
                                    .child(website_label)
                                    .child(Icon::new(IconName::ExternalLink).size_3()),
                            )
                            .into_any_element(),
                        None,
                        false,
                        cx,
                    ))
                    .child(about_kv_row(
                        "about-repo",
                        tr!("settings.repository"),
                        Link::new("repo-link")
                            .href(brand::REPO_URL)
                            .text_xs()
                            .child(
                                h_flex()
                                    .gap_1()
                                    .items_center()
                                    .child(repo_label)
                                    .child(Icon::new(IconName::ExternalLink).size_3()),
                            )
                            .into_any_element(),
                        None,
                        false,
                        cx,
                    ))
                    .child(about_kv_row(
                        "about-support",
                        tr!("settings.about_support"),
                        div()
                            .text_color(muted)
                            .child(tr!("settings.star_prompt"))
                            .into_any_element(),
                        Some(star_button().into_any_element()),
                        true,
                        cx,
                    ))
                    .into_any_element()
            })),
        GroupSpec::new()
            .title(tr!("settings.open_source"))
            .description(tr!("settings.third_party_note"))
            .custom_card()
            .item(ItemSpec::custom(license_search, move |_, cx| {
                v_flex()
                    .w_full()
                    .child(about_kv_row(
                        "about-app-license",
                        tr!("settings.app_license"),
                        SelectableText::new(("about-app-license", 1usize), "Apache License 2.0")
                            .into_any_element(),
                        Some(
                            Button::new("open-app-license")
                                .outline()
                                .xsmall()
                                .label(tr!("settings.view_license"))
                                .accessibility_label(tr!("settings.view_license"))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.open_about_subview(AboutSubview::AppLicense, cx);
                                }))
                                .into_any_element(),
                        ),
                        false,
                        cx,
                    ))
                    .child(about_kv_row(
                        "about-third-party",
                        tr!("settings.third_party_components"),
                        SelectableText::new(
                            ("about-third-party", 1usize),
                            tr!("settings.third_party_desc"),
                        )
                        .into_any_element(),
                        Some(
                            Button::new("open-third-party")
                                .outline()
                                .xsmall()
                                .label(tr!("settings.view_third_party"))
                                .accessibility_label(tr!("settings.view_third_party"))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.open_about_subview(AboutSubview::ThirdParty, cx);
                                }))
                                .into_any_element(),
                        ),
                        true,
                        cx,
                    ))
                    .into_any_element()
            })),
    ]
}

fn apply_shortcut_override(s: &mut AppSettings, id: &str, key: String) {
    if shortcuts::find_spec(id).is_some_and(|spec| shortcuts::same_as_default(spec, &key)) {
        s.shortcuts.remove(id);
    } else {
        s.shortcuts.insert(id.to_string(), key);
    }
}

fn shortcuts_groups(
    recording_shortcut: Option<&'static str>,
    shortcut_error: Option<(&'static str, ShortcutValidationError)>,
    shortcut_conflict: Option<&ShortcutConflict>,
    cx: &App,
) -> Vec<GroupSpec> {
    let overrides = settings::current(cx).shortcuts.clone();

    ShortcutGroup::ALL
        .into_iter()
        .map(|group| {
            let mut spec_group = GroupSpec::new().title(group.label());
            for spec in shortcuts::specs_in_group(group) {
                let action_label = spec.label();
                let current_ks = shortcuts::keystroke_for_spec(spec, &overrides);
                let current_display = current_ks.as_ref().map(Kbd::format);
                let customized = shortcuts::is_customized(spec, &overrides);
                let mut search_text = format!("{} {}", action_label, spec.id);
                if let Some(display) = &current_display {
                    search_text.push(' ');
                    search_text.push_str(display);
                }

                let id = spec.id;
                let recording = recording_shortcut == Some(id);
                let err_msg =
                    shortcut_error.and_then(|(err_id, err)| (err_id == id).then(|| err.message()));
                let conflict = shortcut_conflict.filter(|c| c.target_id == id).cloned();

                spec_group = spec_group.item(ItemSpec::custom(search_text, move |_, cx| {
                    let muted = cx.theme().muted_foreground;
                    let danger = cx.theme().danger;

                    let record_id = SharedString::from(format!("shortcut-record-{id}"));
                    let record_aria = tr!(
                        "settings.shortcuts_record_aria",
                        action = action_label.clone()
                    );
                    let record_btn = if recording {
                        Button::new(record_id)
                            .primary()
                            .xsmall()
                            .label(tr!("settings.shortcuts_press_keys"))
                            .accessibility_label(record_aria)
                            .tooltip(tr!("settings.shortcuts_record_hint"))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.start_shortcut_recording(id, window, cx);
                            }))
                    } else if let Some(display) = current_display.clone() {
                        Button::new(record_id)
                            .outline()
                            .xsmall()
                            .label(display)
                            .accessibility_label(record_aria)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.start_shortcut_recording(id, window, cx);
                            }))
                    } else {
                        Button::new(record_id)
                            .ghost()
                            .xsmall()
                            .label(tr!("settings.shortcuts_unbound"))
                            .accessibility_label(record_aria)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.start_shortcut_recording(id, window, cx);
                            }))
                    };

                    let reset_btn = customized.then(|| {
                        let reset_aria = tr!(
                            "settings.shortcuts_reset_aria",
                            action = action_label.clone()
                        );
                        Button::new(SharedString::from(format!("shortcut-reset-{id}")))
                            .ghost()
                            .xsmall()
                            .label(tr!("settings.shortcuts_reset_one"))
                            .accessibility_label(reset_aria)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.clear_shortcut_interaction();
                                settings::update(cx, |s| {
                                    s.shortcuts.remove(id);
                                });
                                cx.notify();
                            }))
                    });

                    h_flex()
                        .w_full()
                        .px_3p5()
                        .py_2p5()
                        .gap_4()
                        .items_center()
                        .justify_between()
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .gap_1()
                                .child(div().text_sm().child(action_label))
                                .when(recording && err_msg.is_none(), |v| {
                                    v.child(
                                        div()
                                            .text_xs()
                                            .text_color(muted)
                                            .child(tr!("settings.shortcuts_record_hint")),
                                    )
                                })
                                .when_some(err_msg, |v, msg| {
                                    v.child(div().text_xs().text_color(danger).child(msg))
                                })
                                .when_some(conflict, |v, conflict| {
                                    let other_name = shortcuts::find_spec(conflict.conflict_id)
                                        .map(|s| s.label())
                                        .unwrap_or_else(|| conflict.conflict_id.into());
                                    v.child(
                                        h_flex()
                                            .gap_2()
                                            .items_center()
                                            .flex_wrap()
                                            .child(div().text_xs().text_color(danger).child(tr!(
                                                "settings.shortcuts_conflict",
                                                action = other_name
                                            )))
                                            .child(
                                                Button::new(SharedString::from(format!(
                                                    "shortcut-replace-{id}"
                                                )))
                                                .outline()
                                                .xsmall()
                                                .label(tr!("settings.shortcuts_replace"))
                                                .accessibility_label(tr!(
                                                    "settings.shortcuts_replace"
                                                ))
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.resolve_shortcut_conflict(cx);
                                                })),
                                            )
                                            .child(
                                                Button::new(SharedString::from(format!(
                                                    "shortcut-cancel-conflict-{id}"
                                                )))
                                                .ghost()
                                                .xsmall()
                                                .label(tr!("settings.shortcuts_cancel"))
                                                .accessibility_label(tr!(
                                                    "settings.shortcuts_cancel"
                                                ))
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.cancel_shortcut_conflict(cx);
                                                })),
                                            ),
                                    )
                                }),
                        )
                        .child(
                            h_flex()
                                .flex_none()
                                .gap_1p5()
                                .items_center()
                                .children(reset_btn)
                                .child(record_btn),
                        )
                        .into_any_element()
                }));
            }
            spec_group
        })
        .collect()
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

/// 「在 GitHub 上加星」按钮：GitHub 的加星入口就在仓库首页，所以直接打开 [`brand::REPO_URL`]。
fn star_button() -> Button {
    Button::new("star-repo")
        .outline()
        .xsmall()
        .icon(IconName::Star)
        .label(tr!("settings.star_button"))
        .accessibility_label(tr!("settings.star_button"))
        .on_click(|_, _, cx| cx.open_url(brand::REPO_URL))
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
    pref.code().into()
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
    use gpui_kit::component::{Root, Theme, ThemeMode};
    use gpui_kit::{TestAppContext, size};

    #[test]
    fn page_discriminants_match_sidebar_order() {
        for (ix, page) in PAGE_ORDER.iter().enumerate() {
            assert_eq!(
                *page as usize, ix,
                "{page:?} 的判别值与它在 PAGE_ORDER 里的位置对不上"
            );
        }
    }

    #[test]
    fn updates_page_is_reachable_from_the_update_button() {
        assert!(PAGE_ORDER.contains(&SettingsPage::Updates));
        assert!(PAGE_ORDER.contains(&SettingsPage::About));
    }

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

    #[test]
    fn new_settings_locale_keys_exist_in_all_supported_locales() {
        let _locale = crate::i18n::locale_test_lock();
        let previous = rust_i18n::locale().to_string();
        let keys = [
            "settings.search_placeholder",
            "settings.no_results",
            "settings.general_subtitle",
            "settings.request_subtitle",
            "settings.data_subtitle",
            "settings.updates_subtitle",
            "settings.about_subtitle",
            "settings.about_app_info",
            "settings.about_support",
            "settings.open_source",
            "settings.app_license",
            "settings.third_party_components",
            "settings.third_party_desc",
            "settings.third_party_note",
            "settings.view_license",
            "settings.view_third_party",
            "settings.back_to_about",
            "settings.third_party_search",
            "settings.third_party_empty",
            "settings.copy_license",
            "settings.open_repository",
        ];
        for &locale in crate::i18n::SUPPORTED_LOCALES {
            rust_i18n::set_locale(locale);
            for key in keys {
                let text = rust_i18n::t!(key);
                assert!(
                    text.as_ref() != key,
                    "missing translation for `{key}` in locale `{locale}`"
                );
            }
        }
        rust_i18n::set_locale(&previous);
    }

    #[gpui_kit::test]
    fn settings_dialog_renders_two_column_layout_and_about_subviews(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::install(cx);
            crate::bridge::init(cx);
        });
        let view_slot: std::rc::Rc<std::cell::RefCell<Option<Entity<SettingsDialogView>>>> =
            std::rc::Rc::new(std::cell::RefCell::new(None));
        let slot_clone = view_slot.clone();
        let (_, cx) = cx.add_window_view(|window, cx| {
            let view = cx.new(|cx| {
                SettingsDialogView::new(
                    WeakEntity::new_invalid(),
                    SettingsPage::General,
                    window,
                    cx,
                )
            });
            *slot_clone.borrow_mut() = Some(view.clone());
            Root::new(view, window, cx)
        });
        let view = view_slot.borrow_mut().take().unwrap();

        for mode in [ThemeMode::Light, ThemeMode::Dark] {
            cx.update(|_, cx| Theme::change(mode, None, cx));
            for page in PAGE_ORDER {
                cx.update(|_, cx| view.update(cx, |v, cx| v.set_page(page, cx)));
                cx.update(|window, cx| {
                    let _ = window.draw(cx);
                });
            }
        }

        // 「关于」页子视图：Apache-2.0 原文 & 第三方组件列表搜索过滤
        cx.update(|_, cx| {
            view.update(cx, |v, cx| {
                v.set_page(SettingsPage::About, cx);
                v.open_about_subview(AboutSubview::AppLicense, cx);
            });
        });
        cx.draw(point(px(0.), px(0.)), size(px(840.), px(600.)), |_, _| {
            view.clone().into_any_element()
        });

        cx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.open_about_subview(AboutSubview::ThirdParty, cx);
                v.third_party_search
                    .update(cx, |input, cx| input.set_value("gpui-kit", window, cx));
            });
        });
        cx.draw(point(px(0.), px(0.)), size(px(840.), px(600.)), |_, _| {
            view.clone().into_any_element()
        });
    }

    #[gpui_kit::test]
    fn settings_dialog_updates_search_placeholders_on_locale_change(cx: &mut TestAppContext) {
        let _locale = crate::i18n::locale_test_lock();
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::install(cx);
            crate::bridge::init(cx);
            settings::install(cx, None);
        });
        let (view, cx) = cx.add_window_view(|window, cx| {
            SettingsDialogView::new(WeakEntity::new_invalid(), SettingsPage::General, window, cx)
        });

        cx.update(|_, cx| settings::update(cx, |s| s.language = LanguagePref::Chinese));
        cx.run_until_parked();
        cx.read(|app| {
            assert_eq!(
                view.read(app)
                    .search_input
                    .read(app)
                    .presentation()
                    .placeholder()
                    .as_ref(),
                rust_i18n::t!("settings.search_placeholder", locale = "zh-CN").as_ref()
            );
            assert_eq!(
                view.read(app)
                    .third_party_search
                    .read(app)
                    .presentation()
                    .placeholder()
                    .as_ref(),
                rust_i18n::t!("settings.third_party_search", locale = "zh-CN").as_ref()
            );
        });

        cx.update(|_, cx| settings::update(cx, |s| s.language = LanguagePref::English));
        cx.run_until_parked();
    }

    #[gpui_kit::test]
    fn open_settings_page_switches_page_when_already_open(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::install(cx);
            crate::bridge::init(cx);
        });
        let ws_slot: Rc<std::cell::RefCell<Option<Entity<Workspace>>>> =
            Rc::new(std::cell::RefCell::new(None));
        let ws_slot_clone = ws_slot.clone();
        let (_, cx) = cx.add_window_view(|window, cx| {
            let ws = cx.new(|cx| Workspace::new(window, cx));
            *ws_slot_clone.borrow_mut() = Some(ws.clone());
            Root::new(ws, window, cx)
        });
        let ws_entity = ws_slot.borrow_mut().take().unwrap();

        cx.update(|window, cx| {
            open_settings_page(ws_entity.clone(), SettingsPage::General, window, cx);
            let active = cx
                .global::<ActiveSettingsDialog>()
                .view
                .as_ref()
                .and_then(WeakEntity::upgrade)
                .unwrap();
            assert_eq!(active.read(cx).active_page, SettingsPage::General);

            open_settings_page(ws_entity, SettingsPage::About, window, cx);
            assert_eq!(active.read(cx).active_page, SettingsPage::About);
        });
    }

    #[gpui_kit::test]
    fn shortcuts_recorder_updates_conflicts_unbinds_and_resets(cx: &mut TestAppContext) {
        let _locale = crate::i18n::locale_test_lock();
        let previous = rust_i18n::locale().to_string();

        cx.update(|cx| {
            crate::i18n::init();
            gpui_kit::init(cx);
            crate::shortcuts::init(cx);
            crate::theme::install(cx);
            crate::bridge::init(cx);
            settings::install(cx, None);
        });
        let (view, cx) = cx.add_window_view(|window, cx| {
            SettingsDialogView::new(
                WeakEntity::new_invalid(),
                SettingsPage::Shortcuts,
                window,
                cx,
            )
        });

        // Start recording `close_tab` and simulate a non-conflicting key combination.
        cx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.start_shortcut_recording("close_tab", window, cx);
            });
        });
        let custom_combo = if cfg!(target_os = "macos") {
            "alt-cmd-w"
        } else {
            "ctrl-alt-w"
        };
        cx.simulate_keystrokes(custom_combo);
        cx.read(|app| {
            assert_eq!(
                settings::current(app)
                    .shortcuts
                    .get("close_tab")
                    .map(String::as_str),
                Some(custom_combo)
            );
            assert!(view.read(app).recording_shortcut.is_none());
        });

        // Simulate a conflict with `new_tab`, then accept replacement.
        let new_tab_key = if cfg!(target_os = "macos") {
            "cmd-t"
        } else {
            "ctrl-t"
        };
        cx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.start_shortcut_recording("close_tab", window, cx);
            });
        });
        cx.simulate_keystrokes(new_tab_key);
        cx.read(|app| {
            let conflict = view.read(app).shortcut_conflict.as_ref().unwrap();
            assert_eq!(conflict.target_id, "close_tab");
            assert_eq!(conflict.conflict_id, "new_tab");
        });
        cx.update(|_, cx| {
            view.update(cx, |v, cx| v.resolve_shortcut_conflict(cx));
        });
        cx.read(|app| {
            let s = &settings::current(app).shortcuts;
            assert_eq!(s.get("new_tab").map(String::as_str), Some(""));
            assert_eq!(s.get("close_tab").map(String::as_str), Some(new_tab_key));
            assert!(view.read(app).shortcut_conflict.is_none());
        });

        // Backspace unbinds the active shortcut; reset restores defaults.
        cx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.start_shortcut_recording("close_tab", window, cx);
            });
        });
        cx.simulate_keystrokes("backspace");
        cx.read(|app| {
            assert_eq!(
                settings::current(app)
                    .shortcuts
                    .get("close_tab")
                    .map(String::as_str),
                Some("")
            );
        });

        cx.update(|_, cx| settings::reset(cx));
        cx.read(|app| {
            assert!(settings::current(app).shortcuts.is_empty());
        });
        rust_i18n::set_locale(&previous);
    }

    #[gpui_kit::test]
    fn settings_color_scheme_applies_live_resets_to_ink_and_draws_cleanly(cx: &mut TestAppContext) {
        fn hex(color: gpui_kit::Hsla) -> u32 {
            let rgba = gpui_kit::Rgba::from(color);
            let to8 = |v: f32| (v * 255.0).round() as u32;
            (to8(rgba.r) << 16) | (to8(rgba.g) << 8) | to8(rgba.b)
        }

        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::install(cx);
            crate::bridge::init(cx);
            settings::install(cx, None);
        });
        let (view, cx) = cx.add_window_view(|window, cx| {
            SettingsDialogView::new(WeakEntity::new_invalid(), SettingsPage::General, window, cx)
        });

        for scheme in ColorScheme::ALL {
            cx.update(|_, cx| {
                settings::update(cx, |s| s.color_scheme = scheme);
            });
            for mode in [ThemeMode::Light, ThemeMode::Dark] {
                cx.update(|_, cx| Theme::change(mode, None, cx));
                cx.draw(point(px(0.), px(0.)), size(px(840.), px(600.)), |_, _| {
                    view.clone().into_any_element()
                });
            }
        }

        cx.update(|_, cx| {
            settings::update(cx, |s| s.color_scheme = ColorScheme::Lake);
            Theme::change(ThemeMode::Light, None, cx);
            assert_eq!(hex(cx.theme().primary), 0xb0d5df);

            settings::reset(cx);
            assert_eq!(settings::current(cx).color_scheme, ColorScheme::Ink);
            assert_eq!(hex(cx.theme().primary), 0x3b3c3c);
        });
    }

    #[gpui_kit::test]
    fn settings_data_page_includes_mcp_server_group_and_search_matches(cx: &mut TestAppContext) {
        let _locale = crate::i18n::locale_test_lock();
        let previous = rust_i18n::locale().to_string();
        cx.update(|cx| {
            crate::i18n::init();
            gpui_kit::init(cx);
            crate::theme::install(cx);
            crate::bridge::init(cx);
            settings::install(cx, None);
        });
        let (view, cx) = cx.add_window_view(|window, cx| {
            SettingsDialogView::new(WeakEntity::new_invalid(), SettingsPage::Data, window, cx)
        });
        cx.read(|app| {
            let v = view.read(app);
            let matched = v.visible_groups(SettingsPage::Data, "mcp", app);
            assert_eq!(matched.len(), 1);
            assert_eq!(matched[0].title, Some(tr!("settings.mcp_server")));
        });
        for mode in [ThemeMode::Light, ThemeMode::Dark] {
            cx.update(|_, cx| Theme::change(mode, None, cx));
            cx.draw(point(px(0.), px(0.)), size(px(840.), px(600.)), |_, _| {
                view.clone().into_any_element()
            });
        }
        rust_i18n::set_locale(&previous);
    }

    #[gpui_kit::test]
    fn settings_ui_font_sizes_and_families_draw_cleanly(cx: &mut TestAppContext) {
        let _locale = crate::i18n::locale_test_lock();
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::install(cx);
            crate::bridge::init(cx);
            settings::install(cx, None);
        });
        let (view, cx) = cx.add_window_view(|window, cx| {
            SettingsDialogView::new(WeakEntity::new_invalid(), SettingsPage::General, window, cx)
        });

        for size_px in [13, 16, 20] {
            for family in [
                None,
                Some(theme::SYSTEM_UI_FONT_FAMILY.to_owned()),
                Some("Missing UI Font".to_owned()),
            ] {
                cx.update(|_, cx| {
                    settings::update(cx, |s| {
                        s.ui_font_size = size_px;
                        s.ui_font_family = family.clone();
                    });
                });
                for mode in [ThemeMode::Light, ThemeMode::Dark] {
                    cx.update(|_, cx| Theme::change(mode, None, cx));
                    cx.draw(point(px(0.), px(0.)), size(px(840.), px(600.)), |_, _| {
                        view.clone().into_any_element()
                    });
                }
            }
        }
    }

    #[gpui_kit::test]
    fn settings_custom_ca_resolve_overrides_and_external_secrets_persist_and_render(
        cx: &mut TestAppContext,
    ) {
        let _locale = crate::i18n::locale_test_lock();
        cx.update(|cx| {
            crate::i18n::init();
            gpui_kit::init(cx);
            crate::theme::install(cx);
            crate::bridge::init(cx);
            settings::install(cx, None);
        });

        let tmp = tempfile::tempdir().unwrap();
        let valid_pem = tmp.path().join("custom-root.pem");
        std::fs::write(
            &valid_pem,
            "-----BEGIN CERTIFICATE-----\nMIIB\n-----END CERTIFICATE-----\n",
        )
        .unwrap();
        let invalid_pem = tmp.path().join("not-a-cert.txt");
        std::fs::write(&invalid_pem, "hello world").unwrap();

        let (_, visual_cx) = cx.add_window_view(|_, _| gpui_kit::EmptyView);
        let ca_editor = visual_cx.update(|_, cx| cx.new(|_| CustomCaCertsEditor::new()));
        let resolve_editor =
            visual_cx.update(|window, cx| cx.new(|cx| ResolveOverridesEditor::new(window, cx)));

        // Custom CA: reject invalid PEM, accept valid PEM, reject duplicate, then remove.
        visual_cx.update(|_, cx| {
            ca_editor.update(cx, |ed, cx| {
                ed.add_path(invalid_pem.clone(), cx);
                assert!(ed.error.is_some());
                assert!(settings::current(cx).request.custom_ca_certs.is_empty());

                ed.add_path(valid_pem.clone(), cx);
                assert!(ed.error.is_none());
                assert_eq!(
                    settings::current(cx).request.custom_ca_certs,
                    vec![valid_pem.clone()]
                );

                ed.add_path(valid_pem.clone(), cx);
                assert!(ed.error.is_some());
                assert_eq!(settings::current(cx).request.custom_ca_certs.len(), 1);
            });
        });

        // Host DNS Resolve Overrides: validate host & IP, add, toggle, remove.
        visual_cx.update(|_, cx| {
            resolve_editor.update(cx, |ed, cx| {
                assert!(!ed.add_entry("".into(), "127.0.0.1".into(), cx));
                assert!(!ed.add_entry("api.local".into(), "not-an-ip".into(), cx));
                assert!(ed.add_entry("api.local:8443".into(), "127.0.0.1".into(), cx));
                assert!(ed.add_entry("ipv6.local".into(), "::1".into(), cx));
                assert_eq!(settings::current(cx).request.resolve_overrides.len(), 2);

                ed.toggle(0, false, cx);
                assert!(!settings::current(cx).request.resolve_overrides[0].enabled);

                ed.remove(1, cx);
                assert_eq!(settings::current(cx).request.resolve_overrides.len(), 1);
                assert_eq!(
                    settings::current(cx).request.resolve_overrides[0].key,
                    "api.local:8443"
                );
            });
        });

        // External secret providers (1Password $op.) defaults false, toggles cleanly, and matches search.
        visual_cx.update(|_, cx| {
            assert!(!settings::current(cx).allow_external_secret_providers);
            settings::update(cx, |s| s.allow_external_secret_providers = true);
            assert!(settings::current(cx).allow_external_secret_providers);
            ca_editor.update(cx, |ed, cx| ed.remove(0, cx));
            assert!(settings::current(cx).request.custom_ca_certs.is_empty());
        });

        // Render Request & Data pages in both Light and Dark themes.
        let (view, vcx) = cx.add_window_view(|window, cx| {
            SettingsDialogView::new(WeakEntity::new_invalid(), SettingsPage::Request, window, cx)
        });
        vcx.read(|app| {
            let v = view.read(app);
            assert!(
                !v.visible_groups(SettingsPage::Request, "pem", app)
                    .is_empty()
            );
            assert!(
                !v.visible_groups(SettingsPage::Request, "dns", app)
                    .is_empty()
            );
            assert!(
                !v.visible_groups(SettingsPage::Data, "1password", app)
                    .is_empty()
            );
        });
        for page in [SettingsPage::Request, SettingsPage::Data] {
            vcx.update(|_, cx| view.update(cx, |v, cx| v.set_page(page, cx)));
            for mode in [ThemeMode::Light, ThemeMode::Dark] {
                vcx.update(|_, cx| Theme::change(mode, None, cx));
                vcx.draw(point(px(0.), px(0.)), size(px(840.), px(600.)), |_, _| {
                    view.clone().into_any_element()
                });
            }
        }
    }

    #[gpui_kit::test]
    fn settings_mcp_long_path_does_not_overlap_button_and_layout_metrics_stay_balanced(
        cx: &mut TestAppContext,
    ) {
        let _locale = crate::i18n::locale_test_lock();
        let previous = rust_i18n::locale().to_string();
        rust_i18n::set_locale("zh-CN");

        cx.update(|cx| {
            crate::i18n::init();
            gpui_kit::init(cx);
            crate::theme::install(cx);
            crate::bridge::init(cx);
            settings::install(cx, None);
        });

        assert_eq!(sidebar_inner_radius(px(14.)), px(13.));
        assert_eq!(sidebar_inner_radius(px(0.)), px(0.));
        assert_eq!(
            scroll_content_paddings(px(16.)),
            (px(20.), px(20. + SCROLLBAR_RIGHT_RESERVE))
        );

        struct McpRowHarness {
            row_width: gpui_kit::Pixels,
            captured: Rc<std::cell::RefCell<Vec<gpui_kit::Bounds<gpui_kit::Pixels>>>>,
        }

        impl Render for McpRowHarness {
            fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                let captured = self.captured.clone();
                div().w(self.row_width).child(
                    render_mcp_server_row(
                        r"C:\Users\ouyangwei\AppData\Local\Programs\GetCat\getcat-cli.exe"
                            .to_string(),
                        true,
                        WeakEntity::new_invalid(),
                        cx,
                    )
                    .on_children_prepainted(move |bounds, _, _| {
                        *captured.borrow_mut() = bounds;
                    }),
                )
            }
        }

        let child_bounds: Rc<std::cell::RefCell<Vec<gpui_kit::Bounds<gpui_kit::Pixels>>>> =
            Rc::new(std::cell::RefCell::new(Vec::new()));
        let row_width = px(540.);
        let captured = child_bounds.clone();
        let (harness, vcx) = cx.add_window_view(|_, _| McpRowHarness {
            row_width,
            captured,
        });
        vcx.draw(
            point(px(0.), px(0.)),
            size(row_width, px(120.)),
            move |_, _| harness.clone().into_any_element(),
        );

        let bounds = child_bounds.borrow();
        assert_eq!(
            bounds.len(),
            2,
            "MCP server row must have text col + button"
        );
        let (text_col, button) = (bounds[0], bounds[1]);
        assert!(
            text_col.right() <= button.left(),
            "long CLI path column ({:?}) overlapped MCP button ({:?})",
            text_col,
            button
        );
        assert!(
            button.right() <= row_width,
            "MCP button ({:?}) overflowed row width ({:?})",
            button,
            row_width
        );

        rust_i18n::set_locale(&previous);
    }

    #[gpui_kit::test]
    fn settings_dns_editor_manages_servers_and_renders_both_themes(cx: &mut TestAppContext) {
        let _locale = crate::i18n::locale_test_lock();
        let previous = rust_i18n::locale().to_string();
        rust_i18n::set_locale("en");

        cx.update(|cx| {
            crate::i18n::init();
            gpui_kit::init(cx);
            crate::theme::install(cx);
            crate::bridge::init(cx);
            settings::install(cx, None);
        });

        let (dns_editor, visual_cx) = cx.add_window_view(|window, cx| {
            let initial = settings::current(cx).request.dns.clone();
            DnsConfigEditor::new(
                "test-dns",
                initial,
                true,
                |cx| settings::current(cx).request.dns.clone(),
                |next, cx| settings::update(cx, |s| s.request.dns = next),
                window,
                cx,
            )
        });

        visual_cx.update(|_, cx| {
            dns_editor.update(cx, |ed, cx| {
                assert!(!ed.add_server_entry(String::new(), String::new(), cx));
                assert!(!ed.add_server_entry("ftp://1.1.1.1".into(), String::new(), cx));
                assert!(ed.add_server_entry(
                    "https://dns.google/dns-query".into(),
                    "8.8.8.8".into(),
                    cx,
                ));
                assert!(ed.add_server_entry(
                    "quic://dns.adguard-dns.com".into(),
                    "94.140.14.14".into(),
                    cx,
                ));
                assert!(ed.add_server_entry("1.1.1.1".into(), String::new(), cx));
                let dns = &settings::current(cx).request.dns;
                assert_eq!(dns.mode, DnsMode::Custom);
                assert_eq!(dns.servers.len(), 3);
            });
        });

        let (view, vcx) = cx.add_window_view(|window, cx| {
            SettingsDialogView::new(WeakEntity::new_invalid(), SettingsPage::Request, window, cx)
        });
        vcx.read(|app| {
            let v = view.read(app);
            assert!(
                !v.visible_groups(SettingsPage::Request, "doq", app)
                    .is_empty()
            );
            assert!(
                !v.visible_groups(SettingsPage::Request, "doh3", app)
                    .is_empty()
            );
        });
        for mode in [ThemeMode::Light, ThemeMode::Dark] {
            vcx.update(|_, cx| Theme::change(mode, None, cx));
            vcx.draw(point(px(0.), px(0.)), size(px(840.), px(600.)), |_, _| {
                view.clone().into_any_element()
            });
        }

        rust_i18n::set_locale(&previous);
    }
}
