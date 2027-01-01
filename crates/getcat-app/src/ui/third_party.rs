//! 应用开源许可证原文与第三方组件清单子视图（供「设置 → 关于」使用）。
//!
//! 仓库根目录的 `LICENSE` 与 `THIRD-PARTY.md` 在编译期嵌入，离线即可查阅。

use std::sync::{Arc, OnceLock};

use gpui_kit::base::SelectableText;
use gpui_kit::component::{
    ActiveTheme, IconName, Sizable,
    button::{Button, ButtonVariants},
    clipboard::Clipboard,
    h_flex,
    input::{Input, InputState},
    scroll::Scrollbar,
    tooltip::Tooltip,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, ClickEvent, Entity, FontWeight, InteractiveElement, IntoElement,
    ParentElement, Role, ScrollHandle, SharedString, StatefulInteractiveElement as _, Styled,
    UniformListScrollHandle, Window, div, px, uniform_list,
};

use crate::i18n::tr;
use crate::ui::settings_dialog::SCROLLBAR_RIGHT_RESERVE;

/// Apache License 2.0 原文。
pub const APP_LICENSE_TEXT: &str = include_str!("../../../../LICENSE");
/// 由 `scripts/gen-third-party.py` 生成的第三方依赖清单。
const THIRD_PARTY_MD: &str = include_str!("../../../../THIRD-PARTY.md");

const THIRD_PARTY_ROW_HEIGHT: f32 = 46.;

/// 单条第三方依赖信息。
#[derive(Debug, Clone)]
pub struct ThirdPartyEntry {
    pub name: SharedString,
    pub version: SharedString,
    pub license: SharedString,
    pub repo_url: Option<SharedString>,
    pub note: Option<SharedString>,
}

/// 全量第三方依赖目录。
pub struct ThirdPartyCatalog {
    pub entries: Vec<ThirdPartyEntry>,
}

impl ThirdPartyCatalog {
    /// 按包名、许可证或备注做大小写不敏感的子串过滤，返回命中条目下标。
    pub fn filter(&self, query: &str) -> Vec<usize> {
        let needle = query.trim().to_ascii_lowercase();
        if needle.is_empty() {
            return (0..self.entries.len()).collect();
        }
        self.entries
            .iter()
            .enumerate()
            .filter_map(|(ix, entry)| {
                let hit = entry.name.to_ascii_lowercase().contains(&needle)
                    || entry.license.to_ascii_lowercase().contains(&needle)
                    || entry
                        .note
                        .as_ref()
                        .is_some_and(|n| n.to_ascii_lowercase().contains(&needle));
                hit.then_some(ix)
            })
            .collect()
    }
}

/// 解析嵌入的 `THIRD-PARTY.md` 并缓存。
pub fn catalog() -> &'static ThirdPartyCatalog {
    static CATALOG: OnceLock<ThirdPartyCatalog> = OnceLock::new();
    CATALOG.get_or_init(|| parse_catalog(THIRD_PARTY_MD))
}

fn parse_markdown_link_url(cell: &str) -> Option<SharedString> {
    let trimmed = cell.trim();
    let start = trimmed.find("](")?;
    let rest = &trimmed[start + 2..];
    let end = rest.rfind(')')?;
    let url = rest[..end].trim();
    (!url.is_empty()).then(|| SharedString::from(url.to_string()))
}

fn parse_catalog(markdown: &str) -> ThirdPartyCatalog {
    let mut entries = Vec::new();
    let mut current_license: SharedString = SharedString::from("");

    for raw in markdown.lines() {
        let line = raw.trim();
        if let Some(heading) = line.strip_prefix("### ") {
            current_license = SharedString::from(heading.trim().to_string());
            continue;
        }
        if !line.starts_with("| `") {
            continue;
        }
        let cols: Vec<&str> = line.split('|').collect();
        if cols.len() < 5 {
            continue;
        }
        let name = cols[1].trim().trim_matches('`').trim();
        let version = cols[2].trim();
        let repo_url = parse_markdown_link_url(cols[3]);
        let note_raw = cols[4].trim();
        let note = (!note_raw.is_empty()).then(|| SharedString::from(note_raw.to_string()));
        if name.is_empty() {
            continue;
        }
        entries.push(ThirdPartyEntry {
            name: SharedString::from(name.to_string()),
            version: SharedString::from(version.to_string()),
            license: current_license.clone(),
            repo_url,
            note,
        });
    }

    entries.sort_by(|a, b| {
        a.name
            .to_ascii_lowercase()
            .cmp(&b.name.to_ascii_lowercase())
            .then_with(|| a.version.cmp(&b.version))
    });

    ThirdPartyCatalog { entries }
}

