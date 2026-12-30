//! GetCat 配色：把产品主题变量装进 gpui-component 的 Theme。
//!
//! 2026-10 重设计（画布「GetCat 界面与 Logo 重设计」）：窗口底（标题栏 / 图标栏 /
//! 标签栏）用一层浅灰，请求与响应是压在它上面的白色卡片——所以 `background` 是卡片面，
//! `title_bar` / `sidebar` / `tab_bar` 才是窗口底。选中标签取卡片面，与窗口底拉开层次。
//! 主色是一支偏沉的蓝（浅 #1f62d0 / 深 #2f6bdb），两者上的白字都 ≥ 4.5:1。
//!
//! 2026-12 换用中国传统色（设计稿 `design/theme-palette.html`）：主色靛青 #1661ab /
//! 景泰蓝 #2775b6，窗口底霜白 / 燕颔蓝，深色卡片面鸽蓝。上游会把列表与表格当前行压到
//! ≤ 20%，而 `selection.background` 自 `gpui-component` 1.0 起按 theme.json 原样使用，
//! 所以 theme.json 里 `selection.background` 显式带 30% alpha（`4d`），列表/表格当前行
//! 则填带低 alpha 的饱和原色：底色太浅会淡到看不见，太深会把侧栏方法色压到 4.5:1 以下。
//!
//! 主题不是每次切换后打补丁，而是替换 [`Theme`] 的 `light_theme` /
//! `dark_theme` 两个配置：此后 `Theme::change` 与
//! `Theme::sync_system_appearance` 自动用这两套，跟随系统外观也不会退回
//! gpui-component 的默认灰。

use getcat_core::model::{ColorScheme, Method, RequestBadge};
use std::cell::OnceCell;
use std::collections::HashSet;
use std::rc::Rc;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use gpui_kit::base::input::CursorBlink;
use gpui_kit::component::{
    ActiveTheme, Theme, ThemeConfig, ThemeRegistry, highlighter::HighlightTheme,
    scroll::ScrollbarMode,
};
use gpui_kit::{App, Global, Hsla, SharedString, TextSystem, font, px, rgb};

const THEME_JSON: &str = include_str!("theme.json");
const CURSOR_BLINK_INTERVAL: Duration = Duration::from_millis(500);
const CURSOR_BLINK_IDLE_TIMEOUT: Duration = Duration::from_secs(10);

struct SchemeSpec {
    light_name: &'static str,
    dark_name: &'static str,
    light_editor_bg: u32,
    dark_editor_bg: u32,
    light_swatch: u32,
    dark_swatch: u32,
}

const fn scheme_spec(scheme: ColorScheme) -> SchemeSpec {
    match scheme {
        ColorScheme::Ink => SchemeSpec {
            light_name: "GetCat Ink Light",
            dark_name: "GetCat Ink Dark",
            light_editor_bg: 0xffffff,
            dark_editor_bg: 0x1d1e1d,
            light_swatch: 0x3b3c3c,
            dark_swatch: 0xdcdad4,
        },
        ColorScheme::Lake => SchemeSpec {
            light_name: "GetCat Lake Light",
            dark_name: "GetCat Lake Dark",
            light_editor_bg: 0xffffff,
            dark_editor_bg: 0x18272c,
            light_swatch: 0xb0d5df,
            dark_swatch: 0xb0d5df,
        },
        ColorScheme::Teal => SchemeSpec {
            light_name: "GetCat Teal Light",
            dark_name: "GetCat Teal Dark",
            light_editor_bg: 0xffffff,
            dark_editor_bg: 0x18272c,
            light_swatch: 0x1f6170,
            dark_swatch: 0x3b7884,
        },
        ColorScheme::Slate => SchemeSpec {
            light_name: "GetCat Slate Light",
            dark_name: "GetCat Slate Dark",
            light_editor_bg: 0xffffff,
            dark_editor_bg: 0x1b2229,
            light_swatch: 0x495c69,
            dark_swatch: 0x8fb2c9,
        },
        ColorScheme::Indigo => SchemeSpec {
            light_name: "GetCat Indigo Light",
            dark_name: "GetCat Indigo Dark",
            light_editor_bg: 0xffffff,
            dark_editor_bg: 0x1c2938,
            light_swatch: 0x1661ab,
            dark_swatch: 0x2775b6,
        },
        ColorScheme::Tea => SchemeSpec {
            light_name: "GetCat Tea Light",
            dark_name: "GetCat Tea Dark",
            light_editor_bg: 0xffffff,
            dark_editor_bg: 0x211c18,
            light_swatch: 0x66462a,
            dark_swatch: 0x8a6442,
        },
        ColorScheme::Terracotta => SchemeSpec {
            light_name: "GetCat Terracotta Light",
            dark_name: "GetCat Terracotta Dark",
            light_editor_bg: 0xffffff,
            dark_editor_bg: 0x221b19,
            light_swatch: 0x854832,
            dark_swatch: 0xa35d44,
        },
        ColorScheme::Plum => SchemeSpec {
            light_name: "GetCat Plum Light",
            dark_name: "GetCat Plum Dark",
            light_editor_bg: 0xffffff,
            dark_editor_bg: 0x221b1e,
            light_swatch: 0x7e4b52,
            dark_swatch: 0x945a63,
        },
        ColorScheme::Amber => SchemeSpec {
            light_name: "GetCat Amber Light",
            dark_name: "GetCat Amber Dark",
            light_editor_bg: 0xffffff,
            dark_editor_bg: 0x201d17,
            light_swatch: 0x735c38,
            dark_swatch: 0x856b40,
        },
        ColorScheme::HighContrast => SchemeSpec {
            light_name: "GetCat High Contrast Light",
            dark_name: "GetCat High Contrast Dark",
            light_editor_bg: 0xffffff,
            dark_editor_bg: 0x141414,
            light_swatch: 0x000000,
            dark_swatch: 0xffffff,
        },
    }
}

struct ActiveColorScheme(ColorScheme);

impl Global for ActiveColorScheme {}

/// Representative `(light, dark)` swatch colors for rendering color-scheme previews in Settings.
pub fn scheme_swatches(scheme: ColorScheme) -> (Hsla, Hsla) {
    let spec = scheme_spec(scheme);
    (rgb(spec.light_swatch).into(), rgb(spec.dark_swatch).into())
}

/// High-contrast foreground accent for text, icons, and thin indicators placed on card/sidebar
/// backgrounds. Always meets WCAG AA even when the active scheme uses a pale primary button fill
/// (such as Lake Light `#b0d5df`) or a mid-dark primary fill in dark mode.
pub fn accent_foreground(cx: &App) -> Hsla {
    cx.theme().link
}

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
    /// WebSocket / MCP / Diagnostics / gRPC / Socket.IO / MQTT request badges; same contrast rule as the method colors.
    ws: u32,
    mcp: u32,
    diag: u32,
    grpc: u32,
    socketio: u32,
    mqtt: u32,
    stun_turn: u32,
    webrtc: u32,
    s3: u32,
    webdav: u32,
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
    diag: 0xa23b6c,
    grpc: 0x0a6c64,
    socketio: 0x9c4800,
    mqtt: 0x286e22,
    stun_turn: 0x5a6308,
    webrtc: 0x364fc7,
    s3: 0x9e3f08,
    webdav: 0x165a9c,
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
    diag: 0xeb8ab6,
    grpc: 0x54d2c7,
    socketio: 0xf0a04b,
    mqtt: 0x7ed06a,
    stun_turn: 0xc5cf5a,
    webrtc: 0x8ea6ff,
    s3: 0xf29f58,
    webdav: 0x6fb3f2,
    status_2xx: 0x6ccbb2,
    status_3xx: 0xb5a8e0,
    status_4xx: 0xe0ad50,
    status_5xx: 0xe58474,
};

