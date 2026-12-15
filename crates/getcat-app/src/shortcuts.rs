//! Declarative keyboard shortcut registry, validation, conflict detection, and live GPUI keymap sync.

use std::collections::BTreeMap;

use gpui_kit::component::kbd::Kbd;
use gpui_kit::{Action, App, Global, KeyBinding, Keystroke, OperatingSystem, SharedString};

use crate::i18n::tr;
use crate::state::settings;
use crate::{
    CloseTab, CopyResponse, FindInResponse, NewTab, OpenClearHistory, OpenCommandPalette,
    OpenHistory, OpenSettings, SaveRequest, SendRequest, ToggleResponsePretty, ToggleResponseWrap,
    ToggleSidebar,
};

#[cfg(target_os = "macos")]
use crate::{CloseWindow, Hide, HideOthers, Minimize, Quit, ToggleFullScreen};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShortcutGroup {
    Request,
    TabsAndWindow,
    Navigation,
    Response,
}

impl ShortcutGroup {
    pub const ALL: [ShortcutGroup; 4] = [
        ShortcutGroup::Request,
        ShortcutGroup::TabsAndWindow,
        ShortcutGroup::Navigation,
        ShortcutGroup::Response,
    ];

    pub fn label(self) -> SharedString {
        match self {
            ShortcutGroup::Request => tr!("settings.shortcuts_group_request"),
            ShortcutGroup::TabsAndWindow => tr!("settings.shortcuts_group_tabs"),
            ShortcutGroup::Navigation => tr!("settings.shortcuts_group_navigation"),
            ShortcutGroup::Response => tr!("settings.shortcuts_group_response"),
        }
    }
}

pub struct ShortcutSpec {
    pub id: &'static str,
    pub group: ShortcutGroup,
    pub label_key: &'static str,
    pub default_macos: &'static str,
    pub default_other: &'static str,
    build_action: fn() -> Box<dyn Action>,
}

impl ShortcutSpec {
    pub fn label(&self) -> SharedString {
        tr!(self.label_key)
    }

    pub fn default_key(&self) -> &'static str {
        if cfg!(target_os = "macos") {
            self.default_macos
        } else {
            self.default_other
        }
    }

    pub fn action(&self) -> Box<dyn Action> {
        (self.build_action)()
    }
}

