//! Bridge for OS-level accessibility display preferences (currently macOS).
//!
//! Reads and live-observes `NSWorkspace` display accessibility options:
//! - Increase Contrast (drives automatic `ColorScheme::HighContrast` when enabled in settings)
//! - Reduce Motion (live-syncs `gpui_kit::base::apply_system_reduce_motion`, filling the gap
//!   where `gpui-base`'s macOS backend only reads the setting at startup)
//! - Differentiate Without Color (adds distinct icons/shapes alongside status colors)
//! - Reduce Transparency (flattens translucent tints/overlays to opaque colors)
//!
//! Also resolves the effective light/dark `ThemeMode` directly from AppKit's
//! `NSAppearance::bestMatchFromAppearancesWithNames`, working around an upstream
//! `gpui_platform_macos 0.3.0` bug where high-contrast dark appearances fall back to `Light`.

use gpui_kit::component::ThemeMode;
use gpui_kit::{App, Global, Window};

/// Snapshot of active OS display accessibility preferences.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SystemAccessibility {
    pub increase_contrast: bool,
    pub reduce_motion: bool,
    pub differentiate_without_color: bool,
    pub reduce_transparency: bool,
}

impl Global for SystemAccessibility {}

/// Returns the latest observed OS accessibility display flags.
pub fn state(cx: &App) -> SystemAccessibility {
    cx.try_global::<SystemAccessibility>()
        .copied()
        .unwrap_or_default()
}

/// Returns `true` when running on GPUI's deterministic test scheduler.
fn is_test_scheduler(cx: &App) -> bool {
    cx.background_executor()
        .scheduler_executor()
        .scheduler()
        .as_test()
        .is_some()
}

/// Applies a new [`SystemAccessibility`] snapshot, updating the active theme and refreshing
/// windows whenever any flag changed. Exposed for tests to simulate OS toggles deterministically.
#[cfg(any(target_os = "macos", test))]
pub fn apply_snapshot(next: SystemAccessibility, cx: &mut App) {
    let prev = state(cx);
    if prev == next && cx.has_global::<SystemAccessibility>() {
        return;
    }
    cx.set_global(next);
    if cx.has_global::<gpui_kit::component::Theme>() {
        crate::theme::refresh_effective_theme(cx);
    }
    cx.refresh_windows();
}

/// Resolves the OS light/dark mode safely across platforms.
///
/// On macOS, queries `NSApplication::effectiveAppearance` with
/// `bestMatchFromAppearancesWithNames` so high-contrast dark mode
/// (`NSAppearanceNameAccessibilityHighContrastDarkAqua` / `...VibrantDark`) is correctly
/// recognized as `ThemeMode::Dark` instead of falling back to `Light` in `gpui_platform_macos`.
pub fn system_theme_mode(window: Option<&Window>, cx: &App) -> ThemeMode {
    #[cfg(target_os = "macos")]
    {
        if !is_test_scheduler(cx)
            && let Some(mode) = macos::effective_theme_mode()
        {
            return mode;
        }
    }
    ThemeMode::from(
        window
            .map(|w| w.appearance())
            .unwrap_or_else(|| cx.window_appearance()),
    )
}

/// Initializes system accessibility state and starts live observation on macOS.
///
/// Skipped under GPUI's test scheduler so tests never depend on host OS settings.
pub fn init(cx: &mut App) {
    if is_test_scheduler(cx) {
        cx.set_global(SystemAccessibility::default());
        return;
    }

    #[cfg(target_os = "macos")]
    macos::init(cx);

    #[cfg(not(target_os = "macos"))]
    cx.set_global(SystemAccessibility::default());
}

#[cfg(target_os = "macos")]
mod macos {
    use std::ptr::NonNull;

    use block2::RcBlock;
    use futures::StreamExt as _;
    use futures::channel::mpsc;
    use gpui_kit::component::ThemeMode;
    use gpui_kit::{App, Global, Task};
    use objc2::MainThreadMarker;
    use objc2::rc::Retained;
    use objc2::runtime::ProtocolObject;
    use objc2_app_kit::{
        NSAppearanceNameAqua, NSAppearanceNameDarkAqua, NSApplication, NSWorkspace,
        NSWorkspaceAccessibilityDisplayOptionsDidChangeNotification,
    };
    use objc2_foundation::{NSArray, NSNotification, NSObjectProtocol};

