//! 应用资源：GetCat 自己的 logo 与补充图标叠在 gpui-component 的图标集之上。
//!
//! gpui 的 `img()` / `svg()` 都经由全局 `AssetSource` 取字节；gpui-component-assets
//! 只嵌入了它自带的那份 `icons/**`，应用私有资源需要自己的来源。这里不引入 rust-embed，
//! 只用 `include_bytes!` 逐个嵌入，其余路径原样交给上游。

use std::borrow::Cow;

use gpui_kit::assets::{Assets, icon_assets};
use gpui_kit::{App, AssetSource, Result, SharedString};

/// Logo 的资源路径（浅色版，`img(LOGO_PATH)`）。位图走 `img()`：整张栅格化、保留原色；
/// `svg()` 是单色蒙版，只会被 `text_color` 染成一种颜色，多色 logo 用不了——
/// 所以跟随主题靠换整张位图，界面里一律经 [`logo_path`] / [`logo_mini_path`] 取。
///
/// 浅 / 深两套 PNG 都由 `scripts/gen-logo.py` 从 `assets/logo/getcat-art.svg` 合成，改 logo 要重跑脚本。
pub const LOGO_PATH: &str = "logo/getcat.png";
/// 深色版 logo（夜蓝底板）：只给深色主题用，系统图标与 README 都是浅色版。
pub const LOGO_DARK_PATH: &str = "logo/getcat-dark.png";

/// 小尺寸 logo（128 px 见方，简化版原画 `getcat-art-mini.svg`）：图标栏里只显示 26 px，
/// 完整版的脸和条纹在这个尺寸下糊成一团，换成加粗过的简化版。
pub const LOGO_MINI_PATH: &str = "logo/getcat-mini.png";
/// 深色版的小尺寸 logo。
pub const LOGO_MINI_DARK_PATH: &str = "logo/getcat-mini-dark.png";

/// 当前主题该用的 logo（512 px 版）。
pub fn logo_path(dark: bool) -> &'static str {
    if dark { LOGO_DARK_PATH } else { LOGO_PATH }
}

/// 当前主题该用的小尺寸 logo。
pub fn logo_mini_path(dark: bool) -> &'static str {
    if dark {
        LOGO_MINI_DARK_PATH
    } else {
        LOGO_MINI_PATH
    }
}

/// 浅色 logo 的原始 PNG 字节（512 px 见方）。除了作为 [`LOGO_PATH`] 资源，Linux 上还直接用它：
/// 解码后作 X11 的窗口图标，原样写进 hicolor 主题目录给 .desktop 用（系统图标不随 app 主题变）。
pub const LOGO_PNG: &[u8] = include_bytes!("../assets/logo/getcat.png");

/// 「自动换行」切换按钮的图标。
pub const ICON_WRAP_TEXT: &str = "icons/wrap-text.svg";
/// 「导入 cURL」的图标。
pub const ICON_FILE_INPUT: &str = "icons/file-input.svg";
/// 标签栏「多行展示」切换按钮的图标。
pub const ICON_ROWS_3: &str = "icons/rows-3.svg";
/// 变量表「标记为敏感值」按钮：未锁（可标记）状态。
pub const ICON_LOCK_OPEN: &str = "icons/lock-open.svg";
/// 变量表「标记为敏感值」按钮：已锁（已掩码）状态。
pub const ICON_LOCK: &str = "icons/lock.svg";
/// 标题栏工具按钮「变量」的图标（`{}` 呼应 `{{var}}` 占位符）。
pub const ICON_BRACES: &str = "icons/braces.svg";
/// 侧栏「历史记录」图标。
pub const ICON_HISTORY: &str = "icons/history.svg";
/// 右侧工具栏「Cookies」抽屉的图标。
pub const ICON_COOKIE: &str = "icons/cookie.svg";
/// 右侧工具栏「导入集合」抽屉的图标。
pub const ICON_FOLDER_INPUT: &str = "icons/folder-input.svg";
/// 左侧图标栏底部「MCP 服务（AI Agent 接入）」抽屉的图标。
pub const ICON_MCP: &str = "icons/mcp.svg";
/// 右侧工具栏「模型对比」抽屉的图标（并排的列）。
pub const ICON_COLUMNS: &str = "icons/columns-3.svg";

