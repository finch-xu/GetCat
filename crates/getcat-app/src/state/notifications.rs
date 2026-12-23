//! Opt-in cross-platform OS desktop notifications routed through `gpui-component`.
//!
//! IMPORTANT: Never call `cx.on_system_notification_response(...)` directly — `gpui-component`
//! owns the single app-global response handler and routes clicks on
//! `Notification::system().on_click(...)` back to the owning window.

use std::time::Duration;

use gpui_kit::component::{
    Sizable as _, WindowExt as _,
    button::{Button, ButtonVariants as _},
    notification::Notification,
};
use gpui_kit::{App, ElementId, SharedString, WeakEntity, Window};

use crate::i18n::tr;
use crate::state::settings;
use crate::state::workspace::Workspace;
use crate::ui::settings_dialog::{SettingsPage, open_settings_page};

/// Minimum request duration before a completed background request posts a desktop notification.
pub const LONG_REQUEST_NOTIFY_THRESHOLD: Duration = Duration::from_secs(5);

/// Returns `true` when a background event should be delivered as an OS desktop notification:
/// the user explicitly opted in via `system_notifications` AND the window is not active.
pub fn should_send_system_notification(window: &Window, cx: &App) -> bool {
    settings::current(cx).system_notifications && !window.is_window_active()
}

/// Delivers an OS-only desktop notification when [`should_send_system_notification`] allows it.
///
/// Returns `true` if the notification was dispatched to the OS notification center, or `false`
/// when suppressed (disabled in settings or window is currently active).
pub fn push_background_system<T: 'static>(
    key: impl Into<ElementId>,
    title: SharedString,
    body: SharedString,
    on_click: impl Fn(&mut Window, &mut App) + 'static,
    window: &mut Window,
    cx: &mut App,
) -> bool {
    if !should_send_system_notification(window, cx) {
        return false;
    }
    let note = Notification::new()
        .id1::<T>(key)
        .title(title)
        .message(body)
        .system()
        .on_click(move |_, window, cx| on_click(window, cx));
    window.push_notification(note, cx);
    true
}

/// Stable notification ID namespace for the contextual enable-notifications toast.
struct EnableNotificationsPrompt;

/// Shows an in-app prompt suggesting the user enable desktop notifications in Settings.
pub fn push_enable_notifications_prompt(
    workspace: WeakEntity<Workspace>,
    window: &mut Window,
    cx: &mut App,
) {
    let note = Notification::info(tr!("schedules.notifications_disabled_toast"))
        .id1::<EnableNotificationsPrompt>("enable-notifications")
        .action(move |_, _, cx| {
            let ws = workspace.clone();
            Button::new("open-settings-notifications")
                .primary()
                .small()
                .label(tr!("schedules.enable_notifications_btn"))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.dismiss(window, cx);
                    if let Some(ws) = ws.upgrade() {
                        open_settings_page(ws, SettingsPage::General, window, cx);
                    }
                }))
        });
    window.push_notification(note, cx);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::settings;
    use gpui_kit::TestAppContext;

    #[gpui_kit::test]
    fn should_send_requires_opt_in_and_inactive_window(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            settings::install(cx, None);
        });
        let win = cx.add_empty_window();
        let win_handle = win.update(|window, _| window.window_handle());

        // Initially inactive and default is OFF: never send.
        win.update(|window, cx| {
            assert!(!window.is_window_active());
            assert!(!settings::current(cx).system_notifications);
            assert!(!should_send_system_notification(window, cx));

            // Enable opt-in: allowed while window is inactive.
            settings::update(cx, |s| s.system_notifications = true);
            assert!(should_send_system_notification(window, cx));
        });

        // Activating the window suppresses OS notifications in favor of in-app UI.
        win.update(|window, _| window.activate_window());
        win.run_until_parked();
        win.update(|window, cx| {
            assert!(window.is_window_active());
            assert!(!should_send_system_notification(window, cx));
        });

        // Switching focus to another window makes the first inactive again.
        let other = cx.add_empty_window();
        other.update(|window, _| window.activate_window());
        other.run_until_parked();
        other
            .update(|_, cx| {
                win_handle.update(cx, |_, window, cx| {
                    assert!(!window.is_window_active());
                    assert!(should_send_system_notification(window, cx));
                })
            })
            .unwrap();
    }
}
