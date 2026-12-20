//! Redesigned sidebar Templates & Examples drawer: search box, category filter chips,
//! collapsible group headers, card-style template entries with protocol badges and feature
//! tags, context menu actions, and a real vertical scrollbar.

use gpui_kit::component::{
    ActiveTheme, Icon, IconName, Sizable,
    button::Button,
    h_flex,
    input::Input,
    menu::{ContextMenuExt as _, PopupMenuItem},
    scroll::Scrollbar,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::i18n::tr;
use crate::state::workspace::Workspace;
use crate::templates::{self, RequestTemplate, TemplateCategory, TemplateTag};
use crate::theme::accent_foreground;
use crate::ui::badge_color;

fn category_icon(category: TemplateCategory) -> Icon {
    match category {
        TemplateCategory::Features => Icon::new(gpui_kit::assets::IconName::SlidersHorizontal),
        TemplateCategory::Ai => Icon::new(IconName::Star),
        TemplateCategory::ApiRpc => Icon::new(IconName::Globe),
        TemplateCategory::Mcp => Icon::new(gpui_kit::assets::IconName::Layers),
        TemplateCategory::Realtime => Icon::new(IconName::Play),
        TemplateCategory::Diagnostics => Icon::new(IconName::SquareTerminal),
    }
}

impl Workspace {
    /// Sidebar Templates drawer body: fixed search + category chips above a scrollable card list.
    pub(crate) fn render_templates_panel(&self, cx: &mut Context<Self>) -> AnyElement {
        let query = self.templates_query(cx);
        let has_query = !query.trim().is_empty();
        let selected_cat = self.templates_category();
        let filtered = templates::filter(selected_cat, &query);
        let auto_expand = has_query || selected_cat.is_some();

        let muted = cx.theme().muted_foreground;
        let weak = cx.entity().downgrade();

        let search = div().flex_none().px_2().pb_1p5().child(
            Input::new(&self.templates_search)
                .small()
                .cleanable(true)
                .prefix(Icon::new(IconName::Search).size_4().text_color(muted))
                .aria_label(tr!("sidebar.templates.search_aria")),
        );

        let chips = self.render_template_category_chips(selected_cat, cx);

        if filtered.is_empty() {
            let empty_ws = weak.clone();
            return v_flex()
                .flex_1()
                .min_h_0()
                .child(search)
                .child(chips)
                .child(
                    v_flex()
                        .id("templates-empty")
                        .flex_1()
                        .items_center()
                        .justify_center()
                        .gap_2()
                        .px_4()
                        .text_center()
                        .child(Icon::new(IconName::Search).size_5().text_color(muted))
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(cx.theme().foreground)
                                .child(tr!("sidebar.templates.empty_title")),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(muted)
                                .child(tr!("sidebar.templates.empty_hint")),
                        )
                        .child(
                            Button::new("templates-clear-filter")
                                .outline()
                                .small()
                                .label(tr!("sidebar.templates.clear_filter"))
                                .accessibility_label(tr!("sidebar.templates.clear_filter"))
                                .on_click(move |_, window, cx| {
                                    if let Some(ws) = empty_ws.upgrade() {
                                        ws.update(cx, |ws, cx| {
                                            ws.clear_templates_filter(window, cx)
                                        });
                                    }
                                }),
                        ),
                )
                .into_any_element();
        }

        let mut sections: Vec<AnyElement> = Vec::new();
        for cat in TemplateCategory::ALL {
            let group_items: Vec<(usize, &'static RequestTemplate)> = filtered
                .iter()
                .copied()
                .filter(|(_, t)| t.category == cat)
                .collect();
            if group_items.is_empty() {
                continue;
            }
            let expanded = auto_expand || !self.is_template_category_collapsed(cat);
            let group_label = cat.label();
            let count = group_items.len();
            let toggle_ws = weak.clone();
            let header = h_flex()
                .id(("template-group", cat as usize))
                .w_full()
                .px_1p5()
                .py_1()
                .gap_1p5()
                .items_center()
                .rounded(cx.theme().radius)
                .cursor_pointer()
                .hover(|s| s.bg(cx.theme().list_hover))
                .aria_label(tr!(
                    "sidebar.templates.group_toggle_aria",
                    name = group_label.clone()
                ))
                .on_click(move |_, _, cx| {
                    if let Some(ws) = toggle_ws.upgrade() {
                        ws.update(cx, |ws, cx| {
                            if !auto_expand {
                                ws.toggle_template_category(cat, cx);
                            }
                        });
                    }
                })
                .child(
                    Icon::new(if expanded {
                        IconName::ChevronDown
                    } else {
                        IconName::ChevronRight
                    })
                    .size_3p5()
                    .flex_none()
                    .text_color(muted),
                )
                .child(category_icon(cat).size_3p5().flex_none().text_color(muted))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(muted)
                        .truncate()
                        .child(group_label),
                )
                .child(
                    div()
                        .flex_none()
                        .px_1p5()
                        .rounded_full()
                        .bg(cx.theme().secondary)
                        .text_color(muted)
                        .text_size(px(11.))
                        .child(count.to_string()),
                );

            let mut group_col = v_flex().w_full().gap_1p5().child(header);
            if expanded {
                for (global_ix, template) in group_items {
                    group_col = group_col.child(self.render_template_card(global_ix, template, cx));
                }
            }
            sections.push(group_col.into_any_element());
        }

        v_flex()
            .flex_1()
            .min_h_0()
            .child(search)
            .child(chips)
            .child(
                div()
                    .id("templates")
                    .debug_selector(|| "templates-viewport".into())
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .child(
                        div()
                            .id("templates-scroll")
                            .size_full()
                            .overflow_y_scroll()
                            .track_scroll(self.templates_scroll())
                            .child(
                                v_flex()
                                    .w_full()
                                    .min_w_0()
                                    .pl_2()
                                    .pr_4()
                                    .pb_3()
                                    .gap_2p5()
                                    .children(sections),
                            ),
                    )
                    .child(Scrollbar::vertical(self.templates_scroll())),
            )
            .into_any_element()
    }

    fn render_template_category_chips(
        &self,
        selected: Option<TemplateCategory>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let weak = cx.entity().downgrade();
        let all_active = selected.is_none();

        let mut row = h_flex()
            .flex_none()
            .flex_wrap()
            .px_2()
            .pb_2()
            .gap_1()
            .child(render_category_chip(
                ElementId::from("template-cat-all"),
                tr!("sidebar.templates.filter_all"),
                all_active,
                None,
                weak.clone(),
                cx,
            ));

        for cat in TemplateCategory::ALL {
            row = row.child(render_category_chip(
                ElementId::from(("template-cat", cat as usize)),
                cat.label(),
                selected == Some(cat),
                Some(cat),
                weak.clone(),
                cx,
            ));
        }

        row.into_any_element()
    }

    fn render_template_card(
        &self,
        global_ix: usize,
        template: &'static RequestTemplate,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = template.id;
        let name = template.display_name();
        let description = template.description();
        let badge_fg = badge_color(template.badge, cx);
        let badge_label = template.badge_label();
        let border = cx.theme().border;
        let card_bg = cx.theme().group_box;
        let hover_bg = cx.theme().list_hover;
        let primary = cx.theme().primary;
        let muted = cx.theme().muted_foreground;
        let fg = cx.theme().foreground;
        let radius = cx.theme().radius;
        let radius_lg = cx.theme().radius_lg;

        let open_ws = cx.entity().downgrade();
        let menu_ws = cx.entity().downgrade();
        let variant_summary: SharedString = template
            .tags
            .iter()
            .map(|t| t.label().to_string())
            .collect::<Vec<_>>()
            .join(" · ")
            .into();

        let tags: Vec<AnyElement> = template
            .tags
            .iter()
            .map(|&tag| render_tag_pill(tag, cx))
            .collect();

        v_flex()
            .id(("template-row", global_ix))
            .debug_selector(move || format!("template-card-{id}"))
            .w_full()
            .px_2p5()
            .py_2()
            .gap_1()
            .rounded(radius_lg)
            .border_1()
            .border_color(border.opacity(0.65))
            .bg(card_bg)
            .cursor_pointer()
            .hover(move |s| s.bg(hover_bg).border_color(primary.opacity(0.35)))
            .aria_label(tr!(
                "sidebar.templates.row_aria",
                name = name.clone(),
                variant = variant_summary
            ))
            .on_click(move |_, window, cx| {
                if let Some(ws) = open_ws.upgrade() {
                    ws.update(cx, |ws, cx| ws.open_template(id, window, cx));
                }
            })
            .context_menu(move |menu, _, _| {
                let open_new = menu_ws.clone();
                let save_as = menu_ws.clone();
                let url = template.draft().url;
                let has_url = !url.is_empty();
                menu.item(
                    PopupMenuItem::new(tr!("sidebar.templates.open_new_tab")).on_click(
                        move |_, window, cx| {
                            if let Some(ws) = open_new.upgrade() {
                                ws.update(cx, |ws, cx| ws.open_template(id, window, cx));
                            }
                        },
                    ),
                )
                .item(
                    PopupMenuItem::new(tr!("sidebar.templates.save_to_collection")).on_click(
                        move |_, window, cx| {
                            if let Some(ws) = save_as.upgrade() {
                                ws.update(cx, |ws, cx| ws.open_template_and_save(id, window, cx));
                            }
                        },
                    ),
                )
                .when(has_url, |m| {
                    m.separator().item(
                        PopupMenuItem::new(tr!("sidebar.templates.copy_url")).on_click(
                            move |_, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(url.clone()));
                            },
                        ),
                    )
                })
            })
            .child(
                h_flex()
                    .w_full()
                    .gap_2()
                    .items_center()
                    .child(
                        div()
                            .flex_none()
                            .px_1p5()
                            .py_0p5()
                            .rounded(radius)
                            .bg(badge_fg.opacity(0.12))
                            .text_color(badge_fg)
                            .text_size(px(11.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(badge_label),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(fg)
                            .truncate()
                            .child(name),
                    )
                    .child(
                        Icon::new(IconName::Plus)
                            .size_3p5()
                            .flex_none()
                            .text_color(muted.opacity(0.7)),
                    ),
            )
            .child(
                div()
                    .w_full()
                    .text_xs()
                    .text_color(muted)
                    .child(description),
            )
            .when(!tags.is_empty(), |col| {
                col.child(
                    h_flex()
                        .w_full()
                        .flex_wrap()
                        .gap_1()
                        .pt_0p5()
                        .children(tags),
                )
            })
            .into_any_element()
    }
}