/// 应用自带的资源表。上游 `gpui-component-assets` 没有的图标补在这里——
/// 都取自 Lucide（ISC），与上游图标集同源，风格与 24px 网格自然一致。
///
/// 补图标而不是拿现成的凑：`wrap-text` / `file-input` / `rows-3` / `lock` / `lock-open` / `braces`
/// 各自都是一眼能认出语义的标准图形，用意思相近的替代只会让按钮更难懂。
const ASSETS: &[(&str, &[u8])] = &[
    (LOGO_PATH, LOGO_PNG),
    (
        LOGO_DARK_PATH,
        include_bytes!("../assets/logo/getcat-dark.png"),
    ),
    (
        LOGO_MINI_PATH,
        include_bytes!("../assets/logo/getcat-mini.png"),
    ),
    (
        LOGO_MINI_DARK_PATH,
        include_bytes!("../assets/logo/getcat-mini-dark.png"),
    ),
    (
        ICON_WRAP_TEXT,
        include_bytes!("../assets/icons/wrap-text.svg"),
    ),
    (
        ICON_FILE_INPUT,
        include_bytes!("../assets/icons/file-input.svg"),
    ),
    (ICON_ROWS_3, include_bytes!("../assets/icons/rows-3.svg")),
    (
        ICON_LOCK_OPEN,
        include_bytes!("../assets/icons/lock-open.svg"),
    ),
    (ICON_LOCK, include_bytes!("../assets/icons/lock.svg")),
    (ICON_BRACES, include_bytes!("../assets/icons/braces.svg")),
    (ICON_HISTORY, include_bytes!("../assets/icons/history.svg")),
    (ICON_COOKIE, include_bytes!("../assets/icons/cookie.svg")),
    (ICON_MCP, include_bytes!("../assets/icons/mcp.svg")),
    (
        ICON_COLUMNS,
        include_bytes!("../assets/icons/columns-3.svg"),
    ),
    (
        ICON_FOLDER_INPUT,
        include_bytes!("../assets/icons/folder-input.svg"),
    ),
];

// `gpui_kit::assets::IconName` exposes the full Lucide catalog, while the default
// `Assets` source embeds only the component subset. Embed extra icons referenced via
// `gpui_kit::assets::IconName` on demand so we avoid bundling `AllAssets` or duplicating SVGs.
icon_assets!(
    ExtraIcons,
    [
        SlidersHorizontal,
        Funnel,
        Bookmark,
        CircleStop,
        House,
        Gauge,
        GitBranch,
        ShieldCheck,
        Layers,
        Keyboard,
        Clock,
        Pause
    ]
);

/// Bundled SIL OFL-1.1 static TTF fonts registered in memory at startup so UI and editor
/// typography remain consistent across macOS, Linux, and Windows.
///
/// Static per-weight TTFs are embedded instead of variable fonts because GPUI's Linux text
/// backend (`cosmic-text` / `fontdb`) selects faces by static `OS/2` weight values.
pub const BUNDLED_FONTS: &[&[u8]] = &[
    include_bytes!("../assets/fonts/Inter-Regular.ttf"),
    include_bytes!("../assets/fonts/Inter-Medium.ttf"),
    include_bytes!("../assets/fonts/Inter-SemiBold.ttf"),
    include_bytes!("../assets/fonts/Inter-Bold.ttf"),
    include_bytes!("../assets/fonts/JetBrainsMonoNL-Regular.ttf"),
    include_bytes!("../assets/fonts/JetBrainsMonoNL-Medium.ttf"),
    include_bytes!("../assets/fonts/JetBrainsMonoNL-Bold.ttf"),
    include_bytes!("../assets/fonts/JetBrainsMonoNL-Italic.ttf"),
];

/// Marker global preventing duplicate registration of bundled fonts within the same `App`.
struct BundledFontsRegistered;

impl gpui_kit::Global for BundledFontsRegistered {}

/// Registers all bundled fonts with GPUI's `TextSystem`.
///
/// Safe to call repeatedly across tests; logs on failure without aborting startup.
pub fn register_bundled_fonts(cx: &App) {
    let fonts = BUNDLED_FONTS
        .iter()
        .map(|bytes| Cow::Borrowed(*bytes))
        .collect();
    if let Err(err) = cx.text_system().add_fonts(fonts) {
        tracing::error!("Failed to register bundled fonts: {err}");
    }
}

/// Ensures bundled fonts are registered at most once per `App`.
pub fn ensure_bundled_fonts_registered(cx: &mut App) {
    if cx.has_global::<BundledFontsRegistered>() {
        return;
    }
    cx.set_global(BundledFontsRegistered);
    register_bundled_fonts(cx);
}

pub struct AppAssets;

