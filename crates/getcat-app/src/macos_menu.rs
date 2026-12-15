//! Native macOS application menu bar (`GetCat`, `File`, `Edit`, `View`, `Window`, `Help`).
//!
//! Built via `cx.set_menus` so macOS renders the standard top menu bar and keeps `Quit`,
//! `Hide`, `About`, `Check for Updates`, `Settings`, `New Tab`, and `Help` links active even
//! after the last window is closed. Rebuilds automatically when the UI [`Locale`] changes.

use gpui_kit::component::input::{Copy, Cut, Paste, Redo, SelectAll, Undo};
use gpui_kit::{App, Menu, MenuItem, OsAction, SystemMenuType};

use crate::i18n::{Locale, tr};
use crate::{
    CheckForUpdates, CloseTab, CloseWindow, FindInResponse, Hide, HideOthers, Minimize, NewTab,
    OpenAbout, OpenCommandPalette, OpenDocs, OpenHistory, OpenReleaseNotes, OpenSettings, Quit,
    ReportIssue, SaveRequest, ShowAll, ToggleFullScreen, ToggleSidebar, Zoom, brand,
};

/// Installs the macOS menu bar and subscribes to UI locale updates so menu labels stay
/// synchronized when preferences load or the user switches languages at runtime.
pub fn install(cx: &mut App) {
    rebuild(cx);
    cx.observe_global::<Locale>(|cx| rebuild(cx)).detach();
}

/// Rebuilds the native macOS menu bar from the active locale and current keybindings.
pub fn rebuild(cx: &App) {
    cx.set_menus(build_menus());
}