/// Dedicated WCAG AAA (`>= 7.0:1`) method and protocol badge palette used when
/// [`ColorScheme::HighContrast`] is active.
const HIGH_CONTRAST_LIGHT_PALETTE: Palette = Palette {
    method_get: 0x005742,
    method_post: 0x6e3e00,
    method_put: 0x004488,
    method_patch: 0x4c2d8f,
    method_delete: 0x8f1005,
    method_other: 0x2e353d,
    ws: 0x004a6b,
    mcp: 0x53259e,
    diag: 0x7d1444,
    grpc: 0x00524c,
    socketio: 0x752d00,
    mqtt: 0x145410,
    stun_turn: 0x424700,
    webrtc: 0x1b309e,
    s3: 0x702d00,
    webdav: 0x004182,
    status_2xx: 0x00523e,
    status_3xx: 0x462887,
    status_4xx: 0x693b00,
    status_5xx: 0x8a0d04,
};

const HIGH_CONTRAST_DARK_PALETTE: Palette = Palette {
    method_get: 0x63e6be,
    method_post: 0xffd43b,
    method_put: 0x74c0fc,
    method_patch: 0xd0bfff,
    method_delete: 0xff8787,
    method_other: 0xced4da,
    ws: 0x66d9e8,
    mcp: 0xdaafff,
    diag: 0xfaa2c1,
    grpc: 0x63e6d6,
    socketio: 0xffc078,
    mqtt: 0x8ce99a,
    stun_turn: 0xe9f56c,
    webrtc: 0x91a7ff,
    s3: 0xffc078,
    webdav: 0x74c0fc,
    status_2xx: 0x63e6be,
    status_3xx: 0xd0bfff,
    status_4xx: 0xffd43b,
    status_5xx: 0xff8787,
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
            RequestBadge::Diagnostics => rgb(self.diag).into(),
            RequestBadge::Grpc => rgb(self.grpc).into(),
            RequestBadge::SocketIo => rgb(self.socketio).into(),
            RequestBadge::Mqtt => rgb(self.mqtt).into(),
            RequestBadge::StunTurn => rgb(self.stun_turn).into(),
            RequestBadge::WebRtc => rgb(self.webrtc).into(),
            RequestBadge::S3 => rgb(self.s3).into(),
            RequestBadge::WebDav => rgb(self.webdav).into(),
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
    let high_contrast = cx
        .try_global::<ActiveColorScheme>()
        .is_some_and(|s| s.0 == ColorScheme::HighContrast);
    match (high_contrast, cx.theme().is_dark()) {
        (true, true) => &HIGH_CONTRAST_DARK_PALETTE,
        (true, false) => &HIGH_CONTRAST_LIGHT_PALETTE,
        (false, true) => &DARK_PALETTE,
        (false, false) => &LIGHT_PALETTE,
    }
}

/// Bundled default UI sans-serif family (`Inter`, static weights 400/500/600/700).
pub const DEFAULT_UI_FONT_FAMILY: &str = "Inter";
/// Virtual family that resolves to the operating system's native UI font.
pub const SYSTEM_UI_FONT_FAMILY: &str = ".SystemUIFont";
/// Bundled default monospace editor family (`JetBrains Mono NL`, No-Ligatures).
pub const DEFAULT_EDITOR_FONT_FAMILY: &str = "JetBrains Mono NL";
/// Sentinel stored in `settings.json` to select the OS native monospace font.
pub const SYSTEM_EDITOR_FONT_FAMILY: &str = ".SystemMonoFont";

const EXCLUDED_UI_FAMILIES: &[&str] = &[
    "Apple Braille",
    "Apple Color Emoji",
    "Dingbats",
    "Hoefler Text Ornaments",
    "LastResort",
    "Noto Color Emoji",
    "Symbol",
    "Webdings",
    "Wingdings",
    "Wingdings 2",
    "Wingdings 3",
    "Zapf Dingbats",
];

/// Current UI scale factor relative to the default `16px` root `rem` size.
#[inline]
pub fn ui_scale(cx: &App) -> f32 {
    f32::from(cx.theme().font_size) / 16.0
}

struct UiFonts {
    default_family: SharedString,
    families: OnceCell<Vec<String>>,
}

impl Global for UiFonts {}

fn ui_fonts(cx: &mut App) -> &UiFonts {
    if !cx.has_global::<UiFonts>() {
        cx.set_global(UiFonts {
            default_family: DEFAULT_UI_FONT_FAMILY.into(),
            families: OnceCell::new(),
        });
    }
    cx.global::<UiFonts>()
}

struct EditorFonts {
    default_family: SharedString,
    system_family: OnceCell<SharedString>,
    families: OnceCell<Vec<String>>,
}

impl Global for EditorFonts {}

const PLATFORM_MONO_CANDIDATES: &[&str] = if cfg!(target_os = "macos") {
    &["Menlo", "Monaco", "Courier New"]
} else if cfg!(target_os = "windows") {
    &["Consolas", "Cascadia Mono", "Courier New"]
} else {
    &[
        "DejaVu Sans Mono",
        "Noto Sans Mono",
        "Liberation Mono",
        "Ubuntu Mono",
    ]
};

/// Picks the first installed platform-native monospace family via `all_font_names`, avoiding
/// `resolve_font` probes on uninstalled or nonexistent sentinel families.
fn detect_system_mono_family(text: &TextSystem) -> SharedString {
    let installed = text.all_font_names();
    PLATFORM_MONO_CANDIDATES
        .iter()
        .copied()
        .find(|cand| installed.iter().any(|name| name == cand))
        .unwrap_or(DEFAULT_EDITOR_FONT_FAMILY)
        .into()
}

fn editor_fonts(cx: &mut App) -> &EditorFonts {
    if !cx.has_global::<EditorFonts>() {
        cx.set_global(EditorFonts {
            default_family: DEFAULT_EDITOR_FONT_FAMILY.into(),
            system_family: OnceCell::new(),
            families: OnceCell::new(),
        });
    }
    cx.global::<EditorFonts>()
}