pub const SHORTCUTS: &[ShortcutSpec] = &[
    ShortcutSpec {
        id: "send_request",
        group: ShortcutGroup::Request,
        label_key: "settings.shortcut_actions.send_request",
        default_macos: "cmd-enter",
        default_other: "ctrl-enter",
        build_action: || Box::new(SendRequest),
    },
    ShortcutSpec {
        id: "save_request",
        group: ShortcutGroup::Request,
        label_key: "settings.shortcut_actions.save_request",
        default_macos: "cmd-s",
        default_other: "ctrl-s",
        build_action: || Box::new(SaveRequest),
    },
    ShortcutSpec {
        id: "new_tab",
        group: ShortcutGroup::TabsAndWindow,
        label_key: "settings.shortcut_actions.new_tab",
        default_macos: "cmd-t",
        default_other: "ctrl-t",
        build_action: || Box::new(NewTab),
    },
    ShortcutSpec {
        id: "close_tab",
        group: ShortcutGroup::TabsAndWindow,
        label_key: "settings.shortcut_actions.close_tab",
        default_macos: "cmd-w",
        default_other: "ctrl-w",
        build_action: || Box::new(CloseTab),
    },
    #[cfg(target_os = "macos")]
    ShortcutSpec {
        id: "close_window",
        group: ShortcutGroup::TabsAndWindow,
        label_key: "settings.shortcut_actions.close_window",
        default_macos: "cmd-shift-w",
        default_other: "",
        build_action: || Box::new(CloseWindow),
    },
    ShortcutSpec {
        id: "open_command_palette",
        group: ShortcutGroup::Navigation,
        label_key: "settings.shortcut_actions.open_command_palette",
        default_macos: "cmd-k",
        default_other: "ctrl-k",
        build_action: || Box::new(OpenCommandPalette),
    },
    ShortcutSpec {
        id: "toggle_sidebar",
        group: ShortcutGroup::Navigation,
        label_key: "settings.shortcut_actions.toggle_sidebar",
        default_macos: "cmd-b",
        default_other: "ctrl-b",
        build_action: || Box::new(ToggleSidebar),
    },
    ShortcutSpec {
        id: "open_history",
        group: ShortcutGroup::Navigation,
        label_key: "settings.shortcut_actions.open_history",
        default_macos: "cmd-y",
        default_other: "ctrl-h",
        build_action: || Box::new(OpenHistory),
    },
    ShortcutSpec {
        id: "open_clear_history",
        group: ShortcutGroup::Navigation,
        label_key: "settings.shortcut_actions.open_clear_history",
        default_macos: "cmd-shift-backspace",
        default_other: "ctrl-shift-delete",
        build_action: || Box::new(OpenClearHistory),
    },
    ShortcutSpec {
        id: "open_settings",
        group: ShortcutGroup::Navigation,
        label_key: "settings.shortcut_actions.open_settings",
        default_macos: "cmd-,",
        default_other: "ctrl-,",
        build_action: || Box::new(OpenSettings),
    },
    ShortcutSpec {
        id: "find_in_response",
        group: ShortcutGroup::Response,
        label_key: "settings.shortcut_actions.find_in_response",
        default_macos: "cmd-f",
        default_other: "ctrl-f",
        build_action: || Box::new(FindInResponse),
    },
    ShortcutSpec {
        id: "copy_response",
        group: ShortcutGroup::Response,
        label_key: "settings.shortcut_actions.copy_response",
        default_macos: "cmd-shift-c",
        default_other: "ctrl-shift-c",
        build_action: || Box::new(CopyResponse),
    },
    ShortcutSpec {
        id: "toggle_response_wrap",
        group: ShortcutGroup::Response,
        label_key: "settings.shortcut_actions.toggle_response_wrap",
        default_macos: "alt-z",
        default_other: "alt-z",
        build_action: || Box::new(ToggleResponseWrap),
    },
    ShortcutSpec {
        id: "toggle_response_pretty",
        group: ShortcutGroup::Response,
        label_key: "settings.shortcut_actions.toggle_response_pretty",
        default_macos: "alt-shift-f",
        default_other: "alt-shift-f",
        build_action: || Box::new(ToggleResponsePretty),
    },
];

pub fn specs_in_group(group: ShortcutGroup) -> impl Iterator<Item = &'static ShortcutSpec> {
    SHORTCUTS.iter().filter(move |s| s.group == group)
}

pub fn find_spec(id: &str) -> Option<&'static ShortcutSpec> {
    SHORTCUTS.iter().find(|s| s.id == id)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShortcutValidationError {
    NeedsModifier,
    Reserved,
}

impl ShortcutValidationError {
    pub fn message(self) -> SharedString {
        match self {
            ShortcutValidationError::NeedsModifier => tr!("settings.shortcuts_err_modifier"),
            ShortcutValidationError::Reserved => tr!("settings.shortcuts_err_reserved"),
        }
    }
}

/// Snapshot of `gpui-kit` base keybindings taken right after `gpui_kit::init(cx)` so runtime
/// rebinds can rebuild the keymap without wiping component/root bindings.
struct BaseKeyBindings(Vec<KeyBinding>);

impl Global for BaseKeyBindings {}

/// Snapshots `gpui-kit` bindings and installs GetCat's initial keybindings.
pub fn init(cx: &mut App) {
    let base = cx.key_bindings().borrow().bindings().cloned().collect();
    cx.set_global(BaseKeyBindings(base));
    apply(cx);
}

