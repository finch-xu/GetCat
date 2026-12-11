//! UI localization: resolves user language preferences to `rust-i18n` locales and applies
//! runtime switches across GPUI windows and entities.
//!
//! - App strings live in per-locale `_version: 1` files under `crates/getcat-app/locales/`
//!   (`en.yml`, `zh-CN.yml`, `zh-TW.yml`, `ja.yml`, `fr.yml`, `de.yml`, `es.yml`);
//!   `rust_i18n::i18n!` is registered in `main.rs` with `fallback = "en"`.
//! - `rust_i18n::set_locale` is process-wide across crates, so `gpui-component` built-in strings
//!   follow automatically. Upstream `gpui-component` already ships `en` / `zh-CN` / `zh-TW` /
//!   `ja`, while missing French (`fr`), German (`de`), and Spanish (`es`) strings are supplied via
//!   `locales/gpui_component.yml` and registered once in [`init`] through
//!   `rust_i18n::extend!(gpui_component)`.
//! - Render-time lookups (`tr!`) update automatically via `refresh_windows`; strings cached inside
//!   entities (such as `InputState` placeholders) refresh through `cx.observe_global_in::<Locale>`.

use std::sync::Once;

use getcat_core::model::LanguagePref;
use gpui_kit::base::LayoutDirection;
use gpui_kit::{App, Global};

/// 英文（也是兜底语言）。
pub const EN: &str = "en";
/// 简体中文。
pub const ZH_CN: &str = "zh-CN";
/// 繁体中文（台湾用语）；香港、澳门的系统语言也落到这里。
pub const ZH_TW: &str = "zh-TW";
/// 日文。
pub const JA: &str = "ja";
/// 法文。
pub const FR: &str = "fr";
/// German.
pub const DE: &str = "de";
/// Spanish.
pub const ES: &str = "es";

/// All UI locales supported by GetCat.
#[cfg_attr(not(test), allow(dead_code))]
pub const SUPPORTED_LOCALES: &[&str] = &[EN, ZH_CN, ZH_TW, JA, FR, DE, ES];

/// 当前生效的 locale；`set_global` 后所有 `observe_global::<Locale>` 的实体会被通知。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Locale(pub &'static str);

impl Global for Locale {}

/// 把偏好解析成 locale。`system` 是系统首选语言列表（按优先级排列）。
///
/// 跟随系统时按顺序找第一个能支持的：`zh*` → 简体或繁体中文（见 [`chinese_variant`]），
/// `ja*` → 日文，`fr*` → 法文，`de*` → 德文，`es*` → 西班牙文，`en*` → 英文；一个都不匹配用英文。
pub fn resolve<I, S>(pref: LanguagePref, system: I) -> &'static str
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    match pref {
        LanguagePref::English => EN,
        LanguagePref::Chinese => ZH_CN,
        LanguagePref::TraditionalChinese => ZH_TW,
        LanguagePref::Japanese => JA,
        LanguagePref::French => FR,
        LanguagePref::German => DE,
        LanguagePref::Spanish => ES,
        LanguagePref::System => system
            .into_iter()
            .find_map(|tag| supported(tag.as_ref()))
            .unwrap_or(EN),
    }
}

/// 一个 BCP 47 标签能否映射到我们支持的语言。
fn supported(tag: &str) -> Option<&'static str> {
    let lang = tag
        .split(['-', '_', '.', '@'])
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    match lang.as_str() {
        "zh" => Some(chinese_variant(tag)),
        "ja" => Some(JA),
        "fr" => Some(FR),
        "de" => Some(DE),
        "es" => Some(ES),
        "en" => Some(EN),
        _ => None,
    }
}