fn render_category_chip(
    id: ElementId,
    label: SharedString,
    active: bool,
    category: Option<TemplateCategory>,
    weak: WeakEntity<Workspace>,
    cx: &App,
) -> AnyElement {
    let accent = accent_foreground(cx);
    let primary = cx.theme().primary;
    let secondary = cx.theme().secondary;
    let muted = cx.theme().muted_foreground;
    let hover_bg = cx.theme().list_hover;
    div()
        .id(id)
        .flex_none()
        .px_2()
        .py_0p5()
        .rounded_full()
        .border_1()
        .text_xs()
        .cursor_pointer()
        .aria_label(tr!("sidebar.templates.filter_aria", name = label.clone()))
        .when(active, |d| {
            d.bg(primary.opacity(0.14))
                .border_color(primary.opacity(0.35))
                .text_color(accent)
                .font_weight(FontWeight::MEDIUM)
        })
        .when(!active, |d| {
            d.bg(secondary.opacity(0.55))
                .border_color(transparent_black())
                .text_color(muted)
                .hover(move |s| s.bg(hover_bg))
        })
        .on_click(move |_, _, cx| {
            if let Some(ws) = weak.upgrade() {
                ws.update(cx, |ws, cx| ws.set_templates_category(category, cx));
            }
        })
        .child(label)
        .into_any_element()
}

fn render_tag_pill(tag: TemplateTag, cx: &App) -> AnyElement {
    let (bg, fg) = if tag.is_requirement() {
        (cx.theme().warning.opacity(0.12), cx.theme().warning)
    } else {
        (cx.theme().secondary, cx.theme().muted_foreground)
    };
    div()
        .flex_none()
        .px_1p5()
        .py_0p5()
        .rounded(cx.theme().radius)
        .bg(bg)
        .text_color(fg)
        .text_size(px(11.))
        .child(tag.label())
        .into_any_element()
}