/// Returns system-installed font families flagged as monospaced by platform
/// font metadata, cached once per process.
///
/// Pre-filtering before calling `TextSystem::resolve_font` avoids loading
/// non-Latin and symbol families that lack a Latin `'m'` glyph, which causes
/// GPUI's macOS and Linux backends to emit noisy `WARN` logs and instantiate
/// hundreds of unused font faces.
fn platform_monospace_families() -> Option<&'static HashSet<String>> {
    static FAMILIES: OnceLock<Option<HashSet<String>>> = OnceLock::new();
    FAMILIES
        .get_or_init(|| {
            #[cfg(target_os = "macos")]
            {
                use objc2_core_foundation::{
                    CFArray, CFDictionary, CFNumber, CFRetained, CFString, CFType,
                };
                use objc2_core_text::{
                    CTFontDescriptor, CTFontSymbolicTraits, kCTFontFamilyNameAttribute,
                    kCTFontSymbolicTrait, kCTFontTraitsAttribute,
                };

                let mono = CFNumber::new_i32(CTFontSymbolicTraits::TraitMonoSpace.0 as i32);
                // SAFETY: `kCTFontSymbolicTrait` is an immutable CoreText extern key constant.
                let traits = CFDictionary::<CFString, CFNumber>::from_slices(
                    &[unsafe { kCTFontSymbolicTrait }],
                    &[&*mono],
                );
                // SAFETY: `kCTFontTraitsAttribute` is an immutable CoreText extern key constant.
                let attrs = CFDictionary::<CFString, CFDictionary<CFString, CFNumber>>::from_slices(
                    &[unsafe { kCTFontTraitsAttribute }],
                    &[&*traits],
                );
                // SAFETY: `attrs` is a valid CoreFoundation dictionary of CoreText font attributes.
                let query = unsafe { CTFontDescriptor::with_attributes(attrs.as_opaque()) };
                let mut families = HashSet::new();
                // SAFETY: `query` is a valid `CTFontDescriptor` and `None` requests all attributes.
                if let Some(descriptors) = unsafe { query.matching_font_descriptors(None) } {
                    // SAFETY: `CTFontDescriptorCreateMatchingFontDescriptors` returns an untyped
                    // `CFArray` whose elements are CoreFoundation `CTFontDescriptor` objects.
                    let descriptors =
                        unsafe { CFRetained::cast_unchecked::<CFArray<CFType>>(descriptors) };
                    for item in descriptors.iter() {
                        if let Ok(desc) = item.downcast::<CTFontDescriptor>()
                            && let Some(attr) = {
                                // SAFETY: `kCTFontFamilyNameAttribute` is a valid CoreText extern key.
                                unsafe { desc.attribute(kCTFontFamilyNameAttribute) }
                            }
                            && let Ok(family) = attr.downcast::<CFString>()
                        {
                            families.insert(family.to_string());
                        }
                    }
                }
                Some(families)
            }
            #[cfg(target_os = "linux")]
            {
                let mut db = fontdb::Database::new();
                db.load_system_fonts();
                let families = db
                    .faces()
                    .filter(|face| face.monospaced)
                    .flat_map(|face| face.families.iter().map(|(family, _)| family.clone()))
                    .collect::<HashSet<String>>();
                Some(families)
            }
            #[cfg(target_os = "windows")]
            {
                use windows::Win32::Graphics::DirectWrite::{
                    DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL,
                    DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT_NORMAL, DWriteCreateFactory,
                    IDWriteFactory, IDWriteFont1, IDWriteFontCollection,
                };
                use windows::core::Interface as _;

                // SAFETY: `DWriteCreateFactory` creates a shared DirectWrite COM factory.
                let factory: IDWriteFactory =
                    unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED) }.ok()?;
                let mut collection: Option<IDWriteFontCollection> = None;
                // SAFETY: `factory` is a valid COM interface and `collection` is a valid out-param.
                unsafe { factory.GetSystemFontCollection(&mut collection, false) }.ok()?;
                let collection = collection?;

                let mut families = HashSet::new();
                // SAFETY: `collection` is a valid `IDWriteFontCollection` COM object.
                let family_count = unsafe { collection.GetFontFamilyCount() };
                for index in 0..family_count {
                    // SAFETY: `index < family_count` is within bounds of `collection`.
                    let Ok(family) = (unsafe { collection.GetFontFamily(index) }) else {
                        continue;
                    };
                    // SAFETY: `family` is a valid `IDWriteFontFamily` COM object.
                    let Ok(font) = (unsafe {
                        family
                            .GetFirstMatchingFont(
                                DWRITE_FONT_WEIGHT_NORMAL,
                                DWRITE_FONT_STRETCH_NORMAL,
                                DWRITE_FONT_STYLE_NORMAL,
                            )
                            .or_else(|_| family.GetFont(0))
                    }) else {
                        continue;
                    };
                    let Ok(font1) = font.cast::<IDWriteFont1>() else {
                        continue;
                    };
                    // SAFETY: `font1` is a valid `IDWriteFont1` COM interface.
                    if !unsafe { font1.IsMonospacedFont() }.as_bool() {
                        continue;
                    }
                    // SAFETY: `family` is a valid `IDWriteFontFamily` COM interface.
                    let Ok(names) = (unsafe { family.GetFamilyNames() }) else {
                        continue;
                    };
                    // SAFETY: `names` is a valid `IDWriteLocalizedStrings` COM interface.
                    let name_count = unsafe { names.GetCount() };
                    for name_index in 0..name_count {
                        // SAFETY: `name_index < name_count` is within bounds of `names`.
                        let Ok(len) = (unsafe { names.GetStringLength(name_index) }) else {
                            continue;
                        };
                        let mut buf = vec![0u16; len as usize + 1];
                        // SAFETY: `buf` has space for `len` UTF-16 code units plus NUL terminator.
                        if (unsafe { names.GetString(name_index, &mut buf) }).is_ok()
                            && let Ok(name) = String::from_utf16(&buf[..len as usize])
                            && !name.is_empty()
                        {
                            families.insert(name);
                        }
                    }
                }
                (!families.is_empty()).then_some(families)
            }
            #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
            {
                None
            }
        })
        .as_ref()
}

fn is_monospace_family(text: &TextSystem, family: &str) -> bool {
    let size = px(16.);
    let id = text.resolve_font(&font(family.to_owned()));
    // `resolve_font` silently substitutes a fallback family when loading fails;
    // `get_font_for_id` only returns direct resolutions, preventing a monospace
    // fallback from accepting unloadable families.
    if text
        .get_font_for_id(id)
        .is_none_or(|resolved| resolved.family.as_ref() != family)
    {
        return false;
    }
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
}

pub(crate) fn editor_font_families(cx: &mut App) -> &[String] {
    let text = cx.text_system().clone();
    editor_fonts(cx).families.get_or_init(|| {
        let candidates = platform_monospace_families();
        let mut families = text
            .all_font_names()
            .into_iter()
            .filter(|family| {
                !family.is_empty()
                    && !family.starts_with('.')
                    && family != DEFAULT_EDITOR_FONT_FAMILY
                    && candidates.is_none_or(|set| set.contains(family.as_str()))
                    && is_monospace_family(&text, family)
            })
            .collect::<Vec<_>>();
        families.sort_by_cached_key(|name| name.to_ascii_lowercase());
        families.dedup();
        families
    })
}