/// Builds the full macOS menu bar hierarchy using the active `rust-i18n` locale.
pub fn build_menus() -> Vec<Menu> {
    vec![
        Menu {
            name: brand::APP_NAME.into(),
            items: vec![
                MenuItem::action(tr!("menu.about", app = brand::APP_NAME), OpenAbout),
                MenuItem::action(tr!("menu.check_updates"), CheckForUpdates),
                MenuItem::separator(),
                MenuItem::action(tr!("menu.settings"), OpenSettings),
                MenuItem::separator(),
                MenuItem::os_submenu(tr!("menu.services"), SystemMenuType::Services),
                MenuItem::separator(),
                MenuItem::action(tr!("menu.hide", app = brand::APP_NAME), Hide),
                MenuItem::action(tr!("menu.hide_others"), HideOthers),
                MenuItem::action(tr!("menu.show_all"), ShowAll),
                MenuItem::separator(),
                MenuItem::action(tr!("menu.quit", app = brand::APP_NAME), Quit),
            ],
            disabled: false,
        },
        Menu {
            name: tr!("menu.file"),
            items: vec![
                MenuItem::action(tr!("menu.new_tab"), NewTab),
                MenuItem::separator(),
                MenuItem::action(tr!("menu.save_request"), SaveRequest),
                MenuItem::separator(),
                MenuItem::action(tr!("menu.close_tab"), CloseTab),
                MenuItem::action(tr!("menu.close_window"), CloseWindow),
            ],
            disabled: false,
        },
        Menu {
            name: tr!("menu.edit"),
            items: vec![
                MenuItem::os_action(tr!("menu.undo"), Undo, OsAction::Undo),
                MenuItem::os_action(tr!("menu.redo"), Redo, OsAction::Redo),
                MenuItem::separator(),
                MenuItem::os_action(tr!("menu.cut"), Cut, OsAction::Cut),
                MenuItem::os_action(tr!("menu.copy"), Copy, OsAction::Copy),
                MenuItem::os_action(tr!("menu.paste"), Paste, OsAction::Paste),
                MenuItem::os_action(tr!("menu.select_all"), SelectAll, OsAction::SelectAll),
                MenuItem::separator(),
                MenuItem::action(tr!("menu.find_in_response"), FindInResponse),
            ],
            disabled: false,
        },
        Menu {
            name: tr!("menu.view"),
            items: vec![
                MenuItem::action(tr!("menu.command_palette"), OpenCommandPalette),
                MenuItem::action(tr!("menu.history"), OpenHistory),
                MenuItem::separator(),
                MenuItem::action(tr!("menu.toggle_sidebar"), ToggleSidebar),
                MenuItem::separator(),
                MenuItem::action(tr!("menu.toggle_fullscreen"), ToggleFullScreen),
            ],
            disabled: false,
        },
        Menu {
            name: tr!("menu.window"),
            items: vec![
                MenuItem::action(tr!("menu.minimize"), Minimize),
                MenuItem::action(tr!("menu.zoom"), Zoom),
            ],
            disabled: false,
        },
        Menu {
            name: tr!("menu.help"),
            items: vec![
                MenuItem::action(tr!("menu.documentation"), OpenDocs),
                MenuItem::action(tr!("menu.release_notes"), OpenReleaseNotes),
                MenuItem::separator(),
                MenuItem::action(tr!("menu.report_issue"), ReportIssue),
            ],
            disabled: false,
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use getcat_core::model::LanguagePref;
    use gpui_kit::{OwnedMenuItem, TestAppContext};

    #[test]
    fn build_menus_contains_standard_macos_hierarchy() {
        let _locale = crate::i18n::locale_test_lock();
        let previous = rust_i18n::locale().to_string();
        rust_i18n::set_locale(crate::i18n::EN);

        let menus = build_menus();
        let names: Vec<&str> = menus.iter().map(|m| m.name.as_ref()).collect();
        assert_eq!(
            names,
            vec![brand::APP_NAME, "File", "Edit", "View", "Window", "Help"]
        );

        let app_items: Vec<&str> = menus[0]
            .items
            .iter()
            .filter_map(|item| match item {
                MenuItem::Action { name, .. } => Some(name.as_ref()),
                MenuItem::SystemMenu(os) => Some(os.name.as_ref()),
                _ => None,
            })
            .collect();
        assert_eq!(
            app_items,
            vec![
                "About GetCat",
                "Check for Updates…",
                "Settings…",
                "Services",
                "Hide GetCat",
                "Hide Others",
                "Show All",
                "Quit GetCat",
            ]
        );

        let file_items: Vec<&str> = menus[1]
            .items
            .iter()
            .filter_map(|item| match item {
                MenuItem::Action { name, .. } => Some(name.as_ref()),
                _ => None,
            })
            .collect();
        assert_eq!(
            file_items,
            vec!["New Tab", "Save Request", "Close Tab", "Close Window"]
        );

        rust_i18n::set_locale(&previous);
    }

    #[gpui_kit::test]
    fn install_rebuilds_menus_on_locale_change(cx: &mut TestAppContext) {
        let _locale = crate::i18n::locale_test_lock();
        let previous = rust_i18n::locale().to_string();

        cx.update(|cx| {
            crate::i18n::apply(LanguagePref::English, cx);
            install(cx);
        });
        cx.read(|cx| {
            let menus = cx.get_menus().unwrap();
            assert_eq!(menus[1].name.as_ref(), "File");
            assert!(matches!(
                &menus[0].items[0],
                OwnedMenuItem::Action { name, .. } if name.as_str() == "About GetCat"
            ));
        });

        cx.update(|cx| crate::i18n::apply(LanguagePref::Chinese, cx));
        cx.run_until_parked();
        cx.read(|cx| {
            let menus = cx.get_menus().unwrap();
            assert_eq!(menus[1].name.as_ref(), "文件");
            assert!(matches!(
                &menus[0].items[0],
                OwnedMenuItem::Action { name, .. } if name.as_str() == "关于 GetCat"
            ));
        });

        cx.update(|cx| crate::i18n::apply(LanguagePref::English, cx));
        rust_i18n::set_locale(&previous);
    }
}
