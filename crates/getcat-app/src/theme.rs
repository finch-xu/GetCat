//! GetCat 配色：把产品主题变量装进 gpui-component 的 Theme。
//!
//! 2026-10 重设计（画布「GetCat 界面与 Logo 重设计」）：窗口底（标题栏 / 图标栏 /
//! 标签栏）用一层浅灰，请求与响应是压在它上面的白色卡片——所以 `background` 是卡片面，
//! `title_bar` / `sidebar` / `tab_bar` 才是窗口底。选中标签取卡片面，与窗口底拉开层次。
//! 主色是一支偏沉的蓝（浅 #1f62d0 / 深 #2f6bdb），两者上的白字都 ≥ 4.5:1。
//!
//! 2026-12 换用中国传统色（设计稿 `design/theme-palette.html`）：主色靛青 #1661ab /
//! 景泰蓝 #2775b6，窗口底霜白 / 燕颔蓝，深色卡片面鸽蓝。上游会把选区不透明度压到
//! ≤ 30%、列表与表格当前行压到 ≤ 20%，所以 theme.json 里这几项填的是**饱和的原色**，
//! 由上限去淡化；填浅色原色会淡到看不见。列表当前行显式带了更低的 alpha：
//! 侧栏选中行上压着方法名，底色再深方法色就掉到 4.5:1 以下。
//!
//! 主题不是每次切换后打补丁，而是替换 [`Theme`] 的 `light_theme` /
//! `dark_theme` 两个配置：此后 `Theme::change` 与
//! `Theme::sync_system_appearance` 自动用这两套，跟随系统外观也不会退回
//! gpui-component 的默认灰。

use getcat_core::model::{Method, RequestBadge};
use std::cell::OnceCell;
use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::component::{
    ActiveTheme, Theme, ThemeConfig, ThemeRegistry, highlighter::HighlightTheme,
    scroll::ScrollbarMode,
};
use gpui_kit::{App, Global, Hsla, SharedString, font, px, rgb};

const THEME_JSON: &str = include_str!("theme.json");
const LIGHT: &str = "GetCat Light";
const DARK: &str = "GetCat Dark";

/// 产品级调色板：gpui-component 的 Theme 没有「HTTP 方法」「状态码」这两个语义角色，
/// 按设计指南它们属于产品自己的 token 层——原始色值只允许出现在这里，
/// 调用点一律通过 [`palette`] 按语义取色。
///
/// 方法色不复用语义色：方法名在侧栏是 11px 粗体、URL 栏 12px 粗体，
/// 直接取 success / warning / info / primary 在浅色底上只有 2.9–4.2:1。
/// 这两组是在 OKLCH 里保持色相与彩度、只调明度求出来的，在各自主题的
/// 背景 / 面板 / 侧栏 / 选中行四种底色上都 ≥ 4.8:1。
/// 状态码色比方法色再深一档：它压在同色描边的 Tag 里，不是压在页面背景上。
pub struct Palette {
    method_get: u32,
    method_post: u32,
    method_put: u32,
    method_patch: u32,
    method_delete: u32,
    method_other: u32,
    /// WebSocket / MCP request badges; same contrast rule as the method colors.
    ws: u32,
    mcp: u32,
    status_2xx: u32,
    status_3xx: u32,
    status_4xx: u32,
    status_5xx: u32,
}

const LIGHT_PALETTE: Palette = Palette {
    method_get: 0x007762,
    method_post: 0x925d0c,
    method_put: 0x226ea2,
    method_patch: 0x6d5ea6,
    method_delete: 0xb74131,
    method_other: 0x5e6a77,
    ws: 0x0b6b8f,
    mcp: 0x7a4fc4,
    status_2xx: 0x007460,
    status_3xx: 0x67599f,
    status_4xx: 0x8a5600,
    status_5xx: 0xaf3829,
};

const DARK_PALETTE: Palette = Palette {
    method_get: 0x4bb39a,
    method_post: 0xd7a042,
    method_put: 0x6fa8d4,
    method_patch: 0xa596d8,
    method_delete: 0xe77968,
    method_other: 0x8f9aa3,
    ws: 0x5fb0d6,
    mcp: 0xc0a2f2,
    status_2xx: 0x6ccbb2,
    status_3xx: 0xb5a8e0,
    status_4xx: 0xe0ad50,
    status_5xx: 0xe58474,
};