/// Rebuilds the active GPUI keymap (and macOS native menus) from `settings::current(cx).shortcuts`.
/// No-ops if [`init`] has not run (e.g. isolated unit tests that skip `main.rs` startup).
pub fn apply(cx: &mut App) {
    let Some(base) = cx.try_global::<BaseKeyBindings>().map(|b| b.0.clone()) else {
        return;
    };

    let overrides = settings::current(cx).shortcuts.clone();

    cx.clear_key_bindings();
    cx.bind_keys(base);

    let mut bindings = fixed_bindings();
    for spec in SHORTCUTS {
        let Some(key_str) = effective_binding(spec, &overrides) else {
            continue;
        };
        if let Ok(binding) = KeyBinding::load(key_str, spec.action(), None, false, None, cx) {
            bindings.push(binding);
        } else {
            tracing::warn!(
                id = spec.id,
                shortcut = key_str,
                "invalid custom shortcut; falling back to default"
            );
            let fallback = spec.default_key();
            if !fallback.is_empty()
                && let Ok(binding) =
                    KeyBinding::load(fallback, spec.action(), None, false, None, cx)
            {
                bindings.push(binding);
            }
        }
    }
    cx.bind_keys(bindings);

    #[cfg(target_os = "macos")]
    crate::macos_menu::rebuild(cx);
    cx.refresh_windows();
}

fn fixed_bindings() -> Vec<KeyBinding> {
    let select_all_key = if cfg!(target_os = "macos") {
        "cmd-a"
    } else {
        "ctrl-a"
    };
    #[cfg_attr(not(target_os = "macos"), allow(unused_mut))]
    let mut bindings = vec![KeyBinding::new(
        select_all_key,
        gpui_kit::component::input::SelectAll,
        Some(crate::ui::body_view::LINES_KEY_CONTEXT),
    )];
    #[cfg(target_os = "macos")]
    {
        bindings.push(KeyBinding::new("cmd-q", Quit, None));
        bindings.push(KeyBinding::new("cmd-h", Hide, None));
        bindings.push(KeyBinding::new("cmd-alt-h", HideOthers, None));
        bindings.push(KeyBinding::new("cmd-m", Minimize, None));
        bindings.push(KeyBinding::new("ctrl-cmd-f", ToggleFullScreen, None));
    }
    bindings
}

/// Returns the active keystroke string for `spec`, or `None` when explicitly unbound (`""`).
pub fn effective_binding<'a>(
    spec: &ShortcutSpec,
    overrides: &'a BTreeMap<String, String>,
) -> Option<&'a str> {
    match overrides.get(spec.id).map(String::as_str) {
        Some("") => None,
        Some(custom) if is_valid_single_stroke(custom) => Some(custom),
        Some(_) => {
            let default = spec.default_key();
            (!default.is_empty()).then_some(default)
        }
        None => {
            let default = spec.default_key();
            (!default.is_empty()).then_some(default)
        }
    }
}

pub fn keystroke_for_spec(
    spec: &ShortcutSpec,
    overrides: &BTreeMap<String, String>,
) -> Option<Keystroke> {
    let raw = effective_binding(spec, overrides)?;
    parse_keystroke(raw).ok()
}

pub fn display_for_id(id: &str, cx: &App) -> Option<SharedString> {
    let spec = find_spec(id)?;
    let ks = keystroke_for_spec(spec, &settings::current(cx).shortcuts)?;
    Some(Kbd::format(&ks).into())
}

pub fn is_customized(spec: &ShortcutSpec, overrides: &BTreeMap<String, String>) -> bool {
    let Some(override_val) = overrides.get(spec.id) else {
        return false;
    };
    let default = spec.default_key();
    if override_val.is_empty() {
        return !default.is_empty();
    }
    match (parse_keystroke(override_val), parse_keystroke(default)) {
        (Ok(a), Ok(b)) => !same_key(&a, &b),
        _ => true,
    }
}