impl AssetSource for AppAssets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        if let Some((_, bytes)) = ASSETS.iter().find(|(name, _)| *name == path) {
            return Ok(Some(Cow::Borrowed(bytes)));
        }
        if let Some(bytes) = ExtraIcons.load(path)? {
            return Ok(Some(bytes));
        }
        Assets.load(path)
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let mut entries = Assets.list(path)?;
        entries.extend(ExtraIcons.list(path)?);
        entries.extend(
            ASSETS
                .iter()
                .filter(|(name, _)| name.starts_with(path))
                .map(|(name, _)| SharedString::from(*name)),
        );
        Ok(entries)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn logo_is_served_from_the_embedded_bytes() {
        for path in [
            LOGO_PATH,
            LOGO_DARK_PATH,
            LOGO_MINI_PATH,
            LOGO_MINI_DARK_PATH,
        ] {
            let bytes = AppAssets
                .load(path)
                .unwrap()
                .unwrap_or_else(|| panic!("{path} missing"));
            assert!(bytes.starts_with(b"\x89PNG\r\n\x1a\n"), "{path} 不是 PNG");
        }
    }

    /// 浅色主题（以及系统图标）用浅色版，深色主题才换夜蓝底板那套。
    #[test]
    fn logo_follows_theme() {
        assert_eq!(logo_path(false), LOGO_PATH);
        assert_eq!(logo_path(true), LOGO_DARK_PATH);
        assert_eq!(logo_mini_path(false), LOGO_MINI_PATH);
        assert_eq!(logo_mini_path(true), LOGO_MINI_DARK_PATH);
        assert_ne!(
            AppAssets.load(LOGO_PATH).unwrap(),
            AppAssets.load(LOGO_DARK_PATH).unwrap()
        );
    }

    /// 补的图标要真的能取到，而且是 gpui 的 `svg()` 认得的 SVG。
    #[test]
    fn app_icons_are_served_as_svg() {
        for path in [
            ICON_WRAP_TEXT,
            ICON_FILE_INPUT,
            ICON_ROWS_3,
            ICON_LOCK_OPEN,
            ICON_LOCK,
            ICON_BRACES,
            ICON_HISTORY,
            ICON_COOKIE,
            ICON_MCP,
            ICON_FOLDER_INPUT,
            ICON_COLUMNS,
        ] {
            let bytes = AppAssets
                .load(path)
                .unwrap()
                .unwrap_or_else(|| panic!("{path} missing"));
            let text = std::str::from_utf8(&bytes).expect("SVG 是 UTF-8");
            assert!(text.starts_with("<svg"), "{path} 不是 SVG");
            // 图标靠 text_color 染色，写死 stroke 会让它在深色主题里消失
            assert!(
                text.contains(r#"stroke="currentColor""#),
                "{path} 没有用 currentColor，换主题时会瞎"
            );
        }
    }

    #[test]
    fn icon_paths_still_come_from_gpui_component_assets() {
        let bytes = AppAssets
            .load("icons/moon.svg")
            .unwrap()
            .expect("upstream icon present");
        assert!(bytes.starts_with(b"<svg"));
        assert!(AppAssets.load("icons/does-not-exist.svg").is_err());
    }

    /// Extra icons referenced through `gpui_kit::assets::IconName` outside the default
    /// component subset must still be resolvable through `AppAssets`.
    #[test]
    fn extra_lucide_icons_referenced_by_ui_are_served() {
        for icon in [
            gpui_kit::assets::IconName::SlidersHorizontal,
            gpui_kit::assets::IconName::Lock,
            gpui_kit::assets::IconName::Funnel,
            gpui_kit::assets::IconName::Bookmark,
            gpui_kit::assets::IconName::CircleStop,
            gpui_kit::assets::IconName::House,
            gpui_kit::assets::IconName::Gauge,
            gpui_kit::assets::IconName::GitBranch,
            gpui_kit::assets::IconName::ShieldCheck,
            gpui_kit::assets::IconName::Layers,
            gpui_kit::assets::IconName::Keyboard,
            gpui_kit::assets::IconName::Clock,
            gpui_kit::assets::IconName::Pause,
        ] {
            let path = icon.path();
            let bytes = AppAssets
                .load(path.as_ref())
                .unwrap_or_else(|e| panic!("failed to load {path}: {e}"))
                .unwrap_or_else(|| panic!("{path} missing"));
            let text = std::str::from_utf8(&bytes).expect("SVG must be UTF-8");
            assert!(text.starts_with("<svg"), "{path} is not an SVG");
            assert!(
                text.contains(r#"stroke="currentColor""#),
                "{path} must use currentColor"
            );
        }
    }

    #[test]
    fn listing_includes_both_app_assets_and_upstream_icons() {
        let all = AppAssets.list("").unwrap();
        assert!(all.iter().any(|p| p.as_ref() == LOGO_PATH));
        assert!(all.iter().any(|p| p.as_ref() == ICON_WRAP_TEXT));
        assert!(all.iter().any(|p| p.as_ref() == "icons/moon.svg"));
        assert_eq!(
            AppAssets.list("logo").unwrap(),
            vec![
                SharedString::from(LOGO_PATH),
                SharedString::from(LOGO_DARK_PATH),
                SharedString::from(LOGO_MINI_PATH),
                SharedString::from(LOGO_MINI_DARK_PATH),
            ]
        );
        // 前缀过滤要把应用图标和上游图标一起列出来
        let icons = AppAssets.list("icons").unwrap();
        assert!(icons.iter().any(|p| p.as_ref() == ICON_ROWS_3));
        assert!(icons.iter().any(|p| {
            p.as_ref()
                == gpui_kit::assets::IconName::SlidersHorizontal
                    .path()
                    .as_ref()
        }));
        assert!(icons.iter().any(|p| p.as_ref() == "icons/moon.svg"));
    }

    fn read_opentype_metadata(data: &[u8]) -> (bool, Option<String>, Option<u16>, bool) {
        assert!(data.len() >= 12);
        let num_tables = u16::from_be_bytes([data[4], data[5]]) as usize;
        let mut is_variable = false;
        let mut name_table = None;
        let mut os2_table = None;
        for i in 0..num_tables {
            let entry = 12 + i * 16;
            if entry + 16 > data.len() {
                break;
            }
            let tag = &data[entry..entry + 4];
            let offset =
                u32::from_be_bytes(data[entry + 8..entry + 12].try_into().unwrap()) as usize;
            let length =
                u32::from_be_bytes(data[entry + 12..entry + 16].try_into().unwrap()) as usize;
            match tag {
                b"fvar" => is_variable = true,
                b"name" => name_table = Some(&data[offset..offset + length]),
                b"OS/2" => os2_table = Some(&data[offset..offset + length]),
                _ => {}
            }
        }
        let mut family_id1 = None;
        let mut family_id16 = None;
        if let Some(table) = name_table {
            let count = u16::from_be_bytes([table[2], table[3]]) as usize;
            let str_off = u16::from_be_bytes([table[4], table[5]]) as usize;
            for i in 0..count {
                let rec = 6 + i * 12;
                let pid = u16::from_be_bytes([table[rec], table[rec + 1]]);
                let eid = u16::from_be_bytes([table[rec + 2], table[rec + 3]]);
                let lid = u16::from_be_bytes([table[rec + 4], table[rec + 5]]);
                let nid = u16::from_be_bytes([table[rec + 6], table[rec + 7]]);
                let len = u16::from_be_bytes([table[rec + 8], table[rec + 9]]) as usize;
                let off = u16::from_be_bytes([table[rec + 10], table[rec + 11]]) as usize;
                if pid == 3 && eid == 1 && lid == 0x0409 && (nid == 1 || nid == 16) {
                    let raw = &table[str_off + off..str_off + off + len];
                    let chars: Vec<u16> = raw
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .map(|c| u16::from_be_bytes([c[0], c[1]]))
                        .collect();
                    let decoded = String::from_utf16(&chars).expect("valid UTF-16BE name");
                    if nid == 1 {
                        family_id1 = Some(decoded);
                    } else {
                        family_id16 = Some(decoded);
                    }
                }
            }
        }
        let (weight, italic) = match os2_table {
            Some(os2) => {
                let w = u16::from_be_bytes([os2[4], os2[5]]);
                let fs_sel = u16::from_be_bytes([os2[62], os2[63]]);
                (Some(w), (fs_sel & 1) != 0)
            }
            None => (None, false),
        };
        (is_variable, family_id16.or(family_id1), weight, italic)
    }

    #[test]
    fn bundled_fonts_are_valid_static_truetype_binaries() {
        assert_eq!(BUNDLED_FONTS.len(), 8);
        let mut faces = Vec::new();
        for bytes in BUNDLED_FONTS {
            assert!(
                bytes.starts_with(b"\x00\x01\x00\x00") || bytes.starts_with(b"OTTO"),
                "bundled font must start with TrueType or OpenType magic"
            );
            let (is_var, family, weight, italic) = read_opentype_metadata(bytes);
            assert!(!is_var, "bundled fonts must be static, not variable");
            faces.push((
                family.expect("family name"),
                weight.expect("weight"),
                italic,
            ));
        }

        assert_eq!(
            faces,
            vec![
                ("Inter".to_owned(), 400, false),
                ("Inter".to_owned(), 500, false),
                ("Inter".to_owned(), 600, false),
                ("Inter".to_owned(), 700, false),
                ("JetBrains Mono NL".to_owned(), 400, false),
                ("JetBrains Mono NL".to_owned(), 500, false),
                ("JetBrains Mono NL".to_owned(), 700, false),
                ("JetBrains Mono NL".to_owned(), 400, true),
            ]
        );
    }
}
