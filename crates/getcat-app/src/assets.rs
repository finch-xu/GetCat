//! 应用资源：GetCat 自己的 logo 与补充图标叠在 gpui-component 的图标集之上。
//!
//! gpui 的 `img()` / `svg()` 都经由全局 `AssetSource` 取字节；gpui-component-assets
//! 只嵌入了它自带的那份 `icons/**`，应用私有资源需要自己的来源。这里不引入 rust-embed，
//! 只用 `include_bytes!` 逐个嵌入，其余路径原样交给上游。

use std::borrow::Cow;

use gpui_kit::assets::{Assets, icon_assets};
use gpui_kit::{AssetSource, Result, SharedString};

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
/// Request kind menu tiles (WebSocket / SSE / MCP). Drawn for GetCat on the same 24px
/// stroke grid as the Lucide set rather than taken from it.
pub const ICON_KIND_WS: &str = "icons/kind-websocket.svg";
pub const ICON_KIND_SSE: &str = "icons/kind-sse.svg";
pub const ICON_KIND_MCP: &str = "icons/kind-mcp.svg";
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
    (
        ICON_COLUMNS,
        include_bytes!("../assets/icons/columns-3.svg"),
    ),
    (
        ICON_KIND_WS,
        include_bytes!("../assets/icons/kind-websocket.svg"),
    ),
    (
        ICON_KIND_SSE,
        include_bytes!("../assets/icons/kind-sse.svg"),
    ),
    (
        ICON_KIND_MCP,
        include_bytes!("../assets/icons/kind-mcp.svg"),
    ),
    (
        ICON_FOLDER_INPUT,
        include_bytes!("../assets/icons/folder-input.svg"),
    ),
];

// `gpui_kit::assets::IconName` exposes the full Lucide catalog, while the default
// `Assets` source embeds only the component subset. Embed extra icons referenced via
// `gpui_kit::assets::IconName` on demand so we avoid bundling `AllAssets` or duplicating SVGs.
icon_assets!(ExtraIcons, [SlidersHorizontal]);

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
            ICON_FOLDER_INPUT,
            ICON_COLUMNS,
            ICON_KIND_WS,
            ICON_KIND_SSE,
            ICON_KIND_MCP,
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
}