/// 一个 `zh*` 系统语言标签该用简体还是繁体。
///
/// 标签的形态五花八门：macOS 给 `zh-Hant-TW` / `zh-Hans-CN`，Linux 的 LANG 是 `zh_TW.UTF-8`，
/// Windows 可能只给 `zh-HK`，也可能只有一个光秃秃的 `zh`。script 子标签（`Hans` / `Hant`）
/// 比地区更可靠——`zh-Hant-CN`（在大陆用繁体）与 `zh-Hans-HK` 都是真实存在的组合。
fn chinese_variant(tag: &str) -> &'static str {
    // `.` 之后是 Linux 的编码（`UTF-8` / `Big5-HKSCS`），`@` 之后是修饰符，都不参与判断
    let subtags: Vec<String> = tag
        .split(['.', '@'])
        .next()
        .unwrap_or("")
        .split(['-', '_'])
        .skip(1)
        .map(str::to_ascii_lowercase)
        .collect();
    // script 优先：显式写了 Hans / Hant 就以它为准，不看地区
    if subtags.iter().any(|s| s == "hant") {
        return ZH_TW;
    }
    if subtags.iter().any(|s| s == "hans") {
        return ZH_CN;
    }
    // 没有 script 时按地区推断：台港澳惯用繁体，其余（含光秃秃的 `zh`）按简体
    if subtags
        .iter()
        .any(|s| matches!(s.as_str(), "tw" | "hk" | "mo"))
    {
        ZH_TW
    } else {
        ZH_CN
    }
}

/// 当前生效的界面 locale；[`Locale`] 全局未安装（测试）时按英文处理。
pub fn current(cx: &App) -> &'static str {
    cx.try_global::<Locale>().map(|l| l.0).unwrap_or(EN)
}

/// Builds a localized documentation URL on `getcat.io` for the given `rust-i18n` locale code.
///
/// An empty `slug` resolves to the docs index (`/docs` or `/<lang>/docs`), while non-empty
/// slugs append `/docs/<slug>` (preserving optional `#anchor` suffixes).
pub fn docs_url_for_locale(locale: &str, slug: &str) -> String {
    let prefix = match locale {
        ZH_CN => "/zh/",
        ZH_TW => "/zh-TW/",
        JA => "/ja/",
        FR => "/fr/",
        DE => "/de/",
        ES => "/es/",
        _ => "/",
    };
    let clean = slug.trim_start_matches('/');
    if clean.is_empty() {
        format!("{}{}docs", crate::brand::WEBSITE_URL, prefix)
    } else {
        format!("{}{}docs/{}", crate::brand::WEBSITE_URL, prefix, clean)
    }
}

/// Returns the localized documentation URL for the active UI locale.
pub fn docs_url(slug: &str, cx: &App) -> String {
    docs_url_for_locale(current(cx), slug)
}

/// 系统首选语言列表（macOS 读「语言与地区」的顺序；Linux 读 LANG / LC_ALL）。
///
/// 测试里返回空列表：`settings::install` 会按它解析语言，测试断言不能依赖宿主机的系统语言
/// （rust-i18n 的 locale 是进程级全局，测试线程之间会互相影响）。
pub fn system_locales() -> Vec<String> {
    if cfg!(test) {
        return Vec::new();
    }
    sys_locale::get_locales().collect()
}

/// Registers GetCat's `gpui_component` locale overrides (such as French built-in component
/// strings) once per process. Must be called before `gpui_kit::init(cx)`.
pub fn init() {
    static EXTENDED: Once = Once::new();
    EXTENDED.call_once(|| {
        use gpui_kit::component as gpui_component;
        rust_i18n::extend!(gpui_component);
    });
}

/// Applies the resolved language preference, syncs `gpui_base`'s global `LayoutDirection`, and
/// refreshes all windows when the active locale changes.
pub fn apply(pref: LanguagePref, cx: &mut App) {
    let code = resolve(pref, system_locales());
    let unchanged = cx.try_global::<Locale>().is_some_and(|l| l.0 == code);
    if unchanged {
        return;
    }
    if &*rust_i18n::locale() != code {
        rust_i18n::set_locale(code);
    }
    // Keep component layout direction aligned with GetCat's active UI locale rather than the
    // host OS locale initialized by `gpui_base::init` (e.g. an RTL OS falling back to English).
    LayoutDirection::from_locale(code).set_global(cx);
    cx.set_global(Locale(code));
    cx.refresh_windows();
}

