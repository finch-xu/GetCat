//! 请求面板：Params / Auth / Headers / Body / Ops 五段。

use std::rc::Rc;

use getcat_core::folders::effective::{
    EffectiveSources, HeaderSource, active_global_headers, global_header_disabled,
};
use getcat_core::graphql::{GraphQlOpKind, extract_operations};
use getcat_core::http::{DEFAULT_HEADERS, default_header_enabled};
use getcat_core::model::{
    AuthConfig, DnsMode, DnsSettings, HttpVersionPref, KeyValue, ListMergeMode, LlmContentMode,
    LlmViewMode, ProxySettings, RawFormat, RequestDnsOverride, RequestOptions, TlsVersionPref,
};
use getcat_core::workspace::SettingSource;
use gpui_kit::base::actions::Cancel;
use gpui_kit::component::{
    ActiveTheme, Disableable as _, Icon, IconName, Selectable, Sizable,
    button::{Button, ButtonVariants},
    checkbox::Checkbox,
    h_flex,
    input::{Editor, EditorState, Escape, Input, InputEvent, InputState},
    menu::{DropdownMenu as _, PopupMenuItem},
    scroll::Scrollbar,
    switch::Switch,
    tab::{Tab, TabBar},
    tag::Tag,
    text::TextView,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::OpenGlobalHeaders;
use crate::assets::ICON_WRAP_TEXT;
use crate::header_presets::{self, HeaderCategory};
use crate::i18n::tr;
use crate::state::graphql::SchemaStatus;
use crate::state::request_tab::{BodyMode, RequestSection, RequestTab, ScriptPhase};
use crate::state::{collections, settings, workspaces};
use crate::ui::dns_editor::DnsConfigEditor;
use crate::ui::kv_table::{DEFAULT_COLUMN_FRACTIONS, TABLE_SIZE};
use crate::ui::network_editors::{
    ProxyConfigEditor, ResolveOverridesEditor, inherited_tag, override_accent_color, proxy_summary,
    render_dns_preview, render_list_merge_mode_row, render_proxy_preview,
    render_resolve_overrides_preview, scoped_card_with_body, source_label, source_tag,
};
use crate::ui::{format_bytes, section_label, snippets_dropdown_button};

/// Horizontal chrome reserved by `TabBar` padding (`px_3` each side) plus small safety slack.
const REQUEST_TABS_BAR_CHROME: f32 = 28.;
/// Horizontal padding/gap per `TabBar::small()` underline tab item.
const REQUEST_TAB_ITEM_PADDING: f32 = 20.;
/// Reserved width for the trailing "More (N) ▾" overflow button when any tab is folded.
const REQUEST_TABS_MORE_WIDTH: f32 = 76.;
/// Minimum primary tabs kept visible even in extremely narrow panes.
const REQUEST_TABS_MIN_PRIMARY: usize = 3;

/// Estimates the rendered pixel width of a single tab label at `TabBar::small()` size.
pub(crate) fn estimate_tab_width(label: &str) -> f32 {
    let text_w: f32 = label
        .chars()
        .map(|c| if c.is_ascii() { 7.5 } else { 13.0 })
        .sum();
    text_w + REQUEST_TAB_ITEM_PADDING
}

/// Splits `items` into `(visible, overflow)` based on estimated rendered label widths so tabs
/// only fold when the request pane is genuinely too narrow, folding gradually from the tail
/// (`8 → 7 → 6 → …`) while always keeping `active` visible.
pub(crate) fn partition_request_sections_for_labels(
    width: f32,
    active: RequestSection,
    items: &[(RequestSection, SharedString)],
) -> (Vec<RequestSection>, Vec<RequestSection>) {
    if width <= 0. || items.is_empty() {
        return (items.iter().map(|(s, _)| *s).collect(), Vec::new());
    }
    let widths: Vec<f32> = items
        .iter()
        .map(|(_, label)| estimate_tab_width(label.as_ref()))
        .collect();
    let total: f32 = widths.iter().sum::<f32>() + REQUEST_TABS_BAR_CHROME;
    if total <= width {
        return (items.iter().map(|(s, _)| *s).collect(), Vec::new());
    }

    let budget = (width - REQUEST_TABS_BAR_CHROME - REQUEST_TABS_MORE_WIDTH).max(0.);
    let active_idx = items.iter().position(|(s, _)| *s == active);
    let mut keep = vec![false; items.len()];
    let mut used = 0.0_f32;

    // Reserve the active tab first if it sits beyond the guaranteed minimum prefix so it never
    // gets pushed into the overflow menu.
    if let Some(ix) = active_idx
        && ix >= REQUEST_TABS_MIN_PRIMARY
    {
        keep[ix] = true;
        used += widths[ix];
    }

    for (ix, &w) in widths.iter().enumerate() {
        if keep[ix] {
            continue;
        }
        if ix < REQUEST_TABS_MIN_PRIMARY || used + w <= budget {
            keep[ix] = true;
            used += w;
        } else {
            break;
        }
    }

    let mut visible = Vec::with_capacity(items.len());
    let mut overflow = Vec::new();
    for ((sec, _), is_visible) in items.iter().zip(keep) {
        if is_visible {
            visible.push(*sec);
        } else {
            overflow.push(*sec);
        }
    }
    (visible, overflow)
}

/// Convenience helper using default English labels (used by unit tests).
#[cfg(test)]
pub(crate) fn partition_request_sections(
    width: f32,
    active: RequestSection,
) -> (Vec<RequestSection>, Vec<RequestSection>) {
    let items: Vec<(RequestSection, SharedString)> = RequestSection::ALL
        .iter()
        .map(|&sec| {
            let label = match sec {
                RequestSection::Params => "Params",
                RequestSection::Auth => "Auth",
                RequestSection::Headers => "Headers",
                RequestSection::Body => "Body",
                RequestSection::Ops => "Pre/Post",
                RequestSection::Scripts => "Scripts",
                RequestSection::Docs => "Docs",
                RequestSection::Settings => "Settings",
            };
            (sec, SharedString::from(label))
        })
        .collect();
    partition_request_sections_for_labels(width, active, &items)
}

/// 增删全局的默认头禁用清单。存禁用项而非启用项，往 `DEFAULT_HEADERS` 里加条目时
/// 老的 settings.json 不必迁移。
pub(crate) fn toggle_default_header(key_lower: &str, checked: bool, cx: &mut App) {
    settings::update(cx, |s| {
        let list = &mut s.request.disabled_default_headers;
        if checked {
            list.retain(|d| !d.eq_ignore_ascii_case(key_lower));
        } else if !list.iter().any(|d| d.eq_ignore_ascii_case(key_lower)) {
            list.push(key_lower.to_string());
        }
    });
}

impl RequestTab {
    pub fn render_request_pane(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let url_query_count =
            getcat_core::url::parse_raw_query_pairs(&self.url.read(cx).value()).len();
        let params_count =
            url_query_count + self.params.read(cx).count(cx) + self.path_params.read(cx).count(cx);
        let headers_count = self.headers.read(cx).count(cx);
        let scripts_count = usize::from(
            self.pre_script_enabled
                && self
                    .pre_script_editor
                    .as_ref()
                    .is_some_and(|e| e.read(cx).text().chars().any(|c| !c.is_whitespace())),
        ) + usize::from(
            self.post_script_enabled
                && self
                    .post_script_editor
                    .as_ref()
                    .is_some_and(|e| e.read(cx).text().chars().any(|c| !c.is_whitespace())),
        );
        let section = self.request_section;
        let label = |name: &str, n: usize| -> SharedString {
            if n > 0 {
                format!("{name} ({n})").into()
            } else {
                name.to_string().into()
            }
        };
        let section_content = match section {
            RequestSection::Params | RequestSection::Auth | RequestSection::Headers => {
                self.render_basic_section(section, cx)
            }
            RequestSection::Body => self.render_body_section(window, cx),
            RequestSection::Ops => v_flex()
                .gap_3()
                .child(section_label(tr!("ops.pre_title"), cx))
                .child(self.pre_ops.clone())
                .child(section_label(tr!("ops.post_title"), cx))
                .child(self.post_ops.clone())
                .into_any_element(),
            RequestSection::Scripts => self.render_scripts_section(window, cx),
            RequestSection::Docs => self.render_docs_section(window, cx),
            RequestSection::Settings => self.render_settings_section(window, cx),
        };
        let docs_count = usize::from(!self.description.trim().is_empty());
        let auth_count = usize::from(self.auth.read(cx).is_configured());
        let body_count = usize::from(self.body_mode != BodyMode::None);
        let ops_count = self.pre_ops.read(cx).count(cx) + self.post_ops.read(cx).count(cx);
        let settings_count = self.options.override_count();
        let section_meta = |sec: RequestSection| -> (SharedString, usize) {
            match sec {
                RequestSection::Params => (label("Params", params_count), params_count),
                RequestSection::Auth => {
                    (label(&tr!("request.section_auth"), auth_count), auth_count)
                }
                RequestSection::Headers => (label("Headers", headers_count), headers_count),
                RequestSection::Body => (label("Body", body_count), body_count),
                RequestSection::Ops => (label(&tr!("request.section_ops"), ops_count), ops_count),
                RequestSection::Scripts => (
                    label(&tr!("request.section_scripts"), scripts_count),
                    scripts_count,
                ),
                RequestSection::Docs => {
                    (label(&tr!("docs_auth_ui.docs_tab"), docs_count), docs_count)
                }
                RequestSection::Settings => (
                    if settings_count > 0 {
                        tr!("request_settings.tab_with_count", count = settings_count)
                    } else {
                        tr!("request_settings.tab")
                    },
                    settings_count,
                ),
            }
        };

        let section_labels: Vec<(RequestSection, SharedString)> = RequestSection::ALL
            .iter()
            .map(|&s| (s, section_meta(s).0))
            .collect();
        let (visible_sections, overflow_sections) = partition_request_sections_for_labels(
            self.request_pane_width(),
            section,
            &section_labels,
        );
        let selected_visible_ix = visible_sections
            .iter()
            .position(|s| *s == section)
            .unwrap_or(0);
        let clicked_sections = visible_sections.clone();
        let overflow_items: Vec<(RequestSection, SharedString, usize)> = overflow_sections
            .iter()
            .map(|&s| {
                let (text, count) = section_meta(s);
                (s, text, count)
            })
            .collect();
        let overflow_total_count: usize = overflow_items.iter().map(|(_, _, c)| *c).sum();
        let tab_weak = cx.entity().downgrade();

        v_flex()
            .relative()
            .size_full()
            .min_h_0()
            .child(self.measure_request_pane_width(cx))
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .child(
                        div().flex_1().min_w_0().child(
                            TabBar::new("request-sections")
                                .underline()
                                .small()
                                .px_3()
                                .selected_index(selected_visible_ix)
                                .on_click(cx.listener(move |this, ix: &usize, _, cx| {
                                    if let Some(&next) = clicked_sections.get(*ix) {
                                        this.request_section = next;
                                        if this.request_section != RequestSection::Headers {
                                            this.header_presets_open = false;
                                        }
                                        cx.notify();
                                    }
                                }))
                                .children(
                                    visible_sections
                                        .iter()
                                        .map(|&s| Tab::new().label(section_meta(s).0)),
                                ),
                        ),
                    )
                    .when(!overflow_items.is_empty(), |h| {
                        let more_label = if overflow_total_count > 0 {
                            tr!(
                                "request.more_sections_with_count",
                                count = overflow_total_count
                            )
                        } else {
                            tr!("request.more_sections")
                        };
                        h.child(
                            div().flex_none().pr_2().child(
                                Button::new("request-sections-more")
                                    .ghost()
                                    .xsmall()
                                    .label(more_label.clone())
                                    .dropdown_caret(true)
                                    .accessibility_label(more_label)
                                    .dropdown_menu(move |mut menu, _, _| {
                                        for (sec, text, _) in &overflow_items {
                                            let sec = *sec;
                                            let text = text.clone();
                                            let tab_weak = tab_weak.clone();
                                            menu = menu.item(PopupMenuItem::new(text).on_click(
                                                move |_, _, cx| {
                                                    if let Some(tab) = tab_weak.upgrade() {
                                                        tab.update(cx, |this, cx| {
                                                            this.request_section = sec;
                                                            if this.request_section
                                                                != RequestSection::Headers
                                                            {
                                                                this.header_presets_open = false;
                                                            }
                                                            cx.notify();
                                                        });
                                                    }
                                                },
                                            ));
                                        }
                                        menu
                                    }),
                            ),
                        )
                    }),
            )
            .child(
                div()
                    .id("request-section")
                    .flex_1()
                    .min_h_0()
                    .px_3()
                    .py_3()
                    .when(
                        section != RequestSection::Body
                            && section != RequestSection::Scripts
                            && section != RequestSection::Docs,
                        |d| d.overflow_y_scroll(),
                    )
                    .child(section_content),
            )
    }

    /// Params / Auth / Headers content shared by the HTTP request pane, WebSocket handshake
    /// sidebar, and MCP connection settings band.
    pub(crate) fn render_basic_section(
        &self,
        section: RequestSection,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        match section {
            RequestSection::Params => v_flex()
                .gap_3()
                .when(self.has_path_params(cx), |v| {
                    v.child(section_label(tr!("request.path_params"), cx))
                        .child(self.path_params.clone())
                })
                .children(self.render_url_query_params_section(cx))
                .child(section_label(tr!("request.query_params"), cx))
                .child(self.params.clone())
                .into_any_element(),
            RequestSection::Auth => self.auth.clone().into_any_element(),
            RequestSection::Headers => {
                let preview = self.inheritance_preview(cx);
                v_flex()
                    .id("request-headers-region")
                    .debug_selector(|| "request-headers-region".into())
                    .gap_3()
                    .child(self.render_default_headers(&preview, cx))
                    .child(self.render_global_headers(&preview, cx))
                    .children(self.render_inherited_headers(&preview, cx))
                    .child(
                        v_flex()
                            .gap_2()
                            .child(
                                h_flex()
                                    .items_center()
                                    .justify_between()
                                    .gap_2()
                                    .child(div().flex_1().min_w_0().truncate().child(
                                        section_label(tr!("headers_presets.section_title"), cx),
                                    ))
                                    .child(
                                        div().flex_none().child(
                                            Button::new("toggle-header-presets")
                                                .outline()
                                                .xsmall()
                                                .selected(self.header_presets_open)
                                                .icon(IconName::Plus)
                                                .label(tr!("headers_presets.button"))
                                                .accessibility_label(tr!("headers_presets.button"))
                                                .on_click(cx.listener(|this, _, window, cx| {
                                                    this.toggle_header_presets(window, cx)
                                                })),
                                        ),
                                    ),
                            )
                            .child(self.headers.clone()),
                    )
                    .into_any_element()
            }
            RequestSection::Body
            | RequestSection::Ops
            | RequestSection::Scripts
            | RequestSection::Docs
            | RequestSection::Settings => div().into_any_element(),
        }
    }

    /// Read-only view of query parameters embedded in the URL string alongside cross-source
    /// duplicate warnings and wire-order preview, so users always see every parameter sent.
    fn render_url_query_params_section(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let raw_url = self.url.read(cx).value();
        let table = self.params.read(cx).values(cx);
        let preview =
            getcat_core::url::preview_query_params(&raw_url, &table, self.options.encode_url);
        if preview.url_params.is_empty() {
            return None;
        }
        let muted = cx.theme().muted_foreground;
        let warning = cx.theme().warning;
        let mono = cx.theme().mono_font_family.clone();
        let row_border = cx.theme().table_row_border;
        let last = preview.url_params.len().saturating_sub(1);
        let wire_preview = getcat_core::url::format_wire_query_preview(&raw_url, &table);
        let dup_keys = preview.cross_source_duplicates.clone();

        Some(
            v_flex()
                .id("url-query-params")
                .debug_selector(|| "url-query-params".into())
                .gap_2()
                .child(
                    h_flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .child(
                            h_flex()
                                .gap_2()
                                .items_center()
                                .min_w_0()
                                .child(section_label(tr!("request.url_query_params"), cx))
                                .child(div().text_xs().text_color(muted).truncate().child(tr!(
                                    "request.url_query_summary",
                                    url = preview.url_params.len(),
                                    table = preview.enabled_table_count
                                ))),
                        )
                        .child(
                            h_flex()
                                .flex_none()
                                .gap_1()
                                .items_center()
                                .child(
                                    Button::new("locate-url-params")
                                        .ghost()
                                        .xsmall()
                                        .label(tr!("request.url_query_locate"))
                                        .accessibility_label(tr!("request.url_query_locate"))
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.focus_url(window, cx);
                                        })),
                                )
                                .child({
                                    let can_move = preview.can_move_safely;
                                    let btn = Button::new("move-url-params-to-table")
                                        .outline()
                                        .xsmall()
                                        .label(tr!("request.url_query_move_to_table"))
                                        .accessibility_label(tr!("request.url_query_move_to_table"))
                                        .disabled(!can_move)
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.move_url_query_params_to_table(window, cx);
                                        }));
                                    if can_move {
                                        btn.tooltip(tr!("request.url_query_move_tooltip"))
                                    } else {
                                        btn.tooltip(tr!("request.url_query_move_disabled_tooltip"))
                                    }
                                }),
                        ),
                )
                .when(!dup_keys.is_empty(), |v| {
                    let keys_str = dup_keys.join(", ");
                    v.child(
                        v_flex()
                            .id("url-query-duplicate-warning")
                            .debug_selector(|| "url-query-duplicate-warning".into())
                            .px_2p5()
                            .py_1p5()
                            .gap_0p5()
                            .rounded(cx.theme().radius)
                            .border_1()
                            .border_color(warning.opacity(0.4))
                            .bg(warning.opacity(0.08))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(warning)
                                    .child(tr!("request.url_query_dup_warning", keys = keys_str)),
                            )
                            .when(!wire_preview.is_empty(), |w| {
                                w.child(
                                    div()
                                        .text_xs()
                                        .font_family(mono.clone())
                                        .text_color(muted)
                                        .truncate()
                                        .child(tr!(
                                            "request.url_query_send_order",
                                            query = wire_preview.clone()
                                        )),
                                )
                            }),
                    )
                })
                .child(
                    v_flex()
                        .w_full()
                        .rounded(cx.theme().radius)
                        .border_1()
                        .border_color(cx.theme().border)
                        .bg(cx.theme().table)
                        .overflow_hidden()
                        .children(preview.url_params.into_iter().enumerate().map(|(ix, p)| {
                            let is_dup = dup_keys.iter().any(|k| k == &p.key);
                            h_flex()
                                .id(("url-query-row", ix))
                                .min_h(TABLE_SIZE.table_row_height())
                                .px_2p5()
                                .py_1()
                                .gap_2()
                                .items_center()
                                .when(ix < last, |h| h.border_b_1().border_color(row_border))
                                .child(
                                    div()
                                        .w(relative(DEFAULT_COLUMN_FRACTIONS[0]))
                                        .min_w_0()
                                        .truncate()
                                        .font_family(mono.clone())
                                        .text_xs()
                                        .child(p.key),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .font_family(mono.clone())
                                        .text_xs()
                                        .text_color(muted)
                                        .child(p.value),
                                )
                                .when(is_dup, |h| {
                                    h.child(
                                        Tag::custom(warning, warning, warning)
                                            .outline()
                                            .xsmall()
                                            .child(tr!("request.url_query_dup_badge")),
                                    )
                                })
                                .child(
                                    Tag::secondary()
                                        .xsmall()
                                        .child(tr!("request.url_query_source_badge")),
                                )
                        })),
                )
                .into_any_element(),
        )
    }

    /// 从文件夹继承、且没被本请求同名头覆盖的请求头：只读列出，注明来源文件夹。
    fn render_inherited_headers(
        &self,
        preview: &EffectiveSources,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let inherited: Vec<_> = preview
            .inherited_headers
            .iter()
            .filter_map(|(src, h)| match src {
                HeaderSource::Folder(folder) => Some((*folder, h)),
                HeaderSource::Workspace => None,
            })
            .collect();
        if inherited.is_empty() {
            return None;
        }
        let tree = collections::collections(cx);
        let muted = cx.theme().muted_foreground;
        let mono = cx.theme().mono_font_family.clone();
        let rows: Vec<AnyElement> = inherited
            .iter()
            .map(|(folder, h)| {
                h_flex()
                    .gap_2()
                    .text_sm()
                    .child(
                        div()
                            .font_family(mono.clone())
                            .child(format!("{}: {}", h.key, h.value)),
                    )
                    .child(div().text_xs().text_color(muted).child(tr!(
                        "request.inherited_from_folder",
                        folder = tree.path_label(*folder)
                    )))
                    .into_any_element()
            })
            .collect();
        Some(
            v_flex()
                .id("inherited-headers")
                .gap_1()
                .child(section_label(tr!("request.inherited_headers"), cx))
                .children(rows)
                .into_any_element(),
        )
    }

    /// Workspace-level custom global headers with per-request toggle opt-out and quick access to the drawer.
    fn render_global_headers(
        &self,
        preview: &EffectiveSources,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let globals = active_global_headers(workspaces::global_headers(cx));
        let focus_handle = self.focus_handle(cx);
        let header_row = h_flex()
            .items_center()
            .justify_between()
            .gap_2()
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .min_w_0()
                    .child(section_label(tr!("request.global_headers"), cx))
                    .child(
                        Tag::secondary()
                            .xsmall()
                            .child(tr!("request.global_headers_workspace")),
                    ),
            )
            .child(
                div()
                    .debug_selector(|| "manage-global-headers".into())
                    .child(
                        Button::new("manage-global-headers")
                            .outline()
                            .xsmall()
                            .label(tr!("request.global_headers_manage"))
                            .accessibility_label(tr!("request.global_headers_manage"))
                            .on_click(move |_, window, cx| {
                                // Dispatch from RequestTab's rendered focus handle so OpenGlobalHeaders
                                // always bubbles to Workspace even when window focus is missing or stale.
                                focus_handle.dispatch_action(&OpenGlobalHeaders, window, cx);
                            }),
                    ),
            );

        if globals.is_empty() {
            return v_flex().gap_2().child(header_row).into_any_element();
        }

        let table = self.headers.read(cx);
        let muted = cx.theme().muted_foreground;
        let row_border = cx.theme().table_row_border;
        let last = globals.len().saturating_sub(1);

        v_flex()
            .gap_2()
            .child(header_row)
            .child(
                v_flex()
                    .w_full()
                    .rounded(cx.theme().radius)
                    .border_1()
                    .border_color(cx.theme().border)
                    .bg(cx.theme().table)
                    .overflow_hidden()
                    .children(globals.into_iter().enumerate().map(|(ix, h)| {
                        let enabled_here =
                            !global_header_disabled(&self.disabled_global_headers, &h.key);
                        let overridden_by_own = table.has_enabled_key_ignore_ascii_case(&h.key, cx);
                        let overridden_by_folder =
                            preview.inherited_headers.iter().any(|(src, ih)| {
                                matches!(src, HeaderSource::Folder(_))
                                    && ih.key.trim().eq_ignore_ascii_case(h.key.trim())
                            });
                        let overridden_by_auth = enabled_here
                            && !overridden_by_own
                            && !overridden_by_folder
                            && !preview.inherited_headers.iter().any(|(src, ih)| {
                                matches!(src, HeaderSource::Workspace)
                                    && ih.key.trim().eq_ignore_ascii_case(h.key.trim())
                            });
                        let is_overridden = enabled_here
                            && (overridden_by_own || overridden_by_folder || overridden_by_auth);
                        let inactive = !enabled_here || is_overridden;
                        let hint: Option<SharedString> = if !enabled_here {
                            Some(tr!("request.global_headers_disabled_for_request"))
                        } else if overridden_by_own {
                            Some(tr!("request.default_headers_overridden"))
                        } else if overridden_by_folder {
                            Some(tr!("request.global_headers_overridden_folder"))
                        } else if overridden_by_auth {
                            Some(tr!("request.global_headers_overridden_auth"))
                        } else {
                            None
                        };
                        let key_for_toggle = h.key.clone();

                        h_flex()
                            .w_full()
                            .h(TABLE_SIZE.table_row_height())
                            .flex_none()
                            .when(ix < last, |d| d.border_b_1().border_color(row_border))
                            .text_sm()
                            .child(
                                div()
                                    .w_8()
                                    .flex_none()
                                    .h_full()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .child(
                                        Checkbox::new(("request-global-header", ix))
                                            .checked(enabled_here)
                                            .tooltip(tr!("request.global_headers_toggle_tooltip"))
                                            .on_click(cx.listener(
                                                move |this, checked: &bool, _, cx| {
                                                    this.toggle_global_header(
                                                        &key_for_toggle,
                                                        *checked,
                                                        cx,
                                                    );
                                                    cx.notify();
                                                },
                                            )),
                                    ),
                            )
                            .child(
                                h_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .h_full()
                                    .child(
                                        div()
                                            .flex_none()
                                            .flex_basis(relative(DEFAULT_COLUMN_FRACTIONS[0]))
                                            .min_w_0()
                                            .h_full()
                                            .flex()
                                            .items_center()
                                            .border_r_1()
                                            .border_color(row_border)
                                            .px_2()
                                            .child(
                                                div()
                                                    .truncate()
                                                    .when(inactive, |d| d.text_color(muted))
                                                    .when(is_overridden, |d| d.line_through())
                                                    .child(h.key),
                                            ),
                                    )
                                    .child(
                                        h_flex()
                                            .flex_1()
                                            .min_w_0()
                                            .h_full()
                                            .gap_2()
                                            .px_2()
                                            .when(inactive, |d| d.text_color(muted))
                                            .child(
                                                div()
                                                    .min_w_0()
                                                    .truncate()
                                                    .when(is_overridden, |d| d.line_through())
                                                    .child(h.value),
                                            )
                                            .when_some(hint, |row, hint| {
                                                row.child(
                                                    div()
                                                        .flex_none()
                                                        .text_xs()
                                                        .text_color(muted)
                                                        .child(hint),
                                                )
                                            }),
                                    ),
                            )
                            .child(div().w_8().flex_none())
                    })),
            )
            .into_any_element()
    }

    /// 「默认参数（Header）」：每次请求都自动带上的那几个头。
    ///
    /// 这块存在的意义是把原本隐形的客户端行为摆到台面上——在此之前 User-Agent 由
    /// client 层写死、Accept-Encoding 由解压中间件在背后补，界面上完全看不出请求
    /// 究竟发了什么，连 Accept 压根没发都不知道。
    ///
    /// 值固定不可编辑，只能整条开关；开关是**全局**的（落在 settings.json 的 request
    /// 段），所以标题旁挂了「全局」标签，避免被当成本请求的参数。
    fn render_default_headers(
        &self,
        preview: &EffectiveSources,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let disabled = &settings::current(cx).request.disabled_default_headers;
        // 本请求自己填了同名 header 时，默认那条不会生效——reqwest 是以 vacant-entry
        // 语义合并 client 级默认头的。界面上得说清楚，否则「我明明把 Accept 改成
        // application/json 了，上面怎么还写 */*」。
        let table = self.headers.read(cx);

        let muted = cx.theme().muted_foreground;
        let row_border = cx.theme().table_row_border;
        let last = DEFAULT_HEADERS.len().saturating_sub(1);

        v_flex()
            .gap_2()
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(section_label(tr!("request.default_headers"), cx))
                    .child(
                        Tag::secondary()
                            .xsmall()
                            .child(tr!("request.default_headers_global")),
                    ),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(muted)
                    .child(tr!("request.default_headers_desc")),
            )
            .child(
                // 外框与 KvTable 保持同一套圆角 / 边框 / 底色，读起来是同一类东西
                v_flex()
                    .w_full()
                    .rounded(cx.theme().radius)
                    .border_1()
                    .border_color(cx.theme().border)
                    .bg(cx.theme().table)
                    .overflow_hidden()
                    .children(
                        DEFAULT_HEADERS
                            .iter()
                            .enumerate()
                            .map(|(ix, (key, value))| {
                                let key_name = *key;
                                let enabled = default_header_enabled(disabled, key_name);
                                let is_overridden = enabled
                                    && (table.has_enabled_key_ignore_ascii_case(key_name, cx)
                                        || preview.inherited_headers.iter().any(|(_, h)| {
                                            h.key.trim().eq_ignore_ascii_case(key_name)
                                        }));
                                // 关掉的和被覆盖的都发不出去，一律淡化；被覆盖的额外加删除线
                                let inactive = !enabled || is_overridden;

                                h_flex()
                                    .w_full()
                                    .h(TABLE_SIZE.table_row_height())
                                    .flex_none()
                                    .when(ix < last, |d| d.border_b_1().border_color(row_border))
                                    .text_sm()
                                    .child(
                                        div()
                                            .w_8()
                                            .flex_none()
                                            .h_full()
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .child(
                                                Checkbox::new(("default-header", ix))
                                                    .checked(enabled)
                                                    .tooltip(tr!("kv.enabled"))
                                                    .on_click(cx.listener(
                                                        move |_, checked: &bool, _, cx| {
                                                            let key_lower =
                                                                key_name.to_ascii_lowercase();
                                                            toggle_default_header(
                                                                &key_lower, *checked, cx,
                                                            );
                                                            cx.notify();
                                                        },
                                                    )),
                                            ),
                                    )
                                    // 中间这段的结构照抄 KvTable：两侧各让出 w_8，列宽比例算在
                                    // 剩下的这块上。不这么套的话两张表的列边界会差出 64 px。
                                    .child(
                                        h_flex()
                                            .flex_1()
                                            .min_w_0()
                                            .h_full()
                                            .child(
                                                div()
                                                    .flex_none()
                                                    .flex_basis(relative(
                                                        DEFAULT_COLUMN_FRACTIONS[0],
                                                    ))
                                                    .min_w_0()
                                                    .h_full()
                                                    .flex()
                                                    .items_center()
                                                    .border_r_1()
                                                    .border_color(row_border)
                                                    .px_2()
                                                    .child(
                                                        div()
                                                            .truncate()
                                                            .when(inactive, |d| d.text_color(muted))
                                                            .when(is_overridden, |d| {
                                                                d.line_through()
                                                            })
                                                            .child(*key),
                                                    ),
                                            )
                                            .child(
                                                h_flex()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .h_full()
                                                    .gap_2()
                                                    .px_2()
                                                    .text_color(muted)
                                                    .child(
                                                        div()
                                                            .min_w_0()
                                                            .truncate()
                                                            .when(is_overridden, |d| {
                                                                d.line_through()
                                                            })
                                                            .child(*value),
                                                    )
                                                    .when(is_overridden, |h| {
                                                        h.child(div().flex_none().text_xs().child(
                                                            tr!(
                                                                "request.default_headers_overridden"
                                                            ),
                                                        ))
                                                    }),
                                            ),
                                    )
                                    // 与 KvTable 右侧那一列删除按钮对齐，两张表的列不会错位
                                    .child(div().w_8().flex_none())
                            }),
                    ),
            )
            .into_any_element()
    }

    fn render_scripts_section(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let phase = self.script_phase;
        let enabled = match phase {
            ScriptPhase::Pre => self.pre_script_enabled,
            ScriptPhase::Post => self.post_script_enabled,
        };
        let editor = match phase {
            ScriptPhase::Pre => self.ensure_pre_script_editor(window, cx),
            ScriptPhase::Post => self.ensure_post_script_editor(window, cx),
        };
        let aria = match phase {
            ScriptPhase::Pre => tr!("scripts.pre_editor_aria"),
            ScriptPhase::Post => tr!("scripts.post_editor_aria"),
        };
        let hint = match phase {
            ScriptPhase::Pre => tr!("scripts.pre_api_hint"),
            ScriptPhase::Post => tr!("scripts.post_api_hint"),
        };
        let preview = self.inheritance_preview(cx);
        let inherited_ids = match phase {
            ScriptPhase::Pre => &preview.inherited_pre_scripts,
            ScriptPhase::Post => &preview.inherited_post_scripts,
        };
        let inherited_label = if inherited_ids.is_empty() {
            None
        } else {
            let tree = collections::collections(cx);
            let names: Vec<String> = inherited_ids
                .iter()
                .map(|(id, _)| tree.path_label(*id))
                .collect();
            Some(tr!("scripts.inherited_from", folders = names.join(" → ")))
        };
        let pre_has_code = self.pre_script_enabled
            && self
                .pre_script_editor
                .as_ref()
                .is_some_and(|e| e.read(cx).text().chars().any(|c| !c.is_whitespace()));
        let post_has_code = self.post_script_enabled
            && self
                .post_script_editor
                .as_ref()
                .is_some_and(|e| e.read(cx).text().chars().any(|c| !c.is_whitespace()));
        let phase_label = |label: SharedString, active: bool| -> SharedString {
            if active {
                format!("{label} •").into()
            } else {
                label
            }
        };
        let muted = cx.theme().muted_foreground;

        v_flex()
            .size_full()
            .min_h_0()
            .gap_2()
            .child(
                h_flex()
                    .flex_none()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        TabBar::new("script-phase")
                            .segmented()
                            .small()
                            .selected_index(phase.index())
                            .on_click(cx.listener(|this, ix: &usize, _, cx| {
                                this.script_phase = ScriptPhase::from_index(*ix);
                                cx.notify();
                            }))
                            .child(phase_label(tr!("scripts.pre_tab"), pre_has_code))
                            .child(phase_label(tr!("scripts.post_tab"), post_has_code)),
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .gap_2()
                            .child(snippets_dropdown_button(
                                "script-snippets",
                                phase,
                                move |this: &mut RequestTab, code, window, cx| {
                                    this.insert_script_snippet(phase, code, window, cx);
                                },
                                cx,
                            ))
                            .child(
                                Checkbox::new("script-enabled")
                                    .checked(enabled)
                                    .label(tr!("scripts.enabled"))
                                    .on_click(cx.listener(move |this, checked: &bool, _, cx| {
                                        match this.script_phase {
                                            ScriptPhase::Pre => this.pre_script_enabled = *checked,
                                            ScriptPhase::Post => {
                                                this.post_script_enabled = *checked
                                            }
                                        }
                                        this.mark_dirty(cx);
                                    })),
                            ),
                    ),
            )
            .when_some(inherited_label, |v, text| {
                v.child(div().flex_none().text_xs().text_color(muted).child(text))
            })
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .rounded(cx.theme().radius)
                    .border_1()
                    .border_color(cx.theme().border)
                    .overflow_hidden()
                    .child(
                        Editor::new(&editor)
                            .aria_label(aria)
                            .font_family(cx.theme().mono_font_family.clone())
                            .text_size(cx.theme().mono_font_size)
                            .size_full(),
                    ),
            )
            .child(div().flex_none().text_xs().text_color(muted).child(hint))
            .into_any_element()
    }

    pub fn render_body_section(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mode = self.body_mode;
        let current_format = self.raw_format;
        let wrap_request = settings::current(cx).wrap_request_body;
        let body_content = match mode {
            BodyMode::None => div()
                .py_2()
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .child(tr!("request.no_body"))
                .into_any_element(),
            BodyMode::Raw => {
                let editor = self.ensure_body_editor(window, cx);
                v_flex()
                    .flex_1()
                    .min_h_0()
                    .gap_1()
                    .child(
                        div()
                            .flex_1()
                            .min_h_0()
                            .rounded(cx.theme().radius)
                            .border_1()
                            .border_color(cx.theme().border)
                            .overflow_hidden()
                            .child(
                                Editor::new(&editor)
                                    .aria_label(tr!("request.body_editor_aria"))
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .text_size(cx.theme().mono_font_size)
                                    .size_full(),
                            ),
                    )
                    .when_some(self.body_hint, |v, hint| {
                        v.child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().warning)
                                .child(hint.text()),
                        )
                    })
                    .into_any_element()
            }
            BodyMode::FormData => v_flex()
                .flex_1()
                .min_h_0()
                .gap_1()
                .child(
                    div()
                        .id("form-data-body")
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scroll()
                        .child(self.form_data.clone()),
                )
                .when_some(self.body_hint, |v, hint| {
                    v.child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().warning)
                            .child(hint.text()),
                    )
                })
                .into_any_element(),
            BodyMode::FormUrlEncoded => div()
                .id("form-body")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .child(self.form.clone())
                .into_any_element(),
            BodyMode::Binary => self.render_file_body(cx),
            BodyMode::GraphQl => self.render_graphql_body(window, cx),
        };
        v_flex()
            .size_full()
            .gap_3()
            // 两行工具条：Body 类型一行，raw 的格式与格式化按钮另起一行。
            // 挤在一行时窄面板下会把分段控件裁掉，拆开后各自都有完整宽度。
            .child(
                v_flex()
                    .gap_2()
                    // 包一层 h_flex 让分段控件按内容收缩：TabBar 自身不带宽度约束，
                    // 直接挂在 v_flex（无 items_*）下会被交叉轴 stretch 撑满整行，
                    // segmented 的背景条一路铺到右边缘。h_flex 自带 items_center，
                    // 与下面 raw 格式那行结构一致。
                    .child(
                        h_flex().child(
                            TabBar::new("body-mode")
                                .segmented()
                                .small()
                                .selected_index(mode.index())
                                .on_click(cx.listener(|this, ix: &usize, _, cx| {
                                    this.body_mode = BodyMode::from_index(*ix);
                                    this.refresh_body_hint(cx);
                                    this.mark_dirty(cx);
                                }))
                                .child("none")
                                .child("form-data")
                                // 标签缩短；发出的 Content-Type 仍是 application/x-www-form-urlencoded
                                .child("urlencoded")
                                .child("raw")
                                .child("binary")
                                .child("graphql"),
                        ),
                    )
                    .when(mode == BodyMode::Raw, |v| {
                        v.child(
                            h_flex()
                                .items_center()
                                .gap_2()
                                .child(
                                    TabBar::new("raw-format")
                                        .segmented()
                                        .small()
                                        .selected_index(current_format.index())
                                        .on_click(cx.listener(|this, ix: &usize, _, cx| {
                                            this.set_raw_format(RawFormat::from_index(*ix), cx);
                                        }))
                                        .children(RawFormat::ALL.map(|f| f.label())),
                                )
                                // 只有 JSON 能格式化：core 里只有 JSON 美化器，
                                // 与其给个点不动的灰按钮，不如在别的格式下不显示
                                .when(current_format == RawFormat::Json, |h| {
                                    h.child(
                                        Button::new("format-json")
                                            .ghost()
                                            .small()
                                            .label(tr!("request.format_json"))
                                            .tooltip(tr!("request.format_json_tooltip"))
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.format_body(window, cx)
                                            })),
                                    )
                                })
                                // Line wrap is a global preference synced across tabs; icon-only
                                // buttons need an explicit `accessibility_label` because
                                // `gpui-component` does not fall back to `tooltip`.
                                .child(
                                    Button::new("wrap-request-body")
                                        .ghost()
                                        .small()
                                        .icon(Icon::empty().path(ICON_WRAP_TEXT))
                                        .selected(wrap_request)
                                        .accessibility_label(tr!("request.wrap_lines"))
                                        .tooltip(tr!("request.wrap_lines"))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.toggle_request_wrap(cx)
                                        })),
                                ),
                        )
                    }),
            )
            .child(body_content)
            .into_any_element()
    }

    fn render_graphql_body(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let gql_query = self.ensure_gql_query(window, cx);
        let gql_variables = self.ensure_gql_variables(window, cx);
        let gql_op_name = self.ensure_gql_operation_name(window, cx);
        let query_text = gql_query.read(cx).text().to_string();
        let named_ops: Vec<(GraphQlOpKind, String)> = extract_operations(&query_text)
            .into_iter()
            .filter_map(|op| op.name.map(|n| (op.kind, n)))
            .collect();
        let op_input = gql_op_name.clone();
        let muted = cx.theme().muted_foreground;
        let (status, failed): (SharedString, bool) = match &self.gql_schema {
            SchemaStatus::Idle => (tr!("request.graphql_schema_hint"), false),
            SchemaStatus::Loading => (tr!("request.graphql_schema_loading"), false),
            SchemaStatus::Ready { types } => (
                tr!("request.graphql_schema_ready", types = types.to_string()),
                false,
            ),
            SchemaStatus::Failed(e) => (
                tr!("request.graphql_schema_failed", error = e.clone()),
                true,
            ),
        };
        let editor = |state: &Entity<EditorState>, aria: SharedString, cx: &App| {
            div()
                .flex_1()
                .min_h_0()
                .rounded(cx.theme().radius)
                .border_1()
                .border_color(cx.theme().border)
                .overflow_hidden()
                .child(
                    Editor::new(state)
                        .aria_label(aria)
                        .font_family(cx.theme().mono_font_family.clone())
                        .text_size(cx.theme().mono_font_size)
                        .size_full(),
                )
        };
        v_flex()
            .flex_1()
            .min_h_0()
            .gap_2()
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(
                        Button::new("graphql-fetch-schema")
                            .outline()
                            .small()
                            .label(tr!("request.graphql_fetch_schema"))
                            .loading(matches!(self.gql_schema, SchemaStatus::Loading))
                            .on_click(cx.listener(|this, _, _, cx| this.fetch_graphql_schema(cx))),
                    )
                    .child(
                        div().w(px(170.)).child(
                            Input::new(&gql_op_name)
                                .small()
                                .cleanable(true)
                                .aria_label(tr!("request.graphql_operation_aria")),
                        ),
                    )
                    .when(!named_ops.is_empty(), |h| {
                        h.child(
                            Button::new("graphql-op-pick")
                                .outline()
                                .small()
                                .dropdown_caret(true)
                                .label(tr!("request.graphql_operations"))
                                .dropdown_menu(move |mut menu, _, _| {
                                    for (kind, name) in &named_ops {
                                        let prefix = match kind {
                                            GraphQlOpKind::Query => "query",
                                            GraphQlOpKind::Mutation => "mutation",
                                            GraphQlOpKind::Subscription => "sub",
                                        };
                                        let label = format!("{prefix} {name}");
                                        let name_val = name.clone();
                                        let inp = op_input.clone();
                                        menu = menu.item(PopupMenuItem::new(label).on_click(
                                            move |_, window, cx| {
                                                inp.update(cx, |s, cx| {
                                                    s.set_value(name_val.clone(), window, cx)
                                                });
                                            },
                                        ));
                                    }
                                    menu
                                }),
                        )
                    })
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .text_color(if failed { cx.theme().danger } else { muted })
                            .child(status),
                    ),
            )
            .child(div().flex_1().min_h_0().flex().flex_col().child(editor(
                &gql_query,
                tr!("request.graphql_query_aria"),
                cx,
            )))
            .child(
                div()
                    .text_xs()
                    .text_color(muted)
                    .child(tr!("request.graphql_variables")),
            )
            .child(div().h(px(120.)).flex().flex_col().child(editor(
                &gql_variables,
                tr!("request.graphql_variables_aria"),
                cx,
            )))
            .into_any_element()
    }

    fn render_file_body(&self, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        v_flex()
            .gap_2()
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(
                        Button::new("choose-file")
                            .outline()
                            .small()
                            .label(tr!("common.choose_file"))
                            .on_click(
                                cx.listener(|this, _, window, cx| this.choose_file(window, cx)),
                            ),
                    )
                    .when(self.file_path.is_some(), |h| {
                        h.child(
                            Button::new("clear-file")
                                .ghost()
                                .small()
                                .label(tr!("common.clear"))
                                .on_click(cx.listener(|this, _, _, cx| this.clear_file(cx))),
                        )
                    }),
            )
            .child(match &self.file_path {
                Some(path) => h_flex()
                    .gap_3()
                    .text_sm()
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .font_family(cx.theme().mono_font_family.clone())
                            .child(path.display().to_string()),
                    )
                    .when_some(self.file_size, |h, size| {
                        h.child(
                            div()
                                .flex_none()
                                .text_color(muted)
                                .child(format_bytes(size)),
                        )
                    })
                    .into_any_element(),
                None => div()
                    .text_sm()
                    .text_color(muted)
                    .child(tr!("request.no_file"))
                    .into_any_element(),
            })
            .into_any_element()
    }

    /// 常用 HTTP 请求头浮层面板：
    /// - 左右分栏时贴着请求区右边缘向右滑出（盖在右侧响应卡片上），完全不遮挡左侧的 Headers 表格；
    /// - 上下分栏时从响应卡片右上角向下滑出，同样让上方现有的 Headers 表格保持完整可见。
    pub fn render_header_presets_panel(
        &mut self,
        horizontal: bool,
        motion: crate::ui::DrawerMotion,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let search = self.ensure_header_preset_search(window, cx);
        let query = search.read(cx).value().to_string();
        let presets = header_presets::filter(self.kind, self.header_preset_category, &query);
        let ordered_categories = HeaderCategory::ordered_for(self.kind);
        let existing: Vec<(String, String)> = self
            .headers
            .read(cx)
            .values(cx)
            .into_iter()
            .filter(|kv| kv.enabled && !kv.key.trim().is_empty())
            .map(|kv| {
                (
                    kv.key.trim().to_ascii_lowercase(),
                    kv.value.trim().to_string(),
                )
            })
            .collect();

        let muted = cx.theme().muted_foreground;
        let border = cx.theme().border;
        let hover_bg = cx.theme().list_hover;
        let added_bg = cx.theme().secondary.opacity(0.45);
        let primary = cx.theme().primary;
        let mono = cx.theme().mono_font_family.clone();
        let radius = cx.theme().radius;

        let render_row = |preset: &'static header_presets::HeaderPreset| -> AnyElement {
            let key_lower = preset.name.to_ascii_lowercase();
            let preset_val = preset.value.trim();
            let mut has_key = false;
            let mut exact_match = false;
            for (k, v) in &existing {
                if k == &key_lower {
                    has_key = true;
                    if v == preset_val {
                        exact_match = true;
                        break;
                    }
                }
            }

            let status_badge: AnyElement = if exact_match {
                Tag::secondary()
                    .xsmall()
                    .child(
                        h_flex()
                            .items_center()
                            .gap_1()
                            .child(Icon::new(IconName::Check).xsmall().text_color(primary))
                            .child(tr!("headers_presets.added")),
                    )
                    .into_any_element()
            } else if has_key {
                Tag::secondary()
                    .xsmall()
                    .child(tr!("headers_presets.replace"))
                    .into_any_element()
            } else {
                Icon::new(IconName::Plus)
                    .xsmall()
                    .text_color(muted)
                    .into_any_element()
            };

            div()
                .id(SharedString::from(format!("header-preset-{}", preset.id)))
                .role(Role::Button)
                .aria_label(tr!(
                    "headers_presets.add_aria",
                    name = preset.name,
                    value = preset.value
                ))
                .w_full()
                .cursor_pointer()
                .rounded(radius)
                .px_2p5()
                .py_2()
                .border_1()
                .border_color(if exact_match {
                    primary.opacity(0.35)
                } else {
                    border.opacity(0.6)
                })
                .when(exact_match, |d| d.bg(added_bg))
                .hover(move |s| s.bg(hover_bg))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.apply_header_preset(preset, window, cx);
                }))
                .child(
                    v_flex()
                        .gap_1()
                        .child(
                            h_flex()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .child(
                                    h_flex()
                                        .flex_1()
                                        .min_w_0()
                                        .items_baseline()
                                        .gap_1p5()
                                        .overflow_hidden()
                                        .child(
                                            div()
                                                .flex_none()
                                                .font_family(mono.clone())
                                                .text_xs()
                                                .font_weight(FontWeight::MEDIUM)
                                                .child(preset.name),
                                        )
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .truncate()
                                                .font_family(mono.clone())
                                                .text_xs()
                                                .text_color(muted)
                                                .child(preset.value),
                                        ),
                                )
                                .child(div().flex_none().child(status_badge)),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(muted)
                                .child(preset.description()),
                        ),
                )
                .into_any_element()
        };

        // 选「全部」时按分类小节分组展示，方便按场景扫一眼；选定单个分类时直接平铺条目。
        let list_content: AnyElement = if presets.is_empty() {
            v_flex()
                .flex_1()
                .items_center()
                .justify_center()
                .py_8()
                .text_sm()
                .text_color(muted)
                .child(tr!("headers_presets.empty"))
                .into_any_element()
        } else if self.header_preset_category.is_none() {
            let mut groups: Vec<AnyElement> = Vec::new();
            for cat in ordered_categories {
                let items: Vec<&'static header_presets::HeaderPreset> = presets
                    .iter()
                    .copied()
                    .filter(|p| p.category == cat)
                    .collect();
                if items.is_empty() {
                    continue;
                }
                groups.push(
                    v_flex()
                        .gap_1p5()
                        .child(section_label(cat.label(), cx))
                        .children(items.into_iter().map(&render_row))
                        .into_any_element(),
                );
            }
            v_flex().gap_3().children(groups).into_any_element()
        } else {
            v_flex()
                .gap_1p5()
                .children(presets.into_iter().map(&render_row))
                .into_any_element()
        };

        let cat_chip = |id: (&'static str, usize),
                        label: SharedString,
                        selected: bool,
                        target: Option<HeaderCategory>| {
            Button::new(id)
                .xsmall()
                .when(selected, |b| b.primary())
                .when(!selected, |b| b.ghost())
                .label(label.clone())
                .accessibility_label(label)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.select_header_preset_category(target, cx);
                }))
        };

        let mut categories = h_flex().flex_wrap().gap_1().child(cat_chip(
            ("header-preset-cat", 0),
            tr!("headers_presets.cat_all"),
            self.header_preset_category.is_none(),
            None,
        ));
        for (ix, cat) in ordered_categories.into_iter().enumerate() {
            categories = categories.child(cat_chip(
                ("header-preset-cat", ix + 1),
                cat.label(),
                self.header_preset_category == Some(cat),
                Some(cat),
            ));
        }

        let surface = v_flex()
            .id("header-presets-panel")
            .debug_selector(|| "header-presets-panel".into())
            .role(Role::Dialog)
            .aria_label(tr!("headers_presets.panel_aria"))
            .absolute()
            .top_0()
            .bottom_0()
            .when(horizontal, |d| {
                d.left_0().w(px(420.)).max_w_full().border_r_1()
            })
            .when(!horizontal, |d| {
                d.right_0().w(px(520.)).max_w_full().border_l_1()
            })
            .when(!motion.exiting, |d| d.occlude())
            .bg(cx.theme().background)
            .border_color(border)
            .shadow_xl()
            .key_context("Sheet")
            .on_action(cx.listener(|this, _: &Cancel, _, cx| {
                this.close_header_presets(cx);
            }))
            .on_action(cx.listener(|this, _: &Escape, _, cx| {
                this.close_header_presets(cx);
            }))
            .child(
                h_flex()
                    .flex_none()
                    .items_center()
                    .justify_between()
                    .pl_3()
                    .pr_2()
                    .py_2()
                    .border_b_1()
                    .border_color(border)
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(tr!("headers_presets.panel_title")),
                    )
                    .child(
                        Button::new("header-presets-close")
                            .xsmall()
                            .ghost()
                            .icon(IconName::Close)
                            .accessibility_label(tr!("common.close"))
                            .tooltip(tr!("common.close"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.close_header_presets(cx);
                            })),
                    ),
            )
            .child(
                v_flex()
                    .flex_none()
                    .gap_2()
                    .px_3()
                    .py_2()
                    .border_b_1()
                    .border_color(border)
                    .child(
                        Input::new(&search)
                            .small()
                            .cleanable(true)
                            .prefix(Icon::new(IconName::Search).size_4().text_color(muted))
                            .aria_label(tr!("headers_presets.search_aria")),
                    )
                    .child(categories),
            )
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .overflow_hidden()
                    .child(
                        div()
                            .id("header-presets-list")
                            .size_full()
                            .overflow_y_scroll()
                            .track_scroll(&self.header_preset_scroll)
                            .px_3()
                            .py_2p5()
                            .child(list_content),
                    )
                    .child(Scrollbar::vertical(&self.header_preset_scroll)),
            );

        let surface = surface
            .when(horizontal, |d| d.left(px(-64.) * (1.0 - motion.progress)))
            .when(!horizontal, |d| d.top(px(-40.) * (1.0 - motion.progress)))
            .opacity(motion.progress);

        div()
            .id("header-presets-layer")
            .absolute()
            .inset_0()
            .child(
                div()
                    .id("header-presets-overlay")
                    .absolute()
                    .inset_0()
                    .bg(if crate::accessibility::state(cx).reduce_transparency {
                        cx.theme().overlay
                    } else {
                        cx.theme().overlay.opacity(motion.progress)
                    })
                    .when(!motion.exiting, |d| {
                        d.occlude().on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| this.close_header_presets(cx)),
                        )
                    }),
            )
            .child(surface)
    }

    fn render_docs_section(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let editor = self.ensure_docs_editor(window, cx);
        let preview = self.docs_preview;
        if preview && self.docs_preview_view.is_none() {
            self.refresh_docs_preview(cx);
        }
        let empty = self.description.trim().is_empty();
        let muted = cx.theme().muted_foreground;
        let border = cx.theme().border;
        let radius = cx.theme().radius;

        v_flex()
            .id("request-docs-section")
            .size_full()
            .min_h_0()
            .gap_2()
            .child(
                h_flex()
                    .flex_none()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_xs()
                            .text_color(muted)
                            .child(tr!("docs_auth_ui.docs_hint")),
                    )
                    .child(
                        div()
                            .id("request-docs-mode-group")
                            .flex_none()
                            .role(Role::Group)
                            .aria_label(tr!("docs_auth_ui.docs_mode_aria"))
                            .child(
                                TabBar::new("request-docs-mode")
                                    .segmented()
                                    .xsmall()
                                    .selected_index(usize::from(preview))
                                    .on_click(cx.listener(|this, ix: &usize, _, cx| {
                                        this.set_docs_preview(*ix == 1, cx);
                                    }))
                                    .child(Tab::new().label(tr!("docs_auth_ui.docs_edit")))
                                    .child(Tab::new().label(tr!("docs_auth_ui.docs_preview"))),
                            ),
                    ),
            )
            .child(if preview {
                div()
                    .id("request-docs-preview-frame")
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .rounded(radius)
                    .border_1()
                    .border_color(border)
                    .bg(cx.theme().background)
                    .child(
                        div()
                            .id("request-docs-preview")
                            .size_full()
                            .min_w_0()
                            .overflow_y_scroll()
                            .track_scroll(&self.docs_preview_scroll)
                            .p_3()
                            .role(Role::Group)
                            .aria_label(tr!("docs_auth_ui.docs_preview_aria"))
                            .text_sm()
                            .when(empty, |d| {
                                d.text_color(muted).child(tr!("docs_auth_ui.docs_empty"))
                            })
                            .when(!empty, |d| {
                                if let Some(tv) = &self.docs_preview_view {
                                    d.child(TextView::new(tv).selectable(true).markdown_extensions(
                                        crate::ui::result_viewer::markdown_extensions(),
                                    ))
                                } else {
                                    d
                                }
                            }),
                    )
                    .child(Scrollbar::vertical(&self.docs_preview_scroll))
                    .into_any_element()
            } else {
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .rounded(radius)
                    .border_1()
                    .border_color(border)
                    .overflow_hidden()
                    .child(
                        Editor::new(&editor)
                            .aria_label(tr!("docs_auth_ui.docs_editor_aria"))
                            .font_family(cx.theme().mono_font_family.clone())
                            .text_size(cx.theme().mono_font_size)
                            .size_full(),
                    )
                    .into_any_element()
            })
            .into_any_element()
    }

    fn render_settings_section(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let options = self.options.clone();
        let ws_cfg = workspaces::effective_workspace_config(cx);
        let eff_cfg = ws_cfg.with_request_options(&options);
        let parent_req = ws_cfg.request.clone();
        let parent_llm = ws_cfg.llm;
        let muted = cx.theme().muted_foreground;
        let border = cx.theme().border;
        let card_bg = cx.theme().group_box;
        let entity_id = cx.entity_id();

        let max_redir_input = window.use_keyed_state(
            ("req-settings-max-redirects", entity_id),
            cx,
            |window, cx| {
                let mut s =
                    InputState::new(window, cx).placeholder(parent_req.max_redirects.to_string());
                if let Some(v) = options.max_redirects {
                    s.set_value(v.to_string(), window, cx);
                }
                s
            },
        );
        let timeout_input =
            window.use_keyed_state(("req-settings-timeout", entity_id), cx, |window, cx| {
                let mut s =
                    InputState::new(window, cx).placeholder(parent_req.timeout_secs.to_string());
                if let Some(v) = options.timeout_secs {
                    s.set_value(v.to_string(), window, cx);
                }
                s
            });
        // Keep placeholders synchronized with workspace/global changes.
        let last_placeholders =
            window.use_keyed_state(("req-settings-placeholders", entity_id), cx, |_, _| {
                (parent_req.max_redirects, parent_req.timeout_secs)
            });
        let (prev_max, prev_to) = *last_placeholders.read(cx);
        if prev_max != parent_req.max_redirects {
            let ph = parent_req.max_redirects.to_string();
            max_redir_input.update(cx, |s, cx| s.set_placeholder(ph, window, cx));
            last_placeholders.update(cx, |v, _| v.0 = parent_req.max_redirects);
        }
        if prev_to != parent_req.timeout_secs {
            let ph = parent_req.timeout_secs.to_string();
            timeout_input.update(cx, |s, cx| s.set_placeholder(ph, window, cx));
            last_placeholders.update(cx, |v, _| v.1 = parent_req.timeout_secs);
        }

        let unix_socket_input =
            window.use_keyed_state(("req-settings-unix-socket", entity_id), cx, |window, cx| {
                let mut s = InputState::new(window, cx)
                    .placeholder(tr!("docs_auth_ui.unix_socket_placeholder"));
                if !options.unix_socket.is_empty() {
                    s.set_value(options.unix_socket.clone(), window, cx);
                }
                s
            });
        if unix_socket_input.read(cx).value().as_ref() != options.unix_socket.as_str() {
            let value = options.unix_socket.clone();
            unix_socket_input.update(cx, |s, cx| s.set_value(value, window, cx));
        }
        let _unix_socket_locale_sub = window.use_keyed_state(
            ("req-settings-unix-socket-locale", entity_id),
            cx,
            |window, cx| {
                let input = unix_socket_input.clone();
                cx.observe_global_in::<crate::i18n::Locale>(window, move |_, window, cx| {
                    input.update(cx, |s, cx| {
                        s.set_placeholder(tr!("docs_auth_ui.unix_socket_placeholder"), window, cx)
                    });
                })
            },
        );
        let weak_tab_r = cx.entity().downgrade();
        let _max_sub = window.use_keyed_state(("req-settings-max-sub", entity_id), cx, |_, cx| {
            cx.subscribe(&max_redir_input, move |_, input, ev: &InputEvent, cx| {
                if matches!(ev, InputEvent::Blur | InputEvent::PressEnter { .. })
                    && let Some(tab) = weak_tab_r.upgrade()
                {
                    let raw = input.read(cx).value().trim().to_string();
                    let parsed = (!raw.is_empty())
                        .then(|| raw.parse::<u32>().ok().map(|v| v.clamp(1, 50)))
                        .flatten();
                    tab.update(cx, |t, cx| {
                        let mut next = t.options.clone();
                        next.max_redirects = parsed;
                        t.set_options(next, cx);
                    });
                }
            })
        });
        let weak_tab_t = cx.entity().downgrade();
        let _timeout_sub =
            window.use_keyed_state(("req-settings-to-sub", entity_id), cx, |_, cx| {
                cx.subscribe(&timeout_input, move |_, input, ev: &InputEvent, cx| {
                    if matches!(ev, InputEvent::Blur | InputEvent::PressEnter { .. })
                        && let Some(tab) = weak_tab_t.upgrade()
                    {
                        let raw = input.read(cx).value().trim().to_string();
                        let parsed = (!raw.is_empty())
                            .then(|| raw.parse::<u64>().ok().map(|v| v.min(3600)))
                            .flatten();
                        tab.update(cx, |t, cx| {
                            let mut next = t.options.clone();
                            next.timeout_secs = parsed;
                            t.set_options(next, cx);
                        });
                    }
                })
            });

        let weak_tab_u = cx.entity().downgrade();
        let _unix_socket_sub =
            window.use_keyed_state(("req-settings-unix-socket-sub", entity_id), cx, |_, cx| {
                cx.subscribe(&unix_socket_input, move |_, input, ev: &InputEvent, cx| {
                    if matches!(ev, InputEvent::Change)
                        && let Some(tab) = weak_tab_u.upgrade()
                    {
                        let raw = input.read(cx).value().to_string();
                        tab.update(cx, |t, cx| {
                            if t.options.unix_socket != raw {
                                let mut next = t.options.clone();
                                next.unix_socket = raw;
                                t.set_options(next, cx);
                            }
                        });
                    }
                })
            });

        // Reusable DNS editor (reads effective workspace DNS as fallback, NOT raw global!)
        let weak_tab_dns_read = cx.entity().downgrade();
        let weak_tab_dns_write = cx.entity().downgrade();
        let initial_req_dns = options.dns.resolve_against(&parent_req.dns);
        let req_dns_editor =
            window.use_keyed_state(("req-settings-dns-editor", entity_id), cx, |window, cx| {
                DnsConfigEditor::new(
                    "req-dns",
                    initial_req_dns,
                    false,
                    move |cx| {
                        let parent_dns = workspaces::effective_request_settings(cx).dns;
                        weak_tab_dns_read
                            .upgrade()
                            .map(|t| t.read(cx).options.dns.resolve_against(&parent_dns))
                            .unwrap_or(parent_dns)
                    },
                    move |next_dns, cx| {
                        if let Some(tab) = weak_tab_dns_write.upgrade() {
                            tab.update(cx, |t, cx| {
                                let mut next = t.options.clone();
                                next.dns = match next_dns.mode {
                                    DnsMode::System => RequestDnsOverride::System,
                                    DnsMode::Custom => RequestDnsOverride::Custom {
                                        servers: next_dns.servers,
                                        strategy: next_dns.strategy,
                                        ip_strategy: next_dns.ip_strategy,
                                        timeout_ms: next_dns.timeout_ms,
                                        cache_enabled: next_dns.cache_enabled,
                                    },
                                };
                                t.set_options(next, cx);
                            });
                        }
                    },
                    window,
                    cx,
                )
            });

        // Reusable Hosts Resolve Overrides editor (per-request Append/Replace!)
        let weak_tab_hosts_read = cx.entity().downgrade();
        let weak_tab_hosts_write = cx.entity().downgrade();
        let weak_tab_hosts_inh = cx.entity().downgrade();
        let req_hosts_editor = window.use_keyed_state(
            ("req-settings-hosts-editor", entity_id),
            cx,
            |window, cx| {
                ResolveOverridesEditor::new(
                    "req-hosts",
                    move |cx| {
                        weak_tab_hosts_read
                            .upgrade()
                            .and_then(|t| t.read(cx).options.resolve_overrides.clone())
                            .unwrap_or_default()
                    },
                    move |rows, cx| {
                        if let Some(tab) = weak_tab_hosts_write.upgrade() {
                            tab.update(cx, |t, cx| {
                                let mut next = t.options.clone();
                                next.resolve_overrides = Some(rows);
                                t.set_options(next, cx);
                            });
                        }
                    },
                    Some(Rc::new(move |cx| {
                        let mode = weak_tab_hosts_inh
                            .upgrade()
                            .map(|t| t.read(cx).options.resolve_overrides_mode)
                            .unwrap_or(ListMergeMode::Append);
                        if mode == ListMergeMode::Append {
                            workspaces::effective_request_settings(cx).resolve_overrides
                        } else {
                            Vec::new()
                        }
                    })),
                    window,
                    cx,
                )
            },
        );

        // Reusable Proxy editor (per-request System / Manual / Direct!)
        let weak_tab_proxy_read = cx.entity().downgrade();
        let weak_tab_proxy_write = cx.entity().downgrade();
        let initial_req_proxy = options
            .proxy
            .clone()
            .unwrap_or_else(|| parent_req.proxy.clone());
        let req_proxy_editor = window.use_keyed_state(
            ("req-settings-proxy-editor", entity_id),
            cx,
            |window, cx| {
                ProxyConfigEditor::new(
                    "req-proxy",
                    initial_req_proxy,
                    move |cx| {
                        weak_tab_proxy_read
                            .upgrade()
                            .and_then(|t| t.read(cx).options.proxy.clone())
                            .unwrap_or_else(|| workspaces::effective_request_settings(cx).proxy)
                    },
                    move |proxy, cx| {
                        if let Some(tab) = weak_tab_proxy_write.upgrade() {
                            tab.update(cx, |t, cx| {
                                let mut next = t.options.clone();
                                next.proxy = Some(proxy);
                                t.set_options(next, cx);
                            });
                        }
                    },
                    window,
                    cx,
                )
            },
        );

        let scoped_row = |title: SharedString,
                          desc: SharedString,
                          parent_source: Option<SettingSource>,
                          overridden: bool,
                          control: AnyElement| {
            let accent = overridden
                .then(|| override_accent_color(SettingSource::Request, cx))
                .flatten();
            h_flex()
                .w_full()
                .items_stretch()
                .px_3p5()
                .py_2p5()
                .gap_3()
                .when_some(accent, |row, color| {
                    row.child(
                        div()
                            .w(px(3.))
                            .flex_none()
                            .self_stretch()
                            .rounded_full()
                            .bg(color),
                    )
                })
                .child(
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .items_center()
                        .justify_between()
                        .flex_wrap()
                        .gap_3()
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w(px(180.))
                                .gap_0p5()
                                .child(
                                    h_flex()
                                        .gap_1p5()
                                        .items_center()
                                        .flex_wrap()
                                        .child(
                                            div()
                                                .text_sm()
                                                .font_weight(FontWeight::MEDIUM)
                                                .child(title),
                                        )
                                        .when(overridden, |h| {
                                            h.child(source_tag(SettingSource::Request, cx))
                                        })
                                        .when_some(
                                            (!overridden).then_some(parent_source).flatten(),
                                            |h, src| h.child(inherited_tag(src, cx)),
                                        ),
                                )
                                .child(div().text_xs().text_color(muted).child(desc)),
                        )
                        .child(div().flex_none().child(control)),
                )
        };

        let tristate = |id: &'static str,
                        aria: SharedString,
                        value: Option<bool>,
                        on_change: fn(&mut RequestOptions, Option<bool>)| {
            let selected = match value {
                None => 0,
                Some(true) => 1,
                Some(false) => 2,
            };
            div()
                .id(id)
                .role(Role::Group)
                .aria_label(aria)
                .child(
                    TabBar::new(id)
                        .segmented()
                        .xsmall()
                        .selected_index(selected)
                        .on_click(cx.listener(move |this, ix: &usize, _, cx| {
                            let next_val = match ix {
                                1 => Some(true),
                                2 => Some(false),
                                _ => None,
                            };
                            let mut next = this.options.clone();
                            on_change(&mut next, next_val);
                            this.set_options(next, cx);
                        }))
                        .child(Tab::new().label(tr!("scope_settings.inherit_tab")))
                        .child(Tab::new().label(tr!("request_settings.on")))
                        .child(Tab::new().label(tr!("request_settings.off"))),
                )
                .into_any_element()
        };

        let switch_row = |id: &'static str,
                          title: SharedString,
                          desc: SharedString,
                          checked: bool,
                          is_non_default: bool,
                          on_change: fn(&mut RequestOptions, bool)| {
            let label = title.clone();
            scoped_row(
                title,
                desc,
                None,
                is_non_default,
                Switch::new(id)
                    .small()
                    .checked(checked)
                    .accessibility_label(label)
                    .on_click(cx.listener(move |this, val: &bool, _, cx| {
                        let val = *val;
                        let mut next = this.options.clone();
                        on_change(&mut next, val);
                        this.set_options(next, cx);
                    }))
                    .into_any_element(),
            )
        };

        let group_card = |heading: SharedString, items: Vec<AnyElement>| {
            let len = items.len();
            let mut card = v_flex()
                .w_full()
                .rounded(cx.theme().radius_lg)
                .border_1()
                .border_color(border)
                .bg(card_bg);
            for (ix, item) in items.into_iter().enumerate() {
                let is_last = ix + 1 == len;
                card = card.child(
                    div()
                        .w_full()
                        .when(!is_last, |d| {
                            d.border_b_1().border_color(border.opacity(0.7))
                        })
                        .child(item),
                );
            }
            v_flex()
                .w_full()
                .gap_1p5()
                .child(
                    div()
                        .px_0p5()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(muted)
                        .child(heading),
                )
                .child(card)
        };

        // --- Effective Summary Banner ---
        let dns_eff_summary: SharedString = match eff_cfg.request.dns.mode {
            DnsMode::System => tr!(
                "dns.ws_summary_system",
                source = source_label(eff_cfg.sources.dns)
            ),
            DnsMode::Custom => tr!(
                "dns.ws_summary_custom",
                count = eff_cfg
                    .request
                    .dns
                    .servers
                    .iter()
                    .filter(|s| s.enabled)
                    .count(),
                source = source_label(eff_cfg.sources.dns)
            ),
        };
        let timeout_eff_val: SharedString = if eff_cfg.request.timeout_secs == 0 {
            tr!("workspaces.overview_timeout_unlimited")
        } else {
            format!("{}s", eff_cfg.request.timeout_secs).into()
        };
        let summary_strip = h_flex()
            .w_full()
            .px_3()
            .py_2()
            .gap_1p5()
            .items_center()
            .flex_wrap()
            .rounded(cx.theme().radius)
            .border_1()
            .border_color(border)
            .bg(cx.theme().secondary.opacity(0.35))
            .child(
                div()
                    .text_xs()
                    .text_color(muted)
                    .child(tr!("workspaces.effective_summary_prefix")),
            )
            .child(Tag::secondary().xsmall().child(dns_eff_summary))
            .child(Tag::secondary().xsmall().child(format!(
                "Proxy: {} ({})",
                proxy_summary(&eff_cfg.request.proxy),
                source_label(eff_cfg.sources.proxy)
            )))
            .child(Tag::secondary().xsmall().child(format!(
                "TLS: {} ({})",
                if eff_cfg.request.verify_tls {
                    "ON"
                } else {
                    "OFF"
                },
                source_label(eff_cfg.sources.verify_tls)
            )))
            .child(Tag::secondary().xsmall().child(format!(
                "Timeout: {} ({})",
                timeout_eff_val,
                source_label(eff_cfg.sources.timeout_secs)
            )));

        // --- Section 1: Network (DNS, Hosts, Proxy, Unix Socket) ---
        let dns_overridden = !options.dns.is_default();
        let dns_seed_from_ws = parent_req.dns.clone();
        let dns_card = scoped_card_with_body(
            dns_overridden.then_some(SettingSource::Request),
            v_flex()
                .gap_2p5()
                .child(
                    h_flex()
                        .w_full()
                        .items_start()
                        .justify_between()
                        .gap_3()
                        .flex_wrap()
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w(px(180.))
                                .gap_0p5()
                                .child(
                                    h_flex()
                                        .gap_2()
                                        .items_center()
                                        .flex_wrap()
                                        .child(
                                            div()
                                                .text_sm()
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .child(tr!("dns.settings_title")),
                                        )
                                        .child(if dns_overridden {
                                            source_tag(SettingSource::Request, cx)
                                        } else {
                                            inherited_tag(ws_cfg.sources.dns, cx)
                                        }),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(muted)
                                        .child(tr!("dns.settings_desc")),
                                ),
                        )
                        .child(if dns_overridden {
                            Button::new("req-dns-reset")
                                .ghost()
                                .xsmall()
                                .label(tr!("scope_settings.reset_inherit"))
                                .accessibility_label(tr!(
                                    "scope_settings.reset_inherit_aria",
                                    name = tr!("dns.settings_title")
                                ))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    let mut next = this.options.clone();
                                    next.dns = RequestDnsOverride::FollowGlobal;
                                    this.set_options(next, cx);
                                }))
                        } else {
                            let seed = dns_seed_from_ws.clone();
                            Button::new("req-dns-override")
                                .outline()
                                .xsmall()
                                .label(tr!("scope_settings.override_action"))
                                .accessibility_label(tr!("dns.settings_title"))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    let mut next = this.options.clone();
                                    next.dns = match seed.mode {
                                        DnsMode::System => RequestDnsOverride::System,
                                        DnsMode::Custom => RequestDnsOverride::custom_from(&seed),
                                    };
                                    this.set_options(next, cx);
                                }))
                        }),
                )
                .child(if !dns_overridden {
                    render_dns_preview(&eff_cfg.request.dns, cx)
                } else {
                    let is_custom = matches!(options.dns, RequestDnsOverride::Custom { .. });
                    let dns_mode_idx = usize::from(is_custom);
                    let seed_for_custom = dns_seed_from_ws.clone();
                    let mode_tabs = div()
                        .id("req-settings-dns-mode")
                        .role(Role::Group)
                        .aria_label(tr!("dns.mode"))
                        .child(
                            TabBar::new("req-settings-dns-mode-tabs")
                                .segmented()
                                .xsmall()
                                .selected_index(dns_mode_idx)
                                .on_click(cx.listener(move |this, ix: &usize, _, cx| {
                                    let mut next = this.options.clone();
                                    next.dns = if *ix == 0 {
                                        RequestDnsOverride::System
                                    } else {
                                        match &this.options.dns {
                                            RequestDnsOverride::Custom { .. } => {
                                                this.options.dns.clone()
                                            }
                                            _ => RequestDnsOverride::custom_from(&seed_for_custom),
                                        }
                                    };
                                    this.set_options(next, cx);
                                }))
                                .child(Tab::new().label(tr!("dns.mode_system")))
                                .child(Tab::new().label(tr!("dns.mode_custom"))),
                        );
                    v_flex()
                        .w_full()
                        .gap_2p5()
                        .child(
                            h_flex()
                                .w_full()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(FontWeight::MEDIUM)
                                        .child(tr!("dns.mode")),
                                )
                                .child(mode_tabs),
                        )
                        .when(!is_custom, |v| {
                            v.child(render_dns_preview(&DnsSettings::default(), cx))
                        })
                        .when(is_custom, |v| v.child(req_dns_editor))
                        .into_any_element()
                }),
            cx,
        );

        let hosts_overridden = options.resolve_overrides.is_some();
        let weak_tab_merge = cx.entity().downgrade();
        let hosts_card = scoped_card_with_body(
            hosts_overridden.then_some(SettingSource::Request),
            v_flex()
                .gap_2p5()
                .child(
                    h_flex()
                        .w_full()
                        .items_start()
                        .justify_between()
                        .gap_3()
                        .flex_wrap()
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w(px(180.))
                                .gap_0p5()
                                .child(
                                    h_flex()
                                        .gap_2()
                                        .items_center()
                                        .flex_wrap()
                                        .child(
                                            div()
                                                .text_sm()
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .child(tr!("docs_auth_ui.resolve_overrides_title")),
                                        )
                                        .child(if hosts_overridden {
                                            source_tag(SettingSource::Request, cx)
                                        } else {
                                            inherited_tag(ws_cfg.sources.resolve_overrides, cx)
                                        }),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(muted)
                                        .child(tr!("scope_settings.req_hosts_desc")),
                                ),
                        )
                        .child(if hosts_overridden {
                            Button::new("req-hosts-reset")
                                .ghost()
                                .xsmall()
                                .label(tr!("scope_settings.reset_inherit"))
                                .accessibility_label(tr!(
                                    "scope_settings.reset_inherit_aria",
                                    name = tr!("docs_auth_ui.resolve_overrides_title")
                                ))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    let mut next = this.options.clone();
                                    next.resolve_overrides = None;
                                    next.resolve_overrides_mode = ListMergeMode::Append;
                                    this.set_options(next, cx);
                                }))
                        } else {
                            Button::new("req-hosts-override")
                                .outline()
                                .xsmall()
                                .label(tr!("scope_settings.override_action"))
                                .accessibility_label(tr!("docs_auth_ui.resolve_overrides_title"))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    let mut next = this.options.clone();
                                    next.resolve_overrides = Some(Vec::<KeyValue>::new());
                                    next.resolve_overrides_mode = ListMergeMode::Append;
                                    this.set_options(next, cx);
                                }))
                        }),
                )
                .child(if !hosts_overridden {
                    render_resolve_overrides_preview(&eff_cfg.request.resolve_overrides, cx)
                } else {
                    v_flex()
                        .w_full()
                        .gap_2()
                        .child(render_list_merge_mode_row(
                            "req-hosts-merge",
                            options.resolve_overrides_mode,
                            move |mode, _, cx| {
                                if let Some(tab) = weak_tab_merge.upgrade() {
                                    tab.update(cx, |t, cx| {
                                        let mut next = t.options.clone();
                                        next.resolve_overrides_mode = mode;
                                        t.set_options(next, cx);
                                    });
                                }
                            },
                            cx,
                        ))
                        .child(req_hosts_editor)
                        .into_any_element()
                }),
            cx,
        );

        let proxy_overridden = options.proxy.is_some();
        let proxy_seed = parent_req.proxy.clone();
        let proxy_card = scoped_card_with_body(
            proxy_overridden.then_some(SettingSource::Request),
            v_flex()
                .gap_2p5()
                .child(
                    h_flex()
                        .w_full()
                        .items_start()
                        .justify_between()
                        .gap_3()
                        .flex_wrap()
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w(px(180.))
                                .gap_0p5()
                                .child(
                                    h_flex()
                                        .gap_2()
                                        .items_center()
                                        .flex_wrap()
                                        .child(
                                            div()
                                                .text_sm()
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .child(tr!("settings.proxy")),
                                        )
                                        .child(if proxy_overridden {
                                            source_tag(SettingSource::Request, cx)
                                        } else {
                                            inherited_tag(ws_cfg.sources.proxy, cx)
                                        }),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(muted)
                                        .child(tr!("scope_settings.req_proxy_desc")),
                                ),
                        )
                        .child(if proxy_overridden {
                            Button::new("req-proxy-reset")
                                .ghost()
                                .xsmall()
                                .label(tr!("scope_settings.reset_inherit"))
                                .accessibility_label(tr!(
                                    "scope_settings.reset_inherit_aria",
                                    name = tr!("settings.proxy")
                                ))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    let mut next = this.options.clone();
                                    next.proxy = None;
                                    this.set_options(next, cx);
                                }))
                        } else {
                            let seed: ProxySettings = proxy_seed.clone();
                            Button::new("req-proxy-override")
                                .outline()
                                .xsmall()
                                .label(tr!("scope_settings.override_action"))
                                .accessibility_label(tr!("settings.proxy"))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    let mut next = this.options.clone();
                                    next.proxy = Some(seed.clone());
                                    this.set_options(next, cx);
                                }))
                        }),
                )
                .child(if proxy_overridden {
                    req_proxy_editor.into_any_element()
                } else {
                    render_proxy_preview(&eff_cfg.request.proxy, cx)
                }),
            cx,
        );

        let unix_socket_disabled = cfg!(windows);
        let unix_socket_desc = if unix_socket_disabled {
            tr!("docs_auth_ui.unix_socket_windows_hint")
        } else {
            tr!("docs_auth_ui.unix_socket_hint")
        };
        let unix_overridden = !options.unix_socket.trim().is_empty();
        let unix_card = scoped_card_with_body(
            unix_overridden.then_some(SettingSource::Request),
            v_flex().child(
                h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .flex_wrap()
                    .gap_3()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w(px(180.))
                            .gap_0p5()
                            .child(
                                h_flex()
                                    .gap_1p5()
                                    .items_center()
                                    .child(
                                        div()
                                            .text_sm()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .child(tr!("docs_auth_ui.unix_socket")),
                                    )
                                    .when(unix_overridden, |h| {
                                        h.child(source_tag(SettingSource::Request, cx))
                                    }),
                            )
                            .child(div().text_xs().text_color(muted).child(unix_socket_desc)),
                    )
                    .child(
                        div().w(px(220.)).flex_none().child(
                            Input::new(&unix_socket_input)
                                .small()
                                .disabled(unix_socket_disabled)
                                .aria_label(tr!("docs_auth_ui.unix_socket")),
                        ),
                    ),
            ),
            cx,
        );

        let network_section = v_flex()
            .w_full()
            .gap_2p5()
            .child(
                div()
                    .px_0p5()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(muted)
                    .child(tr!("scope_settings.group_network")),
            )
            .child(dns_card)
            .child(hosts_card)
            .child(proxy_card)
            .child(unix_card);

        // --- Section 2: Protocol & Security ---
        let http_tabs = TabBar::new("req-settings-http")
            .segmented()
            .xsmall()
            .selected_index(
                HttpVersionPref::ALL
                    .iter()
                    .position(|p| *p == options.http_version)
                    .unwrap_or(0),
            )
            .on_click(cx.listener(|this, ix: &usize, _, cx| {
                if let Some(pref) = HttpVersionPref::ALL.get(*ix).copied() {
                    let mut next = this.options.clone();
                    next.http_version = pref;
                    this.set_options(next, cx);
                }
            }))
            .children(HttpVersionPref::ALL.iter().map(|p| {
                let label: SharedString = match p {
                    HttpVersionPref::Auto => tr!("scope_settings.inherit_tab"),
                    other => other.label().into(),
                };
                Tab::new().label(label)
            }));

        let tls_tabs = TabBar::new("req-settings-tls")
            .segmented()
            .xsmall()
            .selected_index(
                TlsVersionPref::ALL
                    .iter()
                    .position(|p| *p == options.tls_version)
                    .unwrap_or(0),
            )
            .on_click(cx.listener(|this, ix: &usize, _, cx| {
                if let Some(pref) = TlsVersionPref::ALL.get(*ix).copied() {
                    let mut next = this.options.clone();
                    next.tls_version = pref;
                    this.set_options(next, cx);
                }
            }))
            .children(TlsVersionPref::ALL.iter().map(|p| {
                let label: SharedString = match p {
                    TlsVersionPref::Auto => tr!("scope_settings.inherit_tab"),
                    other => other.label().into(),
                };
                Tab::new().label(label)
            }));

        let max_redir_reset = max_redir_input.clone();
        let timeout_reset = timeout_input.clone();
        let unix_socket_reset = unix_socket_input.clone();

        let parent_llm_content_label = match parent_llm.content_mode {
            LlmContentMode::Rendered => tr!("llm_view.content_rendered"),
            LlmContentMode::Extracted => tr!("llm_view.content_extracted"),
            LlmContentMode::Raw => tr!("llm_view.content_raw"),
        };
        let parent_llm_view_label = match parent_llm.view_mode {
            LlmViewMode::Concise => tr!("llm_view.view_concise"),
            LlmViewMode::Advanced => tr!("llm_view.view_advanced"),
        };
        let llm_content_tabs = div()
            .id("req-settings-llm-content")
            .role(Role::Group)
            .aria_label(tr!("llm_view.content_mode"))
            .child(
                TabBar::new("req-settings-llm-content-tabs")
                    .segmented()
                    .xsmall()
                    .selected_index(match options.llm_content_mode {
                        None => 0,
                        Some(m) => m.index() + 1,
                    })
                    .on_click(cx.listener(|this, ix: &usize, _, cx| {
                        let next_mode = if *ix == 0 {
                            None
                        } else {
                            Some(LlmContentMode::from_index(*ix - 1))
                        };
                        let mut next = this.options.clone();
                        next.llm_content_mode = next_mode;
                        this.set_options(next, cx);
                    }))
                    .child(Tab::new().label(tr!("scope_settings.inherit_tab")))
                    .child(Tab::new().label(tr!("llm_view.content_rendered")))
                    .child(Tab::new().label(tr!("llm_view.content_extracted")))
                    .child(Tab::new().label(tr!("llm_view.content_raw"))),
            );
        let llm_view_dimmed = eff_cfg.llm.content_mode == LlmContentMode::Raw;
        let llm_view_tabs = div()
            .id("req-settings-llm-view")
            .role(Role::Group)
            .aria_label(tr!("llm_view.view_mode"))
            .when(llm_view_dimmed, |d| d.opacity(0.5))
            .child(
                TabBar::new("req-settings-llm-view-tabs")
                    .segmented()
                    .xsmall()
                    .selected_index(match options.llm_view_mode {
                        None => 0,
                        Some(m) => m.index() + 1,
                    })
                    .on_click(cx.listener(|this, ix: &usize, _, cx| {
                        let next_mode = if *ix == 0 {
                            None
                        } else {
                            Some(LlmViewMode::from_index(*ix - 1))
                        };
                        let mut next = this.options.clone();
                        next.llm_view_mode = next_mode;
                        this.set_options(next, cx);
                    }))
                    .child(Tab::new().label(tr!("scope_settings.inherit_tab")))
                    .child(Tab::new().label(tr!("llm_view.view_concise")))
                    .child(Tab::new().label(tr!("llm_view.view_advanced"))),
            );

        v_flex()
            .gap_3()
            .pb_4()
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child(tr!("request_settings.default_global_link")),
                    )
                    .child(
                        Button::new("req-settings-reset")
                            .ghost()
                            .xsmall()
                            .label(tr!("request_settings.reset"))
                            .disabled(options.is_default())
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.set_options(RequestOptions::default(), cx);
                                max_redir_reset.update(cx, |s, cx| s.set_value("", window, cx));
                                timeout_reset.update(cx, |s, cx| s.set_value("", window, cx));
                                unix_socket_reset.update(cx, |s, cx| s.set_value("", window, cx));
                            })),
                    ),
            )
            .child(summary_strip)
            // 1. Network (exact same top section as Global & Workspace!)
            .child(network_section)
            // 2. Protocol & Security
            .child(group_card(
                tr!("scope_settings.group_protocol"),
                vec![
                    scoped_row(
                        tr!("request_settings.http_version"),
                        tr!(
                            "scope_settings.effective_from",
                            source = source_label(ws_cfg.sources.http_version),
                            value = match parent_req.http_version {
                                HttpVersionPref::Auto => tr!("url_bar.http_version_auto"),
                                other => other.label().into(),
                            }
                        ),
                        Some(ws_cfg.sources.http_version),
                        options.http_version != HttpVersionPref::Auto,
                        http_tabs.into_any_element(),
                    )
                    .into_any_element(),
                    scoped_row(
                        tr!("request_settings.tls_version"),
                        tr!(
                            "scope_settings.effective_from",
                            source = source_label(ws_cfg.sources.tls_version),
                            value = match parent_req.tls_version {
                                TlsVersionPref::Auto => tr!("url_bar.http_version_auto"),
                                other => other.label().into(),
                            }
                        ),
                        Some(ws_cfg.sources.tls_version),
                        options.tls_version != TlsVersionPref::Auto,
                        tls_tabs.into_any_element(),
                    )
                    .into_any_element(),
                    scoped_row(
                        tr!("request_settings.verify_tls"),
                        tr!(
                            "scope_settings.effective_from",
                            source = source_label(ws_cfg.sources.verify_tls),
                            value = if parent_req.verify_tls {
                                tr!("request_settings.on")
                            } else {
                                tr!("request_settings.off")
                            }
                        ),
                        Some(ws_cfg.sources.verify_tls),
                        options.verify_tls.is_some(),
                        tristate(
                            "req-settings-verify-tls",
                            tr!("request_settings.verify_tls"),
                            options.verify_tls,
                            |o, v| o.verify_tls = v,
                        ),
                    )
                    .into_any_element(),
                    scoped_row(
                        tr!("request_settings.disable_pq"),
                        tr!("request_settings.disable_pq_desc"),
                        Some(ws_cfg.sources.disable_post_quantum),
                        options.effective_disable_pq_override().is_some(),
                        tristate(
                            "req-settings-disable-pq",
                            tr!("request_settings.disable_pq"),
                            options.effective_disable_pq_override(),
                            |o, v| {
                                o.disable_post_quantum_override = v;
                                o.disable_post_quantum = v.unwrap_or(false);
                            },
                        ),
                    )
                    .into_any_element(),
                    switch_row(
                        "req-settings-fresh-conn",
                        tr!("request_settings.fresh_connection"),
                        tr!("request_settings.fresh_connection_desc"),
                        options.fresh_connection,
                        options.fresh_connection,
                        |o, v| o.fresh_connection = v,
                    )
                    .into_any_element(),
                    switch_row(
                        "req-settings-sec-probe",
                        tr!("request_settings.security_probe"),
                        tr!("request_settings.security_probe_desc"),
                        options.security_probe,
                        options.security_probe,
                        |o, v| o.security_probe = v,
                    )
                    .into_any_element(),
                ],
            ))
            // 3. Timeouts & Redirects
            .child(group_card(
                tr!("scope_settings.group_redirects"),
                vec![
                    scoped_row(
                        tr!("request_settings.timeout_secs"),
                        tr!(
                            "scope_settings.effective_from",
                            source = source_label(ws_cfg.sources.timeout_secs),
                            value = if parent_req.timeout_secs == 0 {
                                tr!("workspaces.overview_timeout_unlimited")
                            } else {
                                format!("{}s", parent_req.timeout_secs).into()
                            }
                        ),
                        Some(ws_cfg.sources.timeout_secs),
                        options.timeout_secs.is_some(),
                        div()
                            .w(px(96.))
                            .child(
                                Input::new(&timeout_input)
                                    .small()
                                    .aria_label(tr!("request_settings.timeout_secs")),
                            )
                            .into_any_element(),
                    )
                    .into_any_element(),
                    scoped_row(
                        tr!("request_settings.follow_redirects"),
                        tr!(
                            "scope_settings.effective_from",
                            source = source_label(ws_cfg.sources.follow_redirects),
                            value = if parent_req.follow_redirects {
                                tr!("request_settings.on")
                            } else {
                                tr!("request_settings.off")
                            }
                        ),
                        Some(ws_cfg.sources.follow_redirects),
                        options.follow_redirects.is_some(),
                        tristate(
                            "req-settings-follow-redir",
                            tr!("request_settings.follow_redirects"),
                            options.follow_redirects,
                            |o, v| o.follow_redirects = v,
                        ),
                    )
                    .into_any_element(),
                    scoped_row(
                        tr!("request_settings.max_redirects"),
                        tr!(
                            "scope_settings.effective_from",
                            source = source_label(ws_cfg.sources.max_redirects),
                            value = parent_req.max_redirects.to_string()
                        ),
                        Some(ws_cfg.sources.max_redirects),
                        options.max_redirects.is_some(),
                        div()
                            .w(px(96.))
                            .child(
                                Input::new(&max_redir_input)
                                    .small()
                                    .aria_label(tr!("request_settings.max_redirects")),
                            )
                            .into_any_element(),
                    )
                    .into_any_element(),
                    switch_row(
                        "req-settings-orig-method",
                        tr!("request_settings.follow_original_method"),
                        tr!("request_settings.follow_original_method_desc"),
                        options.follow_original_method,
                        options.follow_original_method,
                        |o, v| o.follow_original_method = v,
                    )
                    .into_any_element(),
                    switch_row(
                        "req-settings-follow-auth",
                        tr!("request_settings.follow_auth_header"),
                        tr!("request_settings.follow_auth_header_desc"),
                        options.follow_auth_header,
                        options.follow_auth_header,
                        |o, v| o.follow_auth_header = v,
                    )
                    .into_any_element(),
                    switch_row(
                        "req-settings-strip-referer",
                        tr!("request_settings.remove_referer"),
                        tr!("request_settings.remove_referer_desc"),
                        options.remove_referer_on_redirect,
                        options.remove_referer_on_redirect,
                        |o, v| o.remove_referer_on_redirect = v,
                    )
                    .into_any_element(),
                ],
            ))
            // 4. Cookies & Behavior
            .child(group_card(
                tr!("scope_settings.group_cookies"),
                vec![
                    scoped_row(
                        tr!("settings.cookies_enabled"),
                        tr!("scope_settings.req_cookies_desc"),
                        Some(ws_cfg.sources.cookies_enabled),
                        options.effective_cookies_override().is_some(),
                        tristate(
                            "req-settings-cookies",
                            tr!("settings.cookies_enabled"),
                            options.effective_cookies_override(),
                            |o, v| {
                                o.cookies_enabled = v;
                                o.disable_cookies = v == Some(false);
                            },
                        ),
                    )
                    .into_any_element(),
                    switch_row(
                        "req-settings-encode-url",
                        tr!("request_settings.encode_url"),
                        tr!("request_settings.encode_url_desc"),
                        options.encode_url,
                        !options.encode_url,
                        |o, v| o.encode_url = v,
                    )
                    .into_any_element(),
                ],
            ))
            // 5. LLM Response Display
            .child(group_card(
                tr!("llm_view.settings_group"),
                vec![
                    scoped_row(
                        tr!("llm_view.content_mode"),
                        tr!(
                            "scope_settings.effective_from",
                            source = source_label(ws_cfg.sources.llm_content_mode),
                            value = parent_llm_content_label
                        ),
                        Some(ws_cfg.sources.llm_content_mode),
                        options.llm_content_mode.is_some(),
                        llm_content_tabs.into_any_element(),
                    )
                    .into_any_element(),
                    scoped_row(
                        tr!("llm_view.view_mode"),
                        tr!(
                            "scope_settings.effective_from",
                            source = source_label(ws_cfg.sources.llm_view_mode),
                            value = parent_llm_view_label
                        ),
                        Some(ws_cfg.sources.llm_view_mode),
                        options.llm_view_mode.is_some(),
                        llm_view_tabs.into_any_element(),
                    )
                    .into_any_element(),
                    scoped_row(
                        tr!("llm_view.parse_think_tags"),
                        tr!("llm_view.parse_think_tags_desc"),
                        Some(ws_cfg.sources.llm_parse_think_tags),
                        options.llm_parse_think_tags.is_some(),
                        tristate(
                            "req-settings-llm-think",
                            tr!("llm_view.parse_think_tags"),
                            options.llm_parse_think_tags,
                            |o, v| o.llm_parse_think_tags = v,
                        ),
                    )
                    .into_any_element(),
                ],
            ))
            .into_any_element()
    }
}

/// 鉴权类型的显示名（继承提示用）。
pub(crate) fn auth_kind_label(auth: &AuthConfig) -> SharedString {
    match auth {
        AuthConfig::Inherit => tr!("request.auth_inherit"),
        AuthConfig::None => tr!("request.auth_none"),
        AuthConfig::Bearer { .. } => tr!("request.auth_bearer"),
        AuthConfig::Basic { .. } => tr!("request.auth_basic"),
        AuthConfig::Digest { .. } => tr!("request.auth_digest"),
        AuthConfig::AwsSigV4 { .. } => tr!("request.auth_aws_sigv4"),
        AuthConfig::OAuth2 { .. } => tr!("request.auth_oauth2"),
        AuthConfig::JwtBearer { .. } => tr!("request.auth_jwt_bearer"),
        AuthConfig::ApiKey { .. } => tr!("request.auth_api_key"),
    }
}
