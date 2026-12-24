//! Applies app-wide preferences and queues changes to `settings.json` through the store.

use std::sync::LazyLock;

use getcat_core::model::{AppSettings, EDITOR_FONT_SIZE_RANGE, UI_FONT_SIZE_RANGE};
use gpui_kit::{App, Global};

use crate::bridge;
use crate::i18n;
use crate::state::store::store;
use crate::state::update;
use crate::state::variables::VariablesHandle;
use crate::state::workspaces;
use crate::theme;

pub struct SettingsHandle {
    settings: AppSettings,
}

impl Global for SettingsHandle {}

static DEFAULT: LazyLock<AppSettings> = LazyLock::new(AppSettings::default);

/// Installs stored settings (`loaded` from `settings.json`, or defaults) and applies them immediately.
///
/// Production startup uses [`install_without_client`] before opening the main window and
/// [`install_client`] once the window is open; tests use this combined helper.
#[cfg(test)]
pub fn install(cx: &mut App, loaded: Option<AppSettings>) {
    install_without_client(cx, loaded);
    install_client(cx);
}

/// Installs stored preferences needed before the first window frame (editor font, UI locale)
/// without eagerly building the HTTP client set or loading client certificates.
///
/// Call [`install_client`] after the window opens and variables are installed.
pub fn install_without_client(cx: &mut App, loaded: Option<AppSettings>) {
    let settings = loaded.unwrap_or_default();
    apply_ui(&settings, cx);
    cx.set_global(SettingsHandle { settings });
    crate::shortcuts::apply(cx);
}

/// Builds the global HTTP client set from effective request settings and subscribes to variable
/// updates so proxy URLs referencing `{{var}}` rebuild automatically.
pub fn install_client(cx: &mut App) {
    let effective = effective_request_settings(cx);
    bridge::rebuild_client(cx, &effective);
    // Rebuild the client when variables or the active environment change and the proxy uses them.
    cx.observe_global::<VariablesHandle>(|cx| {
        let effective = workspaces::effective_request_settings(cx);
        if bridge::proxy_uses_variables(&effective) {
            bridge::rebuild_client(cx, &effective);
        }
    })
    .detach();
}

/// Whether [`SettingsHandle`] is installed in `cx` (false in isolated unit tests).
pub fn is_installed(cx: &App) -> bool {
    cx.try_global::<SettingsHandle>().is_some()
}

/// Borrowed view of the current settings; falls back to defaults when uninstalled (tests).
pub fn current(cx: &App) -> &AppSettings {
    cx.try_global::<SettingsHandle>()
        .map(|h| &h.settings)
        .unwrap_or(&DEFAULT)
}

/// 当前设置；未安装（只有测试会这样）时返回默认值的静态副本。
pub fn settings(cx: &App) -> AppSettings {
    current(cx).clone()
}

/// 修改设置：`f` 在副本上改；没变化则什么都不做，否则落盘 + 生效。
pub fn update(cx: &mut App, f: impl FnOnce(&mut AppSettings)) {
    let before = settings(cx);
    let mut next = before.clone();
    f(&mut next);
    next.ui_font_size = next
        .ui_font_size
        .clamp(*UI_FONT_SIZE_RANGE.start(), *UI_FONT_SIZE_RANGE.end());
    next.editor_font_size = next.editor_font_size.clamp(
        *EDITOR_FONT_SIZE_RANGE.start(),
        *EDITOR_FONT_SIZE_RANGE.end(),
    );
    if next == before {
        return;
    }
    if next.request != before.request {
        let effective = if let Some(h) = workspaces::handle(cx) {
            h.overrides.apply(
                &next.request,
                h.active_meta.as_ref().map(|m| &m.default_request),
            )
        } else {
            next.request.clone()
        };
        bridge::rebuild_client(cx, &effective);
    }
    if next.ui_font_family != before.ui_font_family || next.ui_font_size != before.ui_font_size {
        apply_ui_font(&next, cx);
    }
    if next.editor_font_family != before.editor_font_family
        || next.editor_font_size != before.editor_font_size
    {
        apply_editor_font(&next, cx);
    }
    if next.language != before.language {
        i18n::apply(next.language, cx);
    }
    let theme_changed = next.color_scheme != before.color_scheme
        || next.follow_system_high_contrast != before.follow_system_high_contrast;
    // 语言影响「自动」更新源的解析结果，所以语言变了也要重算；
    // 必须在 set_global 之后调，sync_source 要读到新设置。
    let source_inputs_changed =
        next.update_source != before.update_source || next.language != before.language;
    let shortcuts_changed = next.shortcuts != before.shortcuts;
    if workspaces::handle(cx).is_some() {
        workspaces::write_global_app_settings(cx, &next);
    } else if let Some(store) = store(cx) {
        store.write_settings(next.clone());
    }
    cx.set_global(SettingsHandle { settings: next });
    if theme_changed {
        theme::refresh_effective_theme(cx);
    }
    if shortcuts_changed {
        crate::shortcuts::apply(cx);
    }
    if source_inputs_changed {
        update::sync_source(cx);
    }
}

/// 恢复默认并落盘（设置对话框的"恢复默认"）。
/// Keeps `use_os_keychain` unchanged because switching key storage backends requires explicit
/// key migration and must not silently strand encrypted secrets.
pub fn reset(cx: &mut App) {
    let keep_keychain = current(cx).use_os_keychain;
    update(cx, |s| {
        *s = AppSettings::default();
        s.use_os_keychain = keep_keychain;
    });
}

/// Apply the stored UI preferences before the first window renders.
fn apply_ui(settings: &AppSettings, cx: &mut App) {
    let a11y = crate::accessibility::state(cx);
    let effective = theme::effective_color_scheme(
        settings.color_scheme,
        settings.follow_system_high_contrast,
        a11y,
    );
    theme::apply_color_scheme(effective, cx);
    apply_ui_font(settings, cx);
    apply_editor_font(settings, cx);
    i18n::apply(settings.language, cx);
}

fn effective_request_settings(cx: &App) -> getcat_core::model::RequestSettings {
    let req = &current(cx).request;
    if let Some(h) = workspaces::handle(cx) {
        h.overrides
            .apply(req, h.active_meta.as_ref().map(|m| &m.default_request))
    } else {
        req.clone()
    }
}

fn apply_ui_font(settings: &AppSettings, cx: &mut App) {
    theme::apply_ui_font(
        settings.ui_font_family.as_deref(),
        settings.ui_font_size,
        cx,
    );
}

fn apply_editor_font(settings: &AppSettings, cx: &mut App) {
    theme::apply_editor_font(
        settings.editor_font_family.as_deref(),
        settings.editor_font_size,
        cx,
    );
}