fn is_available_editor_font(family: &str, cx: &mut App) -> bool {
    if family == DEFAULT_EDITOR_FONT_FAMILY || family == SYSTEM_EDITOR_FONT_FAMILY {
        return true;
    }
    if let Some(families) = editor_fonts(cx).families.get() {
        return families.iter().any(|name| name == family);
    }
    let text = cx.text_system().clone();
    text.all_font_names().iter().any(|name| name == family)
        && platform_monospace_families().is_none_or(|set| set.contains(family))
        && is_monospace_family(&text, family)
}

pub(crate) fn apply_editor_font(family: Option<&str>, size: u32, cx: &mut App) {
    let text = cx.text_system().clone();
    let (default_family, system_family) = {
        let fonts = editor_fonts(cx);
        let sys = if family == Some(SYSTEM_EDITOR_FONT_FAMILY) {
            Some(
                fonts
                    .system_family
                    .get_or_init(|| detect_system_mono_family(&text))
                    .clone(),
            )
        } else {
            None
        };
        (fonts.default_family.clone(), sys)
    };
    let family = match family {
        None | Some(DEFAULT_EDITOR_FONT_FAMILY) => default_family,
        Some(SYSTEM_EDITOR_FONT_FAMILY) => system_family.unwrap_or(default_family),
        Some(other) if is_available_editor_font(other, cx) => other.to_owned().into(),
        Some(_) => default_family,
    };
    let size = px(size as f32);
    let current = Theme::global(cx);
    if current.mono_font_family == family && current.mono_font_size == size {
        return;
    }
    Theme::update(cx, |theme| {
        theme.mono_font_family = family;
        theme.mono_font_size = size;
    });
}

/// Validates a single UI font family via GPUI without enumerating or resolving all system fonts.
fn is_usable_ui_family(text: &TextSystem, family: &str) -> bool {
    if family.is_empty() || family.starts_with('.') {
        return false;
    }
    let size = px(16.);
    let id = text.resolve_font(&font(family.to_owned()));
    if text
        .get_font_for_id(id)
        .is_none_or(|resolved| resolved.family.as_ref() != family)
    {
        return false;
    }
    ['A', 'a', '0'].into_iter().all(|ch| {
        text.advance(id, size, ch)
            .is_ok_and(|adv| adv.width > px(0.))
    })
}

/// Lazily lists selectable system UI font families, avoiding eager `resolve_font` calls across
/// all installed fonts so non-Latin and symbol faces are never instantiated just to open Settings.
pub(crate) fn ui_font_families(cx: &mut App) -> &[String] {
    let text = cx.text_system().clone();
    ui_fonts(cx).families.get_or_init(|| {
        let mut families = text
            .all_font_names()
            .into_iter()
            .filter(|family| {
                !family.is_empty()
                    && !family.starts_with('.')
                    && !family.starts_with('#')
                    && family != DEFAULT_UI_FONT_FAMILY
                    && !EXCLUDED_UI_FAMILIES.contains(&family.as_str())
            })
            .collect::<Vec<_>>();
        families.sort_by_cached_key(|name| name.to_ascii_lowercase());
        families.dedup();
        families
    })
}

fn is_available_ui_font(family: &str, cx: &mut App) -> bool {
    if family == DEFAULT_UI_FONT_FAMILY || family == SYSTEM_UI_FONT_FAMILY {
        return true;
    }
    let text = cx.text_system().clone();
    let present = if let Some(families) = ui_fonts(cx).families.get() {
        families.iter().any(|name| name == family)
    } else {
        text.all_font_names().iter().any(|name| name == family)
    };
    present && is_usable_ui_family(&text, family)
}

pub(crate) fn apply_ui_font(family: Option<&str>, size: u32, cx: &mut App) {
    let default_family = ui_fonts(cx).default_family.clone();
    let family = match family {
        None | Some(DEFAULT_UI_FONT_FAMILY) => default_family,
        Some(SYSTEM_UI_FONT_FAMILY) => SYSTEM_UI_FONT_FAMILY.into(),
        Some(other) if is_available_ui_font(other, cx) => other.to_owned().into(),
        Some(_) => default_family,
    };
    let size = px(size as f32);
    let current = Theme::global(cx);
    // On Linux, `Theme::update` schedules a deferred probe that resolves `.SystemUIFont` to a
    // concrete family name; avoid skipping when the caller explicitly requests `.SystemUIFont`.
    if family != SYSTEM_UI_FONT_FAMILY && current.font_family == family && current.font_size == size
    {
        return;
    }
    Theme::update(cx, |theme| {
        theme.font_family = family;
        theme.font_size = size;
    });
}

/// Registers bundled UI/editor fonts and seeds `Theme` font families before `gpui_kit::init`.
///
/// `gpui_component::theme::init` synchronously runs `resolve_default_mono_font` whenever
/// `Theme::mono_font_family` still equals the platform default (`Menlo` / `Consolas` /
/// `DejaVu Sans Mono`), which probes a nonexistent sentinel font
/// (`"gpui-kit-font-that-is-not-installed"`) and triggers a noisy `WARN gpui::text_system`
/// log on every launch. Seeding our bundled families up front skips both startup font probes.
pub fn pre_init(cx: &mut App) {
    crate::assets::ensure_bundled_fonts_registered(cx);
    if !cx.has_global::<Theme>() {
        let mut theme = Theme::default();
        theme.font_family = DEFAULT_UI_FONT_FAMILY.into();
        theme.font_size = px(16.);
        theme.mono_font_family = DEFAULT_EDITOR_FONT_FAMILY.into();
        cx.set_global(theme);
    }
}

/// Loads all GetCat color schemes into `ThemeRegistry` and activates the default scheme.
///
/// Must be called after `gpui_kit::init`. Failures only log and fall back to the default
/// gpui-component theme so the app remains usable.
pub fn install(cx: &mut App) {
    crate::assets::ensure_bundled_fonts_registered(cx);
    if Theme::global(cx).light_theme.name.is_empty() {
        let default_light = ThemeRegistry::global(cx).default_light_theme().clone();
        let default_dark = ThemeRegistry::global(cx).default_dark_theme().clone();
        let theme = Theme::global_mut(cx);
        theme.light_theme = default_light;
        theme.dark_theme = default_dark;
    }
    if !cx.has_global::<EditorFonts>() {
        cx.set_global(EditorFonts {
            default_family: DEFAULT_EDITOR_FONT_FAMILY.into(),
            system_family: OnceCell::new(),
            families: OnceCell::new(),
        });
    }
    if !cx.has_global::<UiFonts>() {
        cx.set_global(UiFonts {
            default_family: DEFAULT_UI_FONT_FAMILY.into(),
            families: OnceCell::new(),
        });
    }

    if let Err(err) = ThemeRegistry::global_mut(cx).load_themes_from_str(THEME_JSON) {
        tracing::error!("Failed to load GetCat themes; keeping default palette: {err}");
        return;
    }

    let theme = Theme::global_mut(cx);
    theme.font_family = DEFAULT_UI_FONT_FAMILY.into();
    theme.font_size = px(16.);
    theme.mono_font_family = DEFAULT_EDITOR_FONT_FAMILY.into();
    // Keep scrollbars visible so wide response lines have a clear horizontal scroll affordance,
    // and stop the caret blink timer after 10 s of inactivity so an idle window stops waking up.
    // Both fields are preserved by `Theme::change` and projected onto `gpui_base::Theme` in one pass.
    theme.scrollbar_mode = ScrollbarMode::Always;
    theme.cursor_blink =
        CursorBlink::blinking(CURSOR_BLINK_INTERVAL).with_idle_timeout(CURSOR_BLINK_IDLE_TIMEOUT);
    apply_color_scheme(ColorScheme::default(), cx);
}