pub fn same_as_default(spec: &ShortcutSpec, normalized_key: &str) -> bool {
    let default = spec.default_key();
    if default.is_empty() {
        return normalized_key.is_empty();
    }
    match (parse_keystroke(normalized_key), parse_keystroke(default)) {
        (Ok(a), Ok(b)) => same_key(&a, &b),
        _ => normalized_key == default,
    }
}

pub fn normalize_recorded_keystroke(ks: &Keystroke) -> Result<String, ShortcutValidationError> {
    if ks.is_modifier_key() || ks.key.is_empty() {
        return Err(ShortcutValidationError::NeedsModifier);
    }
    let key = ks.key.to_ascii_lowercase();
    let has_non_shift_modifier = ks.modifiers.control || ks.modifiers.alt || ks.modifiers.platform;
    if !has_non_shift_modifier && !is_function_key(&key) {
        return Err(ShortcutValidationError::NeedsModifier);
    }

    let canonical = Keystroke {
        modifiers: ks.modifiers,
        key,
        key_char: None,
    };
    let formatted = canonical.unparse(host_os());
    if !is_valid_single_stroke(&formatted) {
        return Err(ShortcutValidationError::NeedsModifier);
    }
    if is_reserved_shortcut(&canonical) {
        return Err(ShortcutValidationError::Reserved);
    }
    Ok(formatted)
}

pub fn find_conflict(
    target_id: &str,
    normalized_key: &str,
    overrides: &BTreeMap<String, String>,
) -> Option<&'static ShortcutSpec> {
    let target_ks = parse_keystroke(normalized_key).ok()?;
    SHORTCUTS.iter().find(|spec| {
        spec.id != target_id
            && keystroke_for_spec(spec, overrides)
                .is_some_and(|existing| same_key(&existing, &target_ks))
    })
}

fn same_key(a: &Keystroke, b: &Keystroke) -> bool {
    a.modifiers == b.modifiers && a.key.eq_ignore_ascii_case(&b.key)
}

fn parse_keystroke(raw: &str) -> Result<Keystroke, gpui_kit::InvalidKeystrokeError> {
    Keystroke::parse_with_os(raw, host_os())
}

fn is_valid_single_stroke(raw: &str) -> bool {
    let trimmed = raw.trim();
    !trimmed.is_empty()
        && trimmed.split_whitespace().count() == 1
        && parse_keystroke(trimmed).is_ok()
}

fn is_function_key(key: &str) -> bool {
    key.strip_prefix('f')
        .and_then(|rest| rest.parse::<u8>().ok())
        .is_some_and(|n| (1..=24).contains(&n))
}

fn host_os() -> OperatingSystem {
    if cfg!(target_os = "macos") {
        OperatingSystem::Mac
    } else if cfg!(target_os = "windows") {
        OperatingSystem::Windows
    } else {
        OperatingSystem::Linux
    }
}