fn subview_back_button(on_back: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> Button {
    Button::new("settings-about-back")
        .ghost()
        .xsmall()
        .icon(IconName::ArrowLeft)
        .label(tr!("settings.back_to_about"))
        .accessibility_label(tr!("settings.back_to_about"))
        .on_click(on_back)
}

/// 展示项目本身的 Apache License 2.0 原文。
pub fn render_app_license_view(
    scroll: &ScrollHandle,
    on_back: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    cx: &App,
) -> AnyElement {
    let border = cx.theme().border;
    let muted = cx.theme().muted_foreground;
    let pad_x = px(20. * crate::theme::ui_scale(cx));

    v_flex()
        .size_full()
        .min_w_0()
        .min_h_0()
        .child(
            h_flex()
                .flex_none()
                .w_full()
                .px_4()
                .py_2p5()
                .gap_3()
                .items_center()
                .justify_between()
                .border_b_1()
                .border_color(border)
                .child(
                    h_flex()
                        .min_w_0()
                        .gap_2()
                        .items_center()
                        .child(subview_back_button(on_back))
                        .child(div().w(px(1.)).h(px(14.)).bg(border))
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child("Apache License 2.0"),
                        ),
                )
                .child(
                    Clipboard::new("copy-app-license")
                        .value(APP_LICENSE_TEXT)
                        .tooltip(tr!("settings.copy_license")),
                ),
        )
        .child(
            div()
                .relative()
                .flex_1()
                .min_w_0()
                .min_h_0()
                .child(
                    div()
                        .id("app-license-scroll")
                        .role(Role::Group)
                        .aria_label("Apache License 2.0")
                        .size_full()
                        .min_w_0()
                        .overflow_y_scroll()
                        .track_scroll(scroll)
                        .pl(pad_x)
                        .pr(pad_x + px(SCROLLBAR_RIGHT_RESERVE))
                        .py_4()
                        .font_family(cx.theme().mono_font_family.clone())
                        .text_xs()
                        .text_color(muted)
                        .child(SelectableText::new("app-license-text", APP_LICENSE_TEXT)),
                )
                .child(Scrollbar::vertical(scroll)),
        )
        .into_any_element()
}

