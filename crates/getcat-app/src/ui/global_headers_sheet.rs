//! "Global Headers" drawer: manages workspace-scoped custom headers (`workspace.meta.json`)
//! alongside the linked system default headers (`DEFAULT_HEADERS`).
//!
//! Follows the same entity-per-drawer pattern as [`crate::ui::variables_sheet`] and
//! [`crate::ui::folder_settings_sheet`]: reads and writes go directly through
//! [`crate::state::workspaces`], and `WorkspacesHandle` / `SettingsHandle` observers keep the
//! drawer synchronized across workspace switches, Git hot-reloads, and Request pane toggles.

use getcat_core::http::{DEFAULT_HEADERS, default_header_enabled};
use gpui_kit::component::{
    ActiveTheme, Sizable, alert::Alert, checkbox::Checkbox, h_flex, tag::Tag, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, FontWeight, InteractiveElement as _,
    IntoElement, ParentElement, Render, SharedString, StatefulInteractiveElement as _, Styled,
    Subscription, Window, div, relative,
};

use crate::i18n::{Locale, tr};
use crate::state::settings::{self, SettingsHandle};
use crate::state::workspaces::{self, WorkspacesHandle};
use crate::ui::kv_table::{
    DEFAULT_COLUMN_FRACTIONS, KvPlaceholder, KvTable, KvTableEvent, TABLE_SIZE,
};
use crate::ui::request_pane::toggle_default_header;
use crate::ui::section_label;

/// Drawer width matching `VariablesSheet` so the 3-column KV table has room for key, value, and description.
pub const GLOBAL_HEADERS_SHEET_WIDTH: f32 = 640.;

pub struct GlobalHeadersSheet {
    headers: Entity<KvTable>,
    _subs: Vec<Subscription>,
}

impl GlobalHeadersSheet {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let headers = cx.new(|cx| KvTable::new(KvPlaceholder::Header, window, cx));
        let subs = vec![
            cx.subscribe_in(&headers, window, |this, _, _: &KvTableEvent, _, cx| {
                if !workspaces::is_read_only(cx) {
                    let values = this.headers.read(cx).values(cx);
                    let _ = workspaces::update_active_global_headers(values, cx);
                }
                cx.notify();
            }),
            // Sync if workspace switches or workspace.meta.json reloads externally (e.g. Git pull).
            cx.observe_global_in::<WorkspacesHandle>(window, |this, window, cx| {
                this.sync_from_workspace(window, cx);
            }),
            // Keep system default header checkboxes synchronized with Request Headers pane toggles.
            cx.observe_global_in::<SettingsHandle>(window, |_, _, cx| cx.notify()),
            cx.observe_global_in::<Locale>(window, |_, _, cx| cx.notify()),
        ];
        let mut sheet = Self {
            headers,
            _subs: subs,
        };
        sheet.sync_from_workspace(window, cx);
        sheet
    }

    #[cfg(test)]
    pub fn headers(&self) -> &Entity<KvTable> {
        &self.headers
    }

    /// Reloads the table from the active workspace's metadata when opening the drawer.
    pub fn load(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sync_from_workspace(window, cx);
    }

    fn sync_from_workspace(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let stored = workspaces::global_headers(cx);
        if stored != self.headers.read(cx).values(cx).as_slice() {
            let owned = stored.to_vec();
            self.headers
                .update(cx, |t, cx| t.set_values(&owned, window, cx));
        }
        cx.notify();
    }

    fn render_system_default_headers(&self, cx: &mut Context<Self>) -> AnyElement {
        let disabled = &settings::current(cx).request.disabled_default_headers;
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
                    .child(tr!("global_headers.system_defaults_desc")),
            )
            .child(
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
                                    && table.has_enabled_key_ignore_ascii_case(key_name, cx);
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
                                        Checkbox::new(("sheet-default-header", ix))
                                            .checked(enabled)
                                            .tooltip(tr!("kv.enabled"))
                                            .on_click(cx.listener(
                                                move |_, checked: &bool, _, cx| {
                                                    let key_lower = key_name.to_ascii_lowercase();
                                                    toggle_default_header(&key_lower, *checked, cx);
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
                                                    .when(is_overridden, |d| d.line_through())
                                                    .child(*value),
                                            )
                                            .when(is_overridden, |h| {
                                                h.child(div().flex_none().text_xs().child(tr!(
                                                    "global_headers.overridden_by_global"
                                                )))
                                            }),
                                    ),
                            )
                            .child(div().w_8().flex_none())
                            }),
                    ),
            )
            .into_any_element()
    }

    fn render_readonly_custom_headers(&self, cx: &App) -> AnyElement {
        let headers = workspaces::global_headers(cx);
        let muted = cx.theme().muted_foreground;
        if headers.is_empty() {
            return div()
                .py_2()
                .text_xs()
                .text_color(muted)
                .child(tr!("global_headers.empty_readonly"))
                .into_any_element();
        }
        let row_border = cx.theme().table_row_border;
        let last = headers.len().saturating_sub(1);
        v_flex()
            .w_full()
            .rounded(cx.theme().radius)
            .border_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().table)
            .overflow_hidden()
            .children(headers.iter().enumerate().map(|(ix, h)| {
                let inactive = !h.enabled;
                h_flex()
                    .w_full()
                    .h(TABLE_SIZE.table_row_height())
                    .flex_none()
                    .when(ix < last, |d| d.border_b_1().border_color(row_border))
                    .text_sm()
                    .px_3()
                    .gap_2()
                    .child(
                        div()
                            .flex_none()
                            .flex_basis(relative(DEFAULT_COLUMN_FRACTIONS[0]))
                            .min_w_0()
                            .truncate()
                            .when(inactive, |d| d.text_color(muted))
                            .child(h.key.clone()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .when(inactive, |d| d.text_color(muted))
                            .child(h.value.clone()),
                    )
                    .when(!h.description.trim().is_empty(), |r| {
                        r.child(
                            div()
                                .flex_none()
                                .text_xs()
                                .text_color(muted)
                                .truncate()
                                .child(h.description.clone()),
                        )
                    })
            }))
            .into_any_element()
    }
}

impl Render for GlobalHeadersSheet {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let read_only = workspaces::is_read_only(cx);
        let ws_name: SharedString = workspaces::active_workspace_name(cx)
            .map(|s| s.to_string().into())
            .unwrap_or_else(|| tr!("request.global_headers_workspace"));

        v_flex()
            .id("global-headers-sheet")
            .size_full()
            .gap_4()
            .overflow_y_scroll()
            .child(
                v_flex()
                    .gap_1()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(ws_name),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child(tr!("global_headers.description")),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child(tr!("global_headers.secret_hint")),
                    ),
            )
            .when(read_only, |v| {
                v.child(
                    Alert::warning(
                        "global-headers-readonly",
                        tr!("global_headers.read_only_notice"),
                    )
                    .xsmall(),
                )
            })
            .child(self.render_system_default_headers(cx))
            .child(
                v_flex()
                    .gap_2()
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(section_label(tr!("global_headers.custom_title"), cx))
                            .child(
                                Tag::secondary()
                                    .xsmall()
                                    .child(tr!("request.global_headers_workspace")),
                            ),
                    )
                    .child(if read_only {
                        self.render_readonly_custom_headers(cx)
                    } else {
                        self.headers.clone().into_any_element()
                    }),
            )
            .child(h_flex().h_2())
    }
}