/// Returns the effective color scheme after applying OS high-contrast overrides.
///
/// Preserves the user's preferred scheme in settings so turning off the OS setting restores it.
pub fn effective_color_scheme(
    preferred: ColorScheme,
    follow_system_hc: bool,
    a11y: crate::accessibility::SystemAccessibility,
) -> ColorScheme {
    if follow_system_hc && a11y.increase_contrast {
        ColorScheme::HighContrast
    } else {
        preferred
    }
}

/// Alpha-composites a translucent `fg` over an opaque `bg`, returning an opaque color (`a = 1.0`).
pub fn composite_over(fg: Hsla, bg: Hsla) -> Hsla {
    let f = gpui_kit::Rgba::from(fg);
    let b = gpui_kit::Rgba::from(bg);
    let a = f.a.clamp(0.0, 1.0);
    let out = gpui_kit::Rgba {
        r: f.r * a + b.r * (1.0 - a),
        g: f.g * a + b.g * (1.0 - a),
        b: f.b * a + b.b * (1.0 - a),
        a: 1.0,
    };
    out.into()
}

/// Flattens translucent theme surface colors to opaque equivalents when Reduce Transparency is active.
///
/// Leaves `overlay` semi-transparent (raised to at least 0.60 alpha) so modal dialogs and drawers
/// remain distinguishable from the workspace without hiding context behind a solid wall.
pub(crate) fn apply_accessibility_to_theme(cx: &mut App) {
    if !crate::accessibility::state(cx).reduce_transparency {
        return;
    }
    let theme = Theme::global_mut(cx);
    let bg = theme.colors.background;
    if theme.colors.list_active.a < 1.0 {
        theme.colors.list_active = composite_over(theme.colors.list_active, bg);
    }
    if theme.colors.list_hover.a < 1.0 {
        theme.colors.list_hover = composite_over(theme.colors.list_hover, bg);
    }
    if theme.colors.table_active.a < 1.0 {
        theme.colors.table_active = composite_over(theme.colors.table_active, bg);
    }
    if theme.colors.table_hover.a < 1.0 {
        theme.colors.table_hover = composite_over(theme.colors.table_hover, bg);
    }
    if theme.colors.selection.a < 1.0 {
        theme.colors.selection = composite_over(theme.colors.selection, bg);
    }
    if theme.colors.overlay.a < 0.6 {
        theme.colors.overlay = theme.colors.overlay.alpha(0.6);
    }
}

/// Recomputes and applies the effective color scheme and accessibility surface adjustments
/// from current settings and OS accessibility state.
pub fn refresh_effective_theme(cx: &mut App) {
    let settings = crate::state::settings::current(cx);
    let a11y = crate::accessibility::state(cx);
    let effective = effective_color_scheme(
        settings.color_scheme,
        settings.follow_system_high_contrast,
        a11y,
    );
    apply_color_scheme(effective, cx);
}