    use super::{SystemAccessibility, apply_snapshot};

    struct AccessibilityObserver {
        _token: Retained<ProtocolObject<dyn NSObjectProtocol>>,
        _task: Task<()>,
    }

    impl Global for AccessibilityObserver {}

    fn read_snapshot() -> SystemAccessibility {
        let workspace = NSWorkspace::sharedWorkspace();
        SystemAccessibility {
            increase_contrast: workspace.accessibilityDisplayShouldIncreaseContrast(),
            reduce_motion: workspace.accessibilityDisplayShouldReduceMotion(),
            differentiate_without_color: workspace
                .accessibilityDisplayShouldDifferentiateWithoutColor(),
            reduce_transparency: workspace.accessibilityDisplayShouldReduceTransparency(),
        }
    }

    pub(super) fn effective_theme_mode() -> Option<ThemeMode> {
        let mtm = MainThreadMarker::new()?;
        let app = NSApplication::sharedApplication(mtm);
        let appearance = app.effectiveAppearance();
        // SAFETY: `NSAppearanceNameAqua` and `NSAppearanceNameDarkAqua` are immutable
        // AppKit extern constants valid for the lifetime of the process on the main thread.
        let names =
            unsafe { NSArray::from_slice(&[NSAppearanceNameAqua, NSAppearanceNameDarkAqua]) };
        let matched = appearance.bestMatchFromAppearancesWithNames(&names)?;
        // SAFETY: `NSAppearanceNameDarkAqua` is a valid extern static `NSString` constant.
        let is_dark = unsafe { &*matched == NSAppearanceNameDarkAqua };
        Some(if is_dark {
            ThemeMode::Dark
        } else {
            ThemeMode::Light
        })
    }

    fn sync_from_macos(cx: &mut App) {
        let next = read_snapshot();
        gpui_kit::base::apply_system_reduce_motion(cx);
        apply_snapshot(next, cx);
    }

    pub(super) fn init(cx: &mut App) {
        if cx.has_global::<AccessibilityObserver>() {
            return;
        }
        sync_from_macos(cx);

        let (tx, mut rx) = mpsc::unbounded::<()>();
        let block = RcBlock::new(move |_note: NonNull<NSNotification>| {
            // Never borrow GPUI `App` synchronously from an ObjC notification callback;
            // hop through the async channel so the update runs cleanly on the main loop.
            let _ = tx.unbounded_send(());
        });

        let center = NSWorkspace::sharedWorkspace().notificationCenter();
        // SAFETY: `NSWorkspaceAccessibilityDisplayOptionsDidChangeNotification` is a valid
        // AppKit notification name constant, and `token` is retained inside `AccessibilityObserver`
        // and unregistered in `Drop`.
        let token = unsafe {
            center.addObserverForName_object_queue_usingBlock(
                Some(NSWorkspaceAccessibilityDisplayOptionsDidChangeNotification),
                None,
                None,
                &block,
            )
        };

        let task = cx.spawn(async move |cx| {
            while rx.next().await.is_some() {
                cx.update(sync_from_macos);
            }
        });

        cx.set_global(AccessibilityObserver {
            _token: token,
            _task: task,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::TestAppContext;

    #[gpui_kit::test]
    fn defaults_and_apply_snapshot_update_global_state(cx: &mut TestAppContext) {
        cx.update(|cx| {
            init(cx);
            assert_eq!(state(cx), SystemAccessibility::default());

            let next = SystemAccessibility {
                increase_contrast: true,
                reduce_motion: true,
                differentiate_without_color: true,
                reduce_transparency: true,
            };
            apply_snapshot(next, cx);
            assert_eq!(state(cx), next);

            apply_snapshot(SystemAccessibility::default(), cx);
            assert_eq!(state(cx), SystemAccessibility::default());
        });
    }
}