/// 测试用：rust-i18n 的 locale 是进程级全局，测试线程并行会互相影响。
/// 凡是断言翻译文本、或会切换语言（`settings::install` / `update`）的测试都先拿这把锁。
#[cfg(test)]
pub(crate) fn locale_test_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Converts `rust_i18n::t!`'s `Cow<'static, str>` into a [`gpui_kit::SharedString`] without
/// heap allocation on static (non-interpolated) translations.
#[inline]
pub(crate) fn into_shared(s: std::borrow::Cow<'static, str>) -> gpui_kit::SharedString {
    match s {
        std::borrow::Cow::Borrowed(s) => gpui_kit::SharedString::new_static(s),
        std::borrow::Cow::Owned(s) => gpui_kit::SharedString::from(s),
    }
}

/// `t!` 的 [`gpui_kit::SharedString`] 版本：绝大多数 gpui-component 的 API 都接受它。
macro_rules! tr {
    ($($args:tt)*) => {
        $crate::i18n::into_shared(::rust_i18n::t!($($args)*))
    };
}
pub(crate) use tr;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_preferences_ignore_the_system() {
        assert_eq!(resolve(LanguagePref::English, ["zh-Hans-CN"]), EN);
        assert_eq!(resolve(LanguagePref::Chinese, ["en-US"]), ZH_CN);
        assert_eq!(resolve(LanguagePref::TraditionalChinese, ["zh-CN"]), ZH_TW);
        assert_eq!(resolve(LanguagePref::Japanese, ["zh-CN"]), JA);
        assert_eq!(resolve(LanguagePref::French, ["ja-JP"]), FR);
        assert_eq!(resolve(LanguagePref::German, ["en-US"]), DE);
        assert_eq!(resolve(LanguagePref::Spanish, ["fr-FR"]), ES);
    }

    #[test]
    fn system_picks_the_first_supported_language_in_order() {
        assert_eq!(
            resolve(LanguagePref::System, ["ko-KR", "zh-Hans-CN", "en-US"]),
            ZH_CN
        );
        assert_eq!(
            resolve(LanguagePref::System, ["ko-KR", "zh-Hant-TW", "en-US"]),
            ZH_TW
        );
        assert_eq!(resolve(LanguagePref::System, ["en-GB", "zh-CN"]), EN);
        assert_eq!(resolve(LanguagePref::System, ["ja-JP", "zh-CN"]), JA);
        assert_eq!(
            resolve(LanguagePref::System, ["ko-KR", "fr-CA", "en-US"]),
            FR
        );
        assert_eq!(
            resolve(LanguagePref::System, ["ko-KR", "de-AT", "en-US"]),
            DE
        );
        assert_eq!(
            resolve(LanguagePref::System, ["ko-KR", "es-419", "en-US"]),
            ES
        );
    }

    #[test]
    fn japanese_system_tags_map_to_ja() {
        for tag in ["ja", "ja-JP", "ja_JP.UTF-8", "ja-Jpan-JP"] {
            assert_eq!(resolve(LanguagePref::System, [tag]), JA, "{tag}");
        }
    }

    #[test]
    fn french_system_tags_map_to_fr() {
        for tag in [
            "fr",
            "fr-FR",
            "fr-CA",
            "fr-BE",
            "fr-CH",
            "fr_FR.UTF-8",
            "fr_FR@euro",
        ] {
            assert_eq!(resolve(LanguagePref::System, [tag]), FR, "{tag}");
        }
    }

    #[test]
    fn simplified_chinese_system_tags_map_to_zh_cn() {
        for tag in [
            "zh",
            "zh-CN",
            "zh-Hans",
            "zh-Hans-CN",
            "zh-SG",
            "zh-Hans-HK",
            "zh_CN.UTF-8",
            "zh_SG.GB2312",
        ] {
            assert_eq!(resolve(LanguagePref::System, [tag]), ZH_CN, "{tag}");
        }
    }

    #[test]
    fn traditional_chinese_system_tags_map_to_zh_tw() {
        for tag in [
            "zh-TW",
            "zh-HK",
            "zh-MO",
            "zh-Hant",
            "zh-Hant-TW",
            "zh-Hant-HK",
            "zh-Hant-CN",
            "zh_TW.UTF-8",
            "zh_HK.Big5-HKSCS",
            "ZH-hant-tw",
        ] {
            assert_eq!(resolve(LanguagePref::System, [tag]), ZH_TW, "{tag}");
        }
    }

    #[test]
    fn german_system_tags_map_to_de() {
        for tag in ["de", "de-DE", "de-AT", "de-CH", "de_DE.UTF-8", "de_DE@euro"] {
            assert_eq!(resolve(LanguagePref::System, [tag]), DE, "{tag}");
        }
    }

    #[test]
    fn spanish_system_tags_map_to_es() {
        for tag in [
            "es",
            "es-ES",
            "es-MX",
            "es-419",
            "es-AR",
            "es_ES.UTF-8",
            "es_ES@euro",
        ] {
            assert_eq!(resolve(LanguagePref::System, [tag]), ES, "{tag}");
        }
    }

    #[test]
    fn unsupported_or_empty_system_list_falls_back_to_english() {
        assert_eq!(resolve(LanguagePref::System, ["ko-KR", "pt-BR"]), EN);
        assert_eq!(resolve(LanguagePref::System, Vec::<String>::new()), EN);
    }

    #[test]
    fn gpui_component_french_overrides_are_registered_and_idempotent() {
        init();
        // Second call must be a no-op instead of panicking on OnceLock::set.
        init();
        assert_eq!(
            gpui_kit::component::_rust_i18n_translate(FR, "Dialog.cancel").as_ref(),
            "Annuler"
        );
        assert_eq!(
            gpui_kit::component::_rust_i18n_translate(FR, "Input.Copy").as_ref(),
            "Copier"
        );
        assert_eq!(
            gpui_kit::component::_rust_i18n_translate(FR, "Select.placeholder").as_ref(),
            "Sélectionner"
        );
        assert_eq!(
            gpui_kit::component::_rust_i18n_translate(FR, "Dock.Close").as_ref(),
            "Fermer"
        );
        assert_eq!(
            gpui_kit::component::_rust_i18n_translate(DE, "Dialog.cancel").as_ref(),
            "Abbrechen"
        );
        assert_eq!(
            gpui_kit::component::_rust_i18n_translate(DE, "Input.Copy").as_ref(),
            "Kopieren"
        );
        assert_eq!(
            gpui_kit::component::_rust_i18n_translate(ES, "Dialog.cancel").as_ref(),
            "Cancelar"
        );
        assert_eq!(
            gpui_kit::component::_rust_i18n_translate(ES, "Input.Copy").as_ref(),
            "Copiar"
        );
        // Existing upstream translations remain intact via deep-merge fallback.
        assert_eq!(
            gpui_kit::component::_rust_i18n_translate(EN, "Dialog.cancel").as_ref(),
            "Cancel"
        );
        assert_eq!(
            gpui_kit::component::_rust_i18n_translate(JA, "Dialog.cancel").as_ref(),
            "キャンセル"
        );
        assert_eq!(
            gpui_kit::component::_rust_i18n_translate(ZH_CN, "Dialog.cancel").as_ref(),
            "取消"
        );
    }

    #[test]
    fn docs_urls_match_website_language_paths() {
        assert_eq!(docs_url_for_locale(EN, ""), "https://getcat.io/docs");
        assert_eq!(
            docs_url_for_locale(ZH_CN, "encryption"),
            "https://getcat.io/zh/docs/encryption"
        );
        assert_eq!(
            docs_url_for_locale(ZH_TW, "/sync"),
            "https://getcat.io/zh-TW/docs/sync"
        );
        assert_eq!(
            docs_url_for_locale(JA, "encryption#post-quantum"),
            "https://getcat.io/ja/docs/encryption#post-quantum"
        );
        assert_eq!(
            docs_url_for_locale(FR, "workspaces"),
            "https://getcat.io/fr/docs/workspaces"
        );
        assert_eq!(
            docs_url_for_locale(DE, "encryption"),
            "https://getcat.io/de/docs/encryption"
        );
        assert_eq!(
            docs_url_for_locale(ES, "sync"),
            "https://getcat.io/es/docs/sync"
        );
    }

    fn locales_dir() -> std::path::PathBuf {
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("locales")
    }

    fn flatten_v1_yaml(
        value: &serde_yaml_ng::Value,
        prefix: &str,
        out: &mut std::collections::BTreeMap<String, String>,
    ) {
        let map = value
            .as_mapping()
            .unwrap_or_else(|| panic!("expected YAML mapping at `{prefix}`"));
        for (k, v) in map {
            let key_str = k
                .as_str()
                .unwrap_or_else(|| panic!("non-string YAML key under `{prefix}`: {k:?}"));
            if prefix.is_empty() && key_str == "_version" {
                continue;
            }
            let full_key = if prefix.is_empty() {
                key_str.to_string()
            } else {
                format!("{prefix}.{key_str}")
            };
            if v.is_mapping() {
                flatten_v1_yaml(v, &full_key, out);
            } else {
                let text = v
                    .as_str()
                    .unwrap_or_else(|| panic!("expected string value for `{full_key}`, got {v:?}"));
                out.insert(full_key, text.to_string());
            }
        }
    }

    fn flatten_v2_yaml_for_locales(
        value: &serde_yaml_ng::Value,
        prefix: &str,
        expected_locales: &[&str],
        out: &mut std::collections::BTreeMap<String, std::collections::BTreeMap<String, String>>,
    ) {
        let map = value
            .as_mapping()
            .unwrap_or_else(|| panic!("expected YAML mapping at `{prefix}`"));
        let is_leaf_translations = map.keys().any(|k| {
            k.as_str()
                .is_some_and(|s| expected_locales.contains(&s) || s == "en")
        });
        if is_leaf_translations {
            for &locale in expected_locales {
                let text = map
                    .get(serde_yaml_ng::Value::String(locale.to_string()))
                    .and_then(|v| v.as_str())
                    .unwrap_or_else(|| panic!("missing `{locale}` string at `{prefix}`"));
                out.entry(locale.to_string())
                    .or_default()
                    .insert(prefix.to_string(), text.to_string());
            }
            return;
        }
        for (k, v) in map {
            let key_str = k
                .as_str()
                .unwrap_or_else(|| panic!("non-string YAML key under `{prefix}`: {k:?}"));
            if prefix.is_empty() && key_str == "_version" {
                continue;
            }
            let full_key = if prefix.is_empty() {
                key_str.to_string()
            } else {
                format!("{prefix}.{key_str}")
            };
            flatten_v2_yaml_for_locales(v, &full_key, expected_locales, out);
        }
    }

    fn extract_placeholders(text: &str) -> std::collections::BTreeSet<String> {
        let mut placeholders = std::collections::BTreeSet::new();
        let mut rest = text;
        while let Some(start) = rest.find("%{") {
            let after_open = &rest[start + 2..];
            if let Some(end) = after_open.find('}') {
                placeholders.insert(after_open[..end].to_string());
                rest = &after_open[end + 1..];
            } else {
                panic!("unclosed placeholder in translation: {text:?}");
            }
        }
        placeholders
    }

    #[test]
    fn all_locale_files_match_english_keys_and_placeholders() {
        let dir = locales_dir();
        let en_raw = std::fs::read_to_string(dir.join("en.yml")).unwrap();
        let en_doc: serde_yaml_ng::Value = serde_yaml_ng::from_str(&en_raw).unwrap();
        assert_eq!(en_doc.get("_version").and_then(|v| v.as_u64()), Some(1));
        let mut en_map = std::collections::BTreeMap::new();
        flatten_v1_yaml(&en_doc, "", &mut en_map);
        assert!(!en_map.is_empty(), "en.yml should not be empty");

        let en_keys: std::collections::BTreeSet<&String> = en_map.keys().collect();

        for &locale in SUPPORTED_LOCALES {
            let path = dir.join(format!("{locale}.yml"));
            let raw = std::fs::read_to_string(&path)
                .unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()));
            let doc: serde_yaml_ng::Value = serde_yaml_ng::from_str(&raw)
                .unwrap_or_else(|e| panic!("failed to parse {}: {e}", path.display()));
            assert_eq!(
                doc.get("_version").and_then(|v| v.as_u64()),
                Some(1),
                "{locale}.yml must use _version: 1"
            );

            let mut map = std::collections::BTreeMap::new();
            flatten_v1_yaml(&doc, "", &mut map);
            let keys: std::collections::BTreeSet<&String> = map.keys().collect();

            let missing: Vec<_> = en_keys.difference(&keys).copied().collect();
            let extra: Vec<_> = keys.difference(&en_keys).copied().collect();
            assert!(
                missing.is_empty() && extra.is_empty(),
                "key mismatch in {locale}.yml — missing: {missing:?}, extra: {extra:?}"
            );

            for (key, en_val) in &en_map {
                let val = &map[key];
                assert!(
                    !val.trim().is_empty(),
                    "empty translation for `{key}` in `{locale}`"
                );
                let expected_ph = extract_placeholders(en_val);
                let actual_ph = extract_placeholders(val);
                assert_eq!(
                    actual_ph, expected_ph,
                    "placeholder mismatch for `{key}` in `{locale}`: expected {expected_ph:?}, got {actual_ph:?}"
                );
                let compiled = crate::_rust_i18n_translate(locale, key);
                assert_eq!(
                    compiled.as_ref(),
                    val.as_str(),
                    "compiled rust_i18n value mismatch for `{key}` in `{locale}`"
                );
            }
        }
    }

    #[test]
    fn available_locales_match_supported_locales() {
        let mut actual: Vec<String> = rust_i18n::available_locales!()
            .into_iter()
            .map(|s| s.to_string())
            .collect();
        actual.sort();
        let mut expected: Vec<String> =
            SUPPORTED_LOCALES.iter().map(|s| (*s).to_string()).collect();
        expected.sort();
        assert_eq!(actual, expected);
    }

    #[test]
    fn gpui_component_overrides_cover_all_non_upstream_locales() {
        let path = locales_dir().join("gpui_component.yml");
        let raw = std::fs::read_to_string(&path).unwrap();
        let doc: serde_yaml_ng::Value = serde_yaml_ng::from_str(&raw).unwrap();
        assert_eq!(doc.get("_version").and_then(|v| v.as_u64()), Some(2));
        let root = doc
            .get("gpui_component")
            .expect("gpui_component.yml must have top-level `gpui_component` key");

        let override_locales = [FR, DE, ES];
        let mut per_locale = std::collections::BTreeMap::new();
        flatten_v2_yaml_for_locales(root, "", &override_locales, &mut per_locale);

        init();
        let base_keys: std::collections::BTreeSet<&String> = per_locale[FR].keys().collect();
        assert!(!base_keys.is_empty());

        for &locale in &override_locales {
            let map = &per_locale[locale];
            let keys: std::collections::BTreeSet<&String> = map.keys().collect();
            assert_eq!(
                keys, base_keys,
                "key mismatch for `{locale}` in gpui_component.yml"
            );
            for (key, val) in map {
                assert!(
                    !val.trim().is_empty(),
                    "empty gpui_component override for `{key}` in `{locale}`"
                );
                assert_eq!(
                    extract_placeholders(val),
                    extract_placeholders(&per_locale[FR][key]),
                    "placeholder mismatch for `{key}` in `{locale}`"
                );
                assert_eq!(
                    gpui_kit::component::_rust_i18n_translate(locale, key).as_ref(),
                    val.as_str(),
                    "registered gpui_component translation mismatch for `{key}` in `{locale}`"
                );
            }
        }
    }
}