/// 展示所有第三方依赖的虚拟化可搜索列表。
pub fn render_third_party_view(
    search: &Entity<InputState>,
    indices: Arc<[usize]>,
    scroll: &UniformListScrollHandle,
    on_back: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    cx: &App,
) -> AnyElement {
    let cat = catalog();
    let shown = indices.len();
    let total = cat.entries.len();

    let border = cx.theme().border;
    let muted = cx.theme().muted_foreground;
    let secondary = cx.theme().secondary;
    let radius = cx.theme().radius;
    let mono = cx.theme().mono_font_family.clone();

    let list_body = if indices.is_empty() {
        div()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .text_sm()
            .text_color(muted)
            .child(tr!("settings.third_party_empty"))
            .into_any_element()
    } else {
        let indices_for_list = indices.clone();
        let mono_for_list = mono.clone();
        let row_height = (THIRD_PARTY_ROW_HEIGHT * crate::theme::ui_scale(cx)).round();
        let row_pad_x = px(16. * crate::theme::ui_scale(cx));
        let list = uniform_list("third-party-list", shown, move |range, _window, _cx| {
            range
                .map(|row_ix| {
                    let entry = &cat.entries[indices_for_list[row_ix]];
                    let license = entry.license.clone();
                    let license_tip = entry.license.clone();
                    let repo_url = entry.repo_url.clone();
                    h_flex()
                        .id(("tp-row", row_ix))
                        .w_full()
                        .h(px(row_height))
                        .pl(row_pad_x)
                        .pr(row_pad_x + px(SCROLLBAR_RIGHT_RESERVE))
                        .gap_3()
                        .items_center()
                        .justify_between()
                        .border_b_1()
                        .border_color(border.opacity(0.6))
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .gap_0p5()
                                .child(
                                    h_flex()
                                        .min_w_0()
                                        .gap_2()
                                        .items_baseline()
                                        .font_family(mono_for_list.clone())
                                        .text_xs()
                                        .child(
                                            div().font_weight(FontWeight::MEDIUM).child(
                                                SelectableText::new(
                                                    ("tp-name", row_ix),
                                                    entry.name.clone(),
                                                )
                                                .document_order(row_ix as u64 * 2),
                                            ),
                                        )
                                        .child(
                                            div().text_color(muted).child(
                                                SelectableText::new(
                                                    ("tp-ver", row_ix),
                                                    entry.version.clone(),
                                                )
                                                .document_order(row_ix as u64 * 2 + 1),
                                            ),
                                        ),
                                )
                                .when_some(entry.note.clone(), |v, note| {
                                    v.child(
                                        div()
                                            .min_w_0()
                                            .truncate()
                                            .text_xs()
                                            .text_color(muted)
                                            .child(note),
                                    )
                                }),
                        )
                        .child(
                            h_flex()
                                .flex_none()
                                .gap_1p5()
                                .items_center()
                                .child(
                                    div()
                                        .id(("tp-lic", row_ix))
                                        .max_w(px(210.))
                                        .truncate()
                                        .px_2()
                                        .py_0p5()
                                        .rounded(radius)
                                        .border_1()
                                        .border_color(border)
                                        .bg(secondary)
                                        .text_xs()
                                        .text_color(muted)
                                        .tooltip(move |window, cx| {
                                            Tooltip::new(license_tip.clone()).build(window, cx)
                                        })
                                        .child(license),
                                )
                                .when_some(repo_url, |h, url| {
                                    let tip = url.clone();
                                    h.child(
                                        Button::new(("tp-repo", row_ix))
                                            .ghost()
                                            .xsmall()
                                            .icon(IconName::ExternalLink)
                                            .accessibility_label(tr!("settings.open_repository"))
                                            .tooltip(tip)
                                            .on_click(move |_, _, cx| cx.open_url(&url)),
                                    )
                                }),
                        )
                })
                .collect::<Vec<_>>()
        })
        .size_full()
        .track_scroll(scroll);

        div()
            .relative()
            .size_full()
            .min_w_0()
            .min_h_0()
            .child(list)
            .child(Scrollbar::vertical(scroll))
            .into_any_element()
    };

    v_flex()
        .size_full()
        .min_w_0()
        .min_h_0()
        .child(
            h_flex()
                .flex_none()
                .w_full()
                .px_4()
                .py_2p5()
                .gap_3()
                .items_center()
                .justify_between()
                .border_b_1()
                .border_color(border)
                .child(
                    h_flex()
                        .min_w_0()
                        .gap_2()
                        .items_center()
                        .child(subview_back_button(on_back))
                        .child(div().w(px(1.)).h(px(14.)).bg(border))
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(tr!("settings.third_party_components")),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(muted)
                                .child(format!("{shown} / {total}")),
                        ),
                )
                .child(
                    Input::new(search)
                        .small()
                        .w(px(210.))
                        .prefix(IconName::Search)
                        .aria_label(tr!("settings.third_party_search")),
                ),
        )
        .child(div().flex_1().min_w_0().min_h_0().child(list_body))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_license_and_third_party_catalog_are_populated() {
        assert!(APP_LICENSE_TEXT.contains("Apache License"));
        assert!(APP_LICENSE_TEXT.contains("Version 2.0"));

        let cat = catalog();
        assert!(
            cat.entries.len() > 100,
            "expected hundreds of dependencies, got {}",
            cat.entries.len()
        );
        let distinct_licenses: std::collections::BTreeSet<&str> =
            cat.entries.iter().map(|e| e.license.as_ref()).collect();
        assert!(distinct_licenses.len() > 5);

        let gpui_kit = cat
            .entries
            .iter()
            .find(|e| e.name.as_ref() == "gpui-kit")
            .expect("gpui-kit should be listed in THIRD-PARTY.md");
        assert!(!gpui_kit.version.is_empty());
        assert!(!gpui_kit.license.is_empty());

        let option_ext = cat
            .entries
            .iter()
            .find(|e| e.name.as_ref() == "option-ext")
            .expect("option-ext should be listed in THIRD-PARTY.md");
        assert!(option_ext.note.is_some());

        for font_name in ["Inter", "JetBrains Mono NL"] {
            let font = cat
                .entries
                .iter()
                .find(|e| e.name.as_ref() == font_name)
                .unwrap_or_else(|| panic!("{font_name} should be listed in THIRD-PARTY.md"));
            assert_eq!(font.license.as_ref(), "OFL-1.1");
        }

        let filtered = cat.filter("gpui-kit");
        assert!(!filtered.is_empty());
        assert!(filtered.len() < cat.entries.len());
    }
}