/// Switches GetCat's active light/dark theme pair to `scheme` and immediately refreshes the UI.
///
/// Replaces both `light_theme` and `dark_theme` on the global `Theme` so subsequent light/dark
/// toggles and OS appearance sync stay within the chosen color scheme.
pub fn apply_color_scheme(scheme: ColorScheme, cx: &mut App) {
    let spec = scheme_spec(scheme);
    let registry = ThemeRegistry::global(cx);
    let (Some(light), Some(dark)) = (
        registry.themes().get(spec.light_name).cloned(),
        registry.themes().get(spec.dark_name).cloned(),
    ) else {
        tracing::warn!(
            scheme = scheme.as_str(),
            "GetCat color scheme missing from ThemeRegistry"
        );
        return;
    };

    cx.set_global(ActiveColorScheme(scheme));
    let theme = Theme::global_mut(cx);
    theme.light_theme = with_highlight(
        &light,
        HighlightTheme::default_light(),
        spec.light_editor_bg,
    );
    theme.dark_theme = with_highlight(&dark, HighlightTheme::default_dark(), spec.dark_editor_bg);
    let mode = theme.mode;
    Theme::change(mode, None, cx);
    apply_accessibility_to_theme(cx);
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
            assert_eq!(default_family, DEFAULT_EDITOR_FONT_FAMILY);
            cx.set_global(EditorFonts {
                default_family: default_family.clone(),
                system_family: OnceCell::from(SharedString::from("System Mono")),
                families: OnceCell::from(vec!["Example Mono".to_owned()]),
            });

            apply_editor_font(Some("Example Mono"), 17, cx);
            for mode in [ThemeMode::Light, ThemeMode::Dark, ThemeMode::Light] {
                Theme::change(mode, None, cx);
                assert_eq!(cx.theme().mono_font_family, "Example Mono");
                assert_eq!(cx.theme().mono_font_size, px(17.));
            }
            apply_editor_font(Some(SYSTEM_EDITOR_FONT_FAMILY), 14, cx);
            assert_eq!(cx.theme().mono_font_family, "System Mono");
            assert_eq!(cx.theme().mono_font_size, px(14.));
            apply_editor_font(None, 13, cx);
            assert_eq!(cx.theme().mono_font_family, default_family);
            assert_eq!(cx.theme().mono_font_size, px(13.));
        });
    }

    #[gpui_kit::test]
    fn ui_font_defaults_survive_theme_changes_and_can_be_switched(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            install(cx);
            assert_eq!(cx.theme().font_family, DEFAULT_UI_FONT_FAMILY);
            assert_eq!(cx.theme().font_size, px(16.));
            assert_eq!(ui_scale(cx), 1.0);

            apply_ui_font(Some(SYSTEM_UI_FONT_FAMILY), 18, cx);
            assert_eq!(cx.theme().font_family, SYSTEM_UI_FONT_FAMILY);
            assert_eq!(cx.theme().font_size, px(18.));
            assert!((ui_scale(cx) - 18.0 / 16.0).abs() < 1e-5);

            for mode in [ThemeMode::Light, ThemeMode::Dark, ThemeMode::Light] {
                Theme::change(mode, None, cx);
                assert_eq!(cx.theme().font_family, SYSTEM_UI_FONT_FAMILY);
                assert_eq!(cx.theme().font_size, px(18.));
            }

            apply_color_scheme(ColorScheme::Indigo, cx);
            assert_eq!(cx.theme().font_family, SYSTEM_UI_FONT_FAMILY);
            assert_eq!(cx.theme().font_size, px(18.));

            apply_ui_font(None, 16, cx);
            assert_eq!(cx.theme().font_family, DEFAULT_UI_FONT_FAMILY);
            assert_eq!(cx.theme().font_size, px(16.));
        });
    }

    #[gpui_kit::test]
    fn apply_ui_font_validates_single_preference_without_enumerating_all_families(
        cx: &mut TestAppContext,
    ) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            install(cx);

            apply_ui_font(None, 15, cx);
            apply_ui_font(Some("Missing UI Font"), 17, cx);

            assert!(ui_fonts(cx).families.get().is_none());
            assert_eq!(cx.theme().font_family, DEFAULT_UI_FONT_FAMILY);
            assert_eq!(cx.theme().font_size, px(17.));
        });
    }

    struct StubTextSystem;

    impl gpui_kit::PlatformTextSystem for StubTextSystem {
        fn add_fonts(&self, _fonts: Vec<std::borrow::Cow<'static, [u8]>>) -> gpui_kit::Result<()> {
            Ok(())
        }

        fn all_font_names(&self) -> Vec<String> {
            vec![
                ".ZedMono".to_owned(),
                "Good Mono".to_owned(),
                "Broken Dingbats".to_owned(),
            ]
        }

        fn font_id(&self, descriptor: &gpui_kit::Font) -> gpui_kit::Result<gpui_kit::FontId> {
            match descriptor.family.as_ref() {
                ".ZedMono" => Ok(gpui_kit::FontId(0)),
                "Good Mono" => Ok(gpui_kit::FontId(1)),
                other => Err(anyhow::anyhow!("no font found for {other}")),
            }
        }

        fn font_metrics(&self, _font_id: gpui_kit::FontId) -> gpui_kit::FontMetrics {
            gpui_kit::FontMetrics {
                units_per_em: 1000,
                ascent: 800.0,
                descent: -200.0,
                line_gap: 0.0,
                underline_position: -100.0,
                underline_thickness: 50.0,
                cap_height: 700.0,
                x_height: 500.0,
                bounding_box: gpui_kit::Bounds::default(),
            }
        }

        fn typographic_bounds(
            &self,
            _font_id: gpui_kit::FontId,
            _glyph_id: gpui_kit::GlyphId,
        ) -> gpui_kit::Result<gpui_kit::Bounds<f32>> {
            Ok(gpui_kit::Bounds::default())
        }

        fn advance(
            &self,
            _font_id: gpui_kit::FontId,
            _glyph_id: gpui_kit::GlyphId,
        ) -> gpui_kit::Result<gpui_kit::Size<f32>> {
            Ok(gpui_kit::size(600.0, 0.0))
        }

        fn glyph_for_char(
            &self,
            _font_id: gpui_kit::FontId,
            _ch: char,
        ) -> Option<gpui_kit::GlyphId> {
            Some(gpui_kit::GlyphId(1))
        }

        fn glyph_raster_bounds(
            &self,
            _params: &gpui_kit::RenderGlyphParams,
        ) -> gpui_kit::Result<gpui_kit::Bounds<gpui_kit::DevicePixels>> {
            Ok(gpui_kit::Bounds::default())
        }

        fn rasterize_glyph(
            &self,
            _params: &gpui_kit::RenderGlyphParams,
            raster_bounds: gpui_kit::Bounds<gpui_kit::DevicePixels>,
        ) -> gpui_kit::Result<(gpui_kit::Size<gpui_kit::DevicePixels>, Vec<u8>)> {
            Ok((raster_bounds.size, Vec::new()))
        }

        fn layout_line(
            &self,
            _text: &str,
            font_size: gpui_kit::Pixels,
            _runs: &[gpui_kit::FontRun],
        ) -> gpui_kit::LineLayout {
            gpui_kit::LineLayout {
                font_size,
                ..Default::default()
            }
        }

        fn recommended_rendering_mode(
            &self,
            _font_id: gpui_kit::FontId,
            _font_size: gpui_kit::Pixels,
        ) -> gpui_kit::TextRenderingMode {
            gpui_kit::TextRenderingMode::Grayscale
        }
    }

    #[test]
    fn is_monospace_family_rejects_fallback_substitutions() {
        let text = TextSystem::new(Arc::new(StubTextSystem));
        assert!(is_monospace_family(&text, "Good Mono"));
        assert!(!is_monospace_family(&text, "Broken Dingbats"));
    }

    #[gpui_kit::test]
    fn apply_editor_font_validates_single_preference_without_enumerating_all_families(
        cx: &mut TestAppContext,
    ) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            install(cx);

            apply_editor_font(None, 14, cx);
            apply_editor_font(Some("Missing Font"), 15, cx);

            assert!(editor_fonts(cx).families.get().is_none());
            assert_eq!(cx.theme().mono_font_size, px(15.));
        });
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn platform_monospace_families_excludes_symbol_and_proportional_fonts() {
        let families =
            platform_monospace_families().expect("macOS provides CoreText monospace set");
        assert!(families.contains("Menlo"));
        assert!(!families.contains("Helvetica"));
        assert!(!families.contains("Symbol"));
        assert!(!families.contains("Zapf Dingbats"));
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
                assert_eq!(
                    gpui_kit::base::Theme::global(cx).scrollbar.mode(),
                    gpui_kit::base::ScrollbarMode::Always,
                );
            }
        });
    }

    #[gpui_kit::test]
    fn install_configures_cursor_blink_idle_timeout_and_preserves_it(cx: &mut TestAppContext) {
        let expected = CursorBlink::blinking(Duration::from_millis(500))
            .with_idle_timeout(Duration::from_secs(10));
        cx.update(|cx| {
            gpui_kit::init(cx);
            install(cx);
            assert_eq!(Theme::global(cx).cursor_blink, expected);
            assert_eq!(gpui_kit::base::Theme::global(cx).cursor_blink, expected);

            for mode in [ThemeMode::Light, ThemeMode::Dark, ThemeMode::Light] {
                Theme::change(mode, None, cx);
                assert_eq!(Theme::global(cx).cursor_blink, expected);
                assert_eq!(gpui_kit::base::Theme::global(cx).cursor_blink, expected);
            }
        });
    }

    /// Editor highlight background must match each scheme's light/dark card surface.
    #[gpui_kit::test]
    fn editor_highlight_follows_the_theme_mode(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            install(cx);
            for scheme in ColorScheme::ALL {
                apply_color_scheme(scheme, cx);
                let spec = scheme_spec(scheme);
                for (mode, bg) in [
                    (ThemeMode::Dark, spec.dark_editor_bg),
                    (ThemeMode::Light, spec.light_editor_bg),
                    (ThemeMode::Dark, spec.dark_editor_bg),
                ] {
                    Theme::change(mode, None, cx);
                    let highlight = &cx.theme().highlight_theme;
                    assert_eq!(
                        highlight.style.editor_background.map(hex),
                        Some(bg),
                        "{scheme:?} {mode:?}"
                    );
                    assert_eq!(
                        hex(cx.theme().background),
                        bg,
                        "{scheme:?} editor background must match card surface"
                    );
                }
            }
        });
    }

    /// Default scheme anchors (Songyan Ink) plus live switching across all 5 color schemes.
    #[gpui_kit::test]
    fn install_replaces_the_default_palette(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            install(cx);

            Theme::change(ThemeMode::Light, None, cx);
            assert_eq!(hex(cx.theme().background), 0xffffff);
            assert_eq!(hex(cx.theme().foreground), 0x1c1c1b);
            assert_eq!(hex(cx.theme().primary), 0x3b3c3c);
            assert_eq!(hex(cx.theme().sidebar), 0xf2f1ee);
            assert_eq!(hex(cx.theme().title_bar), 0xf2f1ee);
            assert_eq!(hex(cx.theme().border), 0xe4e1db);
            assert_eq!(hex(cx.theme().muted_foreground), 0x5c5a57);

            Theme::change(ThemeMode::Dark, None, cx);
            assert_eq!(hex(cx.theme().background), 0x1d1e1d);
            assert_eq!(hex(cx.theme().foreground), 0xe6e4df);
            assert_eq!(hex(cx.theme().primary), 0xdcdad4);
            assert_eq!(hex(cx.theme().sidebar), 0x151514);
            assert_eq!(hex(cx.theme().title_bar), 0x151514);
            assert_eq!(hex(cx.theme().border), 0x2e2f2d);
            assert_eq!(hex(cx.theme().muted_foreground), 0xa3a09a);
        });
    }

    #[gpui_kit::test]
    fn apply_color_scheme_switches_all_palettes_and_preserves_preferences(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            install(cx);

            let expected = [
                (ColorScheme::Ink, 0x3b3c3c, 0xdcdad4, 0x1d1e1d),
                (ColorScheme::Lake, 0xb0d5df, 0xb0d5df, 0x18272c),
                (ColorScheme::Teal, 0x1f6170, 0x3b7884, 0x18272c),
                (ColorScheme::Slate, 0x495c69, 0x556d7c, 0x1b2229),
                (ColorScheme::Indigo, 0x1661ab, 0x2775b6, 0x1c2938),
                (ColorScheme::Tea, 0x66462a, 0x8a6442, 0x211c18),
                (ColorScheme::Terracotta, 0x854832, 0xa35d44, 0x221b19),
                (ColorScheme::Plum, 0x7e4b52, 0x945a63, 0x221b1e),
                (ColorScheme::Amber, 0x735c38, 0x856b40, 0x201d17),
                (ColorScheme::HighContrast, 0x003d99, 0x7cc4ff, 0x141414),
            ];
            for (scheme, light_pri, dark_pri, dark_bg) in expected {
                apply_color_scheme(scheme, cx);
                Theme::change(ThemeMode::Light, None, cx);
                assert_eq!(hex(cx.theme().primary), light_pri, "{scheme:?} light");
                assert_eq!(Theme::global(cx).scrollbar_mode, ScrollbarMode::Always);

                Theme::change(ThemeMode::Dark, None, cx);
                assert_eq!(hex(cx.theme().primary), dark_pri, "{scheme:?} dark");
                assert_eq!(hex(cx.theme().background), dark_bg, "{scheme:?} dark bg");
                assert_eq!(Theme::global(cx).scrollbar_mode, ScrollbarMode::Always);
            }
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

    /// Selection must remain clearly visible after the 30% alpha cap across all 5 color schemes.
    #[gpui_kit::test]
    fn selection_stays_visible_after_the_alpha_cap(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            install(cx);

            let cases = [
                (ColorScheme::Ink, 0x6a6e70, 0xd2d4d4, 0x8c8f91, 0x3e4040),
                (ColorScheme::Lake, 0x126e82, 0xb8d4da, 0x7cabb1, 0x364f54),
                (ColorScheme::Teal, 0x126e82, 0xb8d4da, 0x648e93, 0x2f464b),
                (ColorScheme::Slate, 0x5e7987, 0xcfd7db, 0x5e7987, 0x2f3c45),
                (ColorScheme::Indigo, 0x1661ab, 0xb9d0e6, 0x4b9cd3, 0x2a4c66),
                (ColorScheme::Tea, 0x826346, 0xdad0c8, 0x9c7a58, 0x46382b),
                (
                    ColorScheme::Terracotta,
                    0x9e5e46,
                    0xe2cfc8,
                    0xa8674f,
                    0x4a3229,
                ),
                (ColorScheme::Plum, 0x8e5e65, 0xddcfd1, 0x9c6972, 0x473237),
                (ColorScheme::Amber, 0x8b734c, 0xdcd5c9, 0x967f52, 0x433a29),
                (
                    ColorScheme::HighContrast,
                    0x003d99,
                    0xb2c5e0,
                    0x7cc4ff,
                    0x33495a,
                ),
            ];
            for (scheme, light_src, light_blend, dark_src, dark_blend) in cases {
                apply_color_scheme(scheme, cx);
                let spec = scheme_spec(scheme);

                Theme::change(ThemeMode::Light, None, cx);
                assert_eq!(hex(cx.theme().selection), light_src, "{scheme:?} light src");
                assert_close(
                    over(cx.theme().selection, spec.light_editor_bg),
                    light_blend,
                );

                Theme::change(ThemeMode::Dark, None, cx);
                assert_eq!(hex(cx.theme().selection), dark_src, "{scheme:?} dark src");
                assert_close(over(cx.theme().selection, spec.dark_editor_bg), dark_blend);
            }
        });
    }

    /// Timeline phase bars read `chart_1..5`; each color scheme must supply its own
    /// coordinated chart scale so switching schemes updates the timing bar instead of
    /// falling back to gpui-component's default blue scale.
    #[gpui_kit::test]
    fn timeline_chart_colors_follow_active_color_scheme(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            install(cx);

            let expected = [
                (
                    ColorScheme::Ink,
                    [0xb5b2aa, 0x94918a, 0x72706b, 0x52514e, 0x333332],
                    [0x525350, 0x6e6f6b, 0x8d8d87, 0xb0afa8, 0xd6d4cd],
                ),
                (
                    ColorScheme::Lake,
                    [0xb0d5df, 0x8abcd1, 0x648e93, 0x3b818c, 0x134857],
                    [0x2d5863, 0x477b86, 0x649aa3, 0x8abcd1, 0xb0d5df],
                ),
                (
                    ColorScheme::Teal,
                    [0xb0d5df, 0x8abcd1, 0x648e93, 0x3b818c, 0x134857],
                    [0x2d5863, 0x477b86, 0x649aa3, 0x8abcd1, 0xb0d5df],
                ),
                (
                    ColorScheme::Slate,
                    [0xbaccd9, 0x8fb2c9, 0x6e8fa3, 0x556d7c, 0x3a4b57],
                    [0x384c5c, 0x4f697c, 0x6d8ba0, 0x8fb2c9, 0xbaccd9],
                ),
                (
                    ColorScheme::Indigo,
                    [0x93b5cf, 0x6c9bca, 0x4b9cd3, 0x2775b6, 0x1661ab],
                    [0x1e4a73, 0x2775b6, 0x4b9cd3, 0x7ec0ee, 0xb2d6f0],
                ),
                (
                    ColorScheme::Tea,
                    [0xd4c4b7, 0xb89f87, 0x997c5e, 0x7a5a3d, 0x5d3d21],
                    [0x4f3d2d, 0x6e533c, 0x8f6e50, 0xb08e6d, 0xd1b392],
                ),
                (
                    ColorScheme::Terracotta,
                    [0xdec0b4, 0xc79886, 0xad725b, 0x91543d, 0x713825],
                    [0x573529, 0x784838, 0x9c604b, 0xbd7e67, 0xdba38d],
                ),
                (
                    ColorScheme::Plum,
                    [0xdbbfc3, 0xc299a0, 0xa6747d, 0x87545d, 0x633840],
                    [0x523238, 0x70444c, 0x915d66, 0xb37e87, 0xd4a5ad],
                ),
                (
                    ColorScheme::Amber,
                    [0xd8ccb4, 0xbfb08f, 0xa18e67, 0x826b48, 0x5e4b2d],
                    [0x4d422c, 0x6b5b3c, 0x8c774f, 0xad966b, 0xcfba8f],
                ),
                (
                    ColorScheme::HighContrast,
                    [0x003d99, 0x006644, 0x7a4100, 0x6b21a8, 0xa80000],
                    [0x7cc4ff, 0x56d364, 0xffd33d, 0xd2a8ff, 0xff7b72],
                ),
            ];

            for (scheme, light_charts, dark_charts) in expected {
                apply_color_scheme(scheme, cx);
                for (mode, want) in [
                    (ThemeMode::Light, light_charts),
                    (ThemeMode::Dark, dark_charts),
                ] {
                    Theme::change(mode, None, cx);
                    let t = cx.theme();
                    let actual = [
                        hex(t.chart_1),
                        hex(t.chart_2),
                        hex(t.chart_3),
                        hex(t.chart_4),
                        hex(t.chart_5),
                    ];
                    for (got, exp) in actual.into_iter().zip(want) {
                        assert_close(got, exp);
                    }
                }
            }
        });
    }

    #[gpui_kit::test]
    fn high_contrast_uses_dedicated_aaa_badge_palette(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            install(cx);

            apply_color_scheme(ColorScheme::HighContrast, cx);
            Theme::change(ThemeMode::Light, None, cx);
            assert_eq!(hex(palette(cx).method(Method::Get)), 0x005742);
            assert_eq!(hex(palette(cx).method(Method::Delete)), 0x8f1005);

            Theme::change(ThemeMode::Dark, None, cx);
            assert_eq!(hex(palette(cx).method(Method::Get)), 0x63e6be);
            assert_eq!(hex(palette(cx).method(Method::Delete)), 0xff8787);

            // Switching back to a standard scheme restores the standard badge palette.
            apply_color_scheme(ColorScheme::Ink, cx);
            Theme::change(ThemeMode::Light, None, cx);
            assert_eq!(hex(palette(cx).method(Method::Get)), 0x007762);
        });
    }

    #[gpui_kit::test]
    fn system_increase_contrast_and_reduce_transparency_affect_theme(cx: &mut TestAppContext) {
        use crate::accessibility::{self, SystemAccessibility};
        use crate::state::settings;

        cx.update(|cx| {
            gpui_kit::init(cx);
            install(cx);
            settings::install(cx, None);
            settings::update(cx, |s| {
                s.color_scheme = ColorScheme::Indigo;
                s.follow_system_high_contrast = true;
            });

            // Normal mode keeps user's chosen Indigo scheme.
            accessibility::apply_snapshot(SystemAccessibility::default(), cx);
            Theme::change(ThemeMode::Light, None, cx);
            assert_eq!(hex(palette(cx).method(Method::Get)), 0x007762);

            // System Increase Contrast switches effective palette to HighContrast while preserving setting.
            accessibility::apply_snapshot(
                SystemAccessibility {
                    increase_contrast: true,
                    ..Default::default()
                },
                cx,
            );
            assert_eq!(settings::current(cx).color_scheme, ColorScheme::Indigo);
            assert_eq!(hex(palette(cx).method(Method::Get)), 0x005742);

            // Disabling follow_system_high_contrast restores Indigo even while OS HC is still on.
            settings::update(cx, |s| s.follow_system_high_contrast = false);
            assert_eq!(hex(palette(cx).method(Method::Get)), 0x007762);

            // Re-enabling follow restores HighContrast; turning OS HC off restores Indigo.
            settings::update(cx, |s| s.follow_system_high_contrast = true);
            assert_eq!(hex(palette(cx).method(Method::Get)), 0x005742);
            accessibility::apply_snapshot(SystemAccessibility::default(), cx);
            assert_eq!(hex(palette(cx).method(Method::Get)), 0x007762);

            // Reduce Transparency flattens translucent surface colors to opaque (a == 1.0)
            // while keeping `overlay` usable as a scrim.
            accessibility::apply_snapshot(
                SystemAccessibility {
                    reduce_transparency: true,
                    ..Default::default()
                },
                cx,
            );
            assert_eq!(cx.theme().list_active.a, 1.0);
            assert_eq!(cx.theme().list_hover.a, 1.0);
            assert_eq!(cx.theme().table_active.a, 1.0);
            assert_eq!(cx.theme().table_hover.a, 1.0);
            assert_eq!(cx.theme().selection.a, 1.0);
            assert!(cx.theme().overlay.a >= 0.6 && cx.theme().overlay.a < 1.0);

            // Restore defaults.
            accessibility::apply_snapshot(SystemAccessibility::default(), cx);
        });
    }

    #[test]
    fn detect_system_mono_family_never_probes_missing_fonts() {
        let text = TextSystem::new(Arc::new(StubTextSystem));
        // StubTextSystem does not advertise any platform default monospace candidate, so detection
        // must fall back cleanly to our bundled editor font without resolving missing families.
        assert_eq!(
            detect_system_mono_family(&text),
            SharedString::from(DEFAULT_EDITOR_FONT_FAMILY)
        );
    }

    #[gpui_kit::test]
    fn pre_init_before_gpui_kit_init_preserves_bundled_fonts_and_themes(cx: &mut TestAppContext) {
        cx.update(|cx| {
            pre_init(cx);
            assert_eq!(cx.theme().font_family, DEFAULT_UI_FONT_FAMILY);
            assert_eq!(cx.theme().mono_font_family, DEFAULT_EDITOR_FONT_FAMILY);

            gpui_kit::init(cx);
            assert_eq!(cx.theme().font_family, DEFAULT_UI_FONT_FAMILY);
            assert_eq!(cx.theme().mono_font_family, DEFAULT_EDITOR_FONT_FAMILY);

            install(cx);
            assert_eq!(cx.theme().font_family, DEFAULT_UI_FONT_FAMILY);
            assert_eq!(cx.theme().mono_font_family, DEFAULT_EDITOR_FONT_FAMILY);
            assert!(!cx.theme().light_theme.name.is_empty());
            assert!(!cx.theme().dark_theme.name.is_empty());

            // Switching to System Monospace resolves lazily without panicking.
            apply_editor_font(Some(SYSTEM_EDITOR_FONT_FAMILY), 14, cx);
            assert_eq!(cx.theme().mono_font_size, px(14.));
            assert!(!cx.theme().mono_font_family.is_empty());
        });
    }
}