fn is_reserved_shortcut(ks: &Keystroke) -> bool {
    let reserved: &[&str] = if cfg!(target_os = "macos") {
        &[
            "cmd-c",
            "cmd-v",
            "cmd-x",
            "cmd-a",
            "cmd-z",
            "cmd-shift-z",
            "cmd-q",
            "cmd-h",
            "cmd-alt-h",
            "cmd-m",
            "ctrl-cmd-f",
        ]
    } else {
        &[
            "ctrl-c",
            "ctrl-v",
            "ctrl-x",
            "ctrl-a",
            "ctrl-z",
            "ctrl-shift-z",
        ]
    };
    reserved
        .iter()
        .filter_map(|raw| Keystroke::parse(raw).ok())
        .any(|res| same_key(&res, ks))
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::{Modifiers, TestAppContext};

    fn stroke(modifiers: Modifiers, key: &str) -> Keystroke {
        Keystroke {
            modifiers,
            key: key.to_string(),
            key_char: Some(key.to_string()),
        }
    }

    #[test]
    fn normalize_rejects_plain_keys_and_reserved_combos() {
        assert_eq!(
            normalize_recorded_keystroke(&stroke(Modifiers::none(), "a")),
            Err(ShortcutValidationError::NeedsModifier)
        );
        assert_eq!(
            normalize_recorded_keystroke(&stroke(
                Modifiers {
                    shift: true,
                    ..Default::default()
                },
                "a"
            )),
            Err(ShortcutValidationError::NeedsModifier)
        );
        assert_eq!(
            normalize_recorded_keystroke(&stroke(Modifiers::none(), "platform")),
            Err(ShortcutValidationError::NeedsModifier)
        );

        let reserved_copy = if cfg!(target_os = "macos") {
            stroke(Modifiers::command(), "c")
        } else {
            stroke(Modifiers::control(), "c")
        };
        assert_eq!(
            normalize_recorded_keystroke(&reserved_copy),
            Err(ShortcutValidationError::Reserved)
        );

        assert_eq!(
            normalize_recorded_keystroke(&stroke(Modifiers::none(), "f5")).as_deref(),
            Ok("f5")
        );
        let valid = normalize_recorded_keystroke(&stroke(
            Modifiers {
                alt: true,
                shift: true,
                ..Default::default()
            },
            "W",
        ))
        .unwrap();
        assert_eq!(valid, "alt-shift-w");
    }

    #[test]
    fn find_conflict_detects_defaults_and_overrides_ignoring_self_and_unbound() {
        let mut overrides = BTreeMap::new();
        let conflict_target = if cfg!(target_os = "macos") {
            "cmd-t"
        } else {
            "ctrl-t"
        };
        let conflict = find_conflict("close_tab", conflict_target, &overrides).unwrap();
        assert_eq!(conflict.id, "new_tab");

        // Self-binding does not conflict with itself.
        assert!(find_conflict("new_tab", conflict_target, &overrides).is_none());

        // Unbinding `new_tab` frees its shortcut.
        overrides.insert("new_tab".into(), String::new());
        assert!(find_conflict("close_tab", conflict_target, &overrides).is_none());
    }

    #[gpui_kit::test]
    fn apply_updates_live_keymap_and_preserves_base_bindings(cx: &mut TestAppContext) {
        let _locale = crate::i18n::locale_test_lock();
        let previous = rust_i18n::locale().to_string();

        cx.update(|cx| {
            crate::i18n::init();
            gpui_kit::init(cx);
            init(cx);
            settings::install(cx, None);
        });

        let tab_action = gpui_kit::component::input::Copy;
        let close_tab = CloseTab;
        let toggle_sidebar = ToggleSidebar;

        let new_binding = if cfg!(target_os = "macos") {
            "alt-cmd-w"
        } else {
            "ctrl-alt-w"
        };

        cx.update(|cx| {
            settings::update(cx, |s| {
                s.shortcuts.insert("close_tab".into(), new_binding.into());
                s.shortcuts.insert("toggle_sidebar".into(), String::new());
            });
        });

        cx.read(|cx| {
            let keymap = cx.key_bindings();
            let keymap = keymap.borrow();
            assert!(
                keymap.bindings_for_action(&tab_action).next().is_some(),
                "gpui-kit base bindings must be preserved"
            );
            let close_bindings: Vec<_> = keymap.bindings_for_action(&close_tab).collect();
            assert_eq!(close_bindings.len(), 1);
            assert_eq!(
                close_bindings[0].keystrokes()[0].unparse(host_os()),
                new_binding
            );
            assert!(
                keymap.bindings_for_action(&toggle_sidebar).next().is_none(),
                "explicitly unbound shortcut must be removed from keymap"
            );
        });

        cx.update(settings::reset);
        rust_i18n::set_locale(&previous);
    }
}