impl Palette {
    pub fn method(&self, method: Method) -> Hsla {
        rgb(match method {
            Method::Get => self.method_get,
            Method::Post => self.method_post,
            Method::Put => self.method_put,
            Method::Patch => self.method_patch,
            Method::Delete => self.method_delete,
            Method::Head | Method::Options => self.method_other,
        })
        .into()
    }

    pub fn badge(&self, badge: RequestBadge) -> Hsla {
        match badge {
            RequestBadge::Method(m) => self.method(m),
            RequestBadge::WebSocket => rgb(self.ws).into(),
            RequestBadge::Mcp => rgb(self.mcp).into(),
        }
    }

    /// 范围外的状态码（如 HTTP/0.9 或异常值）不给语义色。
    pub fn status(&self, status: u16) -> Option<Hsla> {
        let hex = match status {
            200..=299 => self.status_2xx,
            300..=399 => self.status_3xx,
            400..=499 => self.status_4xx,
            500..=599 => self.status_5xx,
            _ => return None,
        };
        Some(rgb(hex).into())
    }
}

/// 代码编辑器（请求 Body、响应正文、生成代码）的底色：与卡片面同色，编辑器嵌在卡片里
/// 不再多出一块色差。
const LIGHT_EDITOR_BG: u32 = 0xffffff;
const DARK_EDITOR_BG: u32 = 0x1c2938;

/// 给主题配置补上与明暗一致的语法高亮。
///
/// gpui-component 只在配置**带了** `highlight` 时才替换高亮主题，没带就沿用上一套——
/// theme.json 不写高亮，于是启动时装上的默认浅色高亮会一直留着，深色模式下编辑器
/// 是一块白底。这里按明暗套上上游的默认高亮，只把编辑器底色换成卡片面。
fn with_highlight(
    config: &Rc<ThemeConfig>,
    defaults: Arc<HighlightTheme>,
    editor_bg: u32,
) -> Rc<ThemeConfig> {
    let mut config = (**config).clone();
    let mut style = config
        .highlight
        .take()
        .unwrap_or_else(|| defaults.style.clone());
    style.editor_background = Some(rgb(editor_bg).into());
    config.highlight = Some(style);
    Rc::new(config)
}

/// 当前主题模式对应的产品调色板。
pub fn palette(cx: &App) -> &'static Palette {
    if cx.theme().is_dark() {
        &DARK_PALETTE
    } else {
        &LIGHT_PALETTE
    }
}

struct EditorFonts {
    default_family: SharedString,
    families: OnceCell<Vec<String>>,
}

impl Global for EditorFonts {}

fn editor_fonts(cx: &mut App) -> &EditorFonts {
    if !cx.has_global::<EditorFonts>() {
        cx.set_global(EditorFonts {
            default_family: cx.theme().mono_font_family.clone(),
            families: OnceCell::new(),
        });
    }
    cx.global::<EditorFonts>()
}

pub(crate) fn editor_font_families(cx: &mut App) -> &[String] {
    let text = cx.text_system().clone();
    editor_fonts(cx).families.get_or_init(|| {
        let size = px(16.);
        text.all_font_names()
            .into_iter()
            .filter(|family| {
                let id = text.resolve_font(&font(family.clone()));
                let Ok(space) = text.advance(id, size, ' ') else {
                    return false;
                };
                // GPUI exposes family names and glyph metrics across platforms.
                // Check characters with distinct widths in proportional fonts.
                space.width > px(0.)
                    && ['i', 'W', '0', '{', '}'].into_iter().all(|ch| {
                        text.advance(id, size, ch)
                            .is_ok_and(|advance| (advance.width - space.width).abs() < px(0.01))
                    })
            })
            .collect()
    })
}

pub(crate) fn apply_editor_font(family: Option<&str>, size: u32, cx: &mut App) {
    let default_family = editor_fonts(cx).default_family.clone();
    let family = family
        .filter(|family| editor_font_families(cx).iter().any(|name| name == family))
        .map_or(default_family, |family| family.to_owned().into());
    Theme::update(cx, |theme| {
        theme.mono_font_family = family;
        theme.mono_font_size = px(size as f32);
    });
}

/// 把 GetCat 的浅色 / 深色配色装成当前主题。
///
/// 必须在 `gpui_kit::component::init` 之后调用。任何一步失败都只记日志：
/// 配色装不上时界面退回 gpui-component 的默认主题，功能不受影响。
pub fn install(cx: &mut App) {
    if let Err(err) = ThemeRegistry::global_mut(cx).load_themes_from_str(THEME_JSON) {
        tracing::error!("加载 GetCat 主题失败，沿用默认配色：{err}");
        return;
    }

    let registry = ThemeRegistry::global(cx);
    let (Some(light), Some(dark)) = (
        registry.themes().get(LIGHT).cloned(),
        registry.themes().get(DARK).cloned(),
    ) else {
        tracing::error!("GetCat 主题未出现在注册表里，沿用默认配色");
        return;
    };

    let theme = Theme::global_mut(cx);
    theme.light_theme = with_highlight(&light, HighlightTheme::default_light(), LIGHT_EDITOR_BG);
    theme.dark_theme = with_highlight(&dark, HighlightTheme::default_dark(), DARK_EDITOR_BG);
    let mode = theme.mode;
    // 重新套用当前模式，让刚换上的配置立刻生效（并同步 Base 层）。
    Theme::change(mode, None, cx);

    // 滚动条常驻。上游默认是 `Scrolling`——只在滚动时画、静止后淡出，于是「这块内容
    // 还能往右拉」这件事根本没有可见线索：响应体里一行超宽 JSON 看上去就只是被切掉了。
    // 接口调试要盯的恰恰是长行，所以这里换成 `Always`。
    //
    // 必须放在 `Theme::change` **之后**：`change` 会用 `scrollbar_mode` 重建 Base 层投影，
    // 反过来写就被它按旧值覆盖了。此后 `change` / `sync_system_appearance` 都从
    // `Theme::scrollbar_mode` 读，切明暗不会退回默认（有测试钉住）。
    Theme::set_scrollbar_mode(ScrollbarMode::Always, cx);
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::component::{ActiveTheme, ThemeMode};
    use gpui_kit::{Hsla, TestAppContext};

    #[gpui_kit::test]
    fn editor_font_survives_theme_changes_and_can_be_reset(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            install(cx);
            let default_family = cx.theme().mono_font_family.clone();
            cx.set_global(EditorFonts {
                default_family: default_family.clone(),
                families: OnceCell::from(vec!["Example Mono".to_owned()]),
            });

            apply_editor_font(Some("Example Mono"), 17, cx);
            for mode in [ThemeMode::Light, ThemeMode::Dark, ThemeMode::Light] {
                Theme::change(mode, None, cx);
                assert_eq!(cx.theme().mono_font_family, "Example Mono");
                assert_eq!(cx.theme().mono_font_size, px(17.));
            }
            apply_editor_font(None, 13, cx);
            assert_eq!(cx.theme().mono_font_family, default_family);
            assert_eq!(cx.theme().mono_font_size, px(13.));
        });
    }

    fn hex(color: Hsla) -> u32 {
        let rgba = gpui_kit::Rgba::from(color);
        let to8 = |v: f32| (v * 255.0).round() as u32;
        (to8(rgba.r) << 16) | (to8(rgba.g) << 8) | to8(rgba.b)
    }

    /// 滚动条常驻，且切换明暗后不退回上游默认的「滚动时才画」。
    #[gpui_kit::test]
    fn install_pins_the_scrollbar_to_always_visible(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            install(cx);
            assert_eq!(Theme::global(cx).scrollbar_mode, ScrollbarMode::Always);

            for mode in [ThemeMode::Light, ThemeMode::Dark, ThemeMode::Light] {
                Theme::change(mode, None, cx);
                assert_eq!(
                    Theme::global(cx).scrollbar_mode,
                    ScrollbarMode::Always,
                    "切到 {mode:?} 后滚动条退回了默认模式"
                );
            }
        });
    }

    /// 深色模式下编辑器必须换上深色高亮：theme.json 不带高亮时上游会沿用默认浅色那套，
    /// 结果是深色界面里一块白底的编辑器。
    #[gpui_kit::test]
    fn editor_highlight_follows_the_theme_mode(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            install(cx);
            for (mode, bg) in [
                (ThemeMode::Dark, DARK_EDITOR_BG),
                (ThemeMode::Light, LIGHT_EDITOR_BG),
                (ThemeMode::Dark, DARK_EDITOR_BG),
            ] {
                Theme::change(mode, None, cx);
                let highlight = &cx.theme().highlight_theme;
                assert_eq!(
                    highlight.style.editor_background.map(hex),
                    Some(bg),
                    "{mode:?}"
                );
                assert_eq!(hex(cx.theme().background), bg, "编辑器底色应与卡片面一致");
            }
        });
    }

    /// 新配色的几个锚点：卡片面、窗口底、主色、正文与次要文字。
    #[gpui_kit::test]
    fn install_replaces_the_default_palette(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            install(cx);

            Theme::change(ThemeMode::Light, None, cx);
            assert_eq!(hex(cx.theme().background), 0xffffff);
            assert_eq!(hex(cx.theme().foreground), 0x131824);
            assert_eq!(hex(cx.theme().primary), 0x1661ab);
            assert_eq!(hex(cx.theme().sidebar), 0xf2f3f4);
            assert_eq!(hex(cx.theme().title_bar), 0xf2f3f4);
            assert_eq!(hex(cx.theme().border), 0xe0e7ef);
            assert_eq!(hex(cx.theme().muted_foreground), 0x475164);

            Theme::change(ThemeMode::Dark, None, cx);
            assert_eq!(hex(cx.theme().background), 0x1c2938);
            assert_eq!(hex(cx.theme().foreground), 0xe0e7ef);
            assert_eq!(hex(cx.theme().primary), 0x2775b6);
            assert_eq!(hex(cx.theme().sidebar), 0x131824);
            assert_eq!(hex(cx.theme().title_bar), 0x131824);
            assert_eq!(hex(cx.theme().border), 0x2b333e);
            assert_eq!(hex(cx.theme().muted_foreground), 0xc1c8d6);
        });
    }

    /// 合成到底色上的最终颜色（不透明度按 alpha 线性混合）。
    fn over(fg: Hsla, bg: u32) -> u32 {
        let f = gpui_kit::Rgba::from(fg);
        let a = f.a;
        let ch = |fv: f32, shift: u32| {
            let bv = ((bg >> shift) & 0xff) as f32;
            ((fv * 255.0) * a + bv * (1.0 - a)).round() as u32
        };
        (ch(f.r, 16) << 16) | (ch(f.g, 8) << 8) | ch(f.b, 0)
    }

    /// HSLA ⇄ RGB 往返有舍入，逐通道允许 1 的误差。
    fn assert_close(actual: u32, expected: u32) {
        let close = [16, 8, 0].iter().all(|shift| {
            let a = ((actual >> shift) & 0xff) as i32;
            let e = ((expected >> shift) & 0xff) as i32;
            (a - e).abs() <= 1
        });
        assert!(close, "实际 #{actual:06x}，期望约 #{expected:06x}");
    }

    /// 选区必须看得见：上游把选区不透明度压到 ≤ 30%，原色太浅时叠到卡片面上
    /// 只剩 3% 的亮度差（旧配色的 #d6e4fa 在白底上就是 #f3f7fe）。这里钉住
    /// 合成后的颜色，防止有人再填回浅色原色。
    #[gpui_kit::test]
    fn selection_stays_visible_after_the_alpha_cap(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            install(cx);

            Theme::change(ThemeMode::Light, None, cx);
            assert_eq!(hex(cx.theme().selection), 0x1661ab, "选区原色应为靛青");
            assert_close(over(cx.theme().selection, LIGHT_EDITOR_BG), 0xb9d0e6);

            Theme::change(ThemeMode::Dark, None, cx);
            assert_eq!(hex(cx.theme().selection), 0x4b9cd3, "深色选区原色应为瑶碧");
            assert_close(over(cx.theme().selection, DARK_EDITOR_BG), 0x2a4c66);
        });
    }
}
