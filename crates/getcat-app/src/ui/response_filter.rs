//! 响应 Body 的 JSONPath 过滤条与「添加提取规则」对话框（状态见 `state::response_filter`）。

use std::cell::Cell;
use std::rc::Rc;

use getcat_core::model::VarScope;
use gpui_kit::component::{
    ActiveTheme, Disableable, IndexPath, Sizable, WindowExt,
    button::{Button, ButtonVariants},
    checkbox::Checkbox,
    dialog::{DialogAction, DialogClose, DialogFooter},
    h_flex,
    input::{Editor, Input, InputState},
    select::{Select, SelectState},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, AppContext as _, Context, Focusable as _, FontWeight, IntoElement, ParentElement,
    SharedString, Styled, Window, div,
};

use crate::OpenEnvironments;
use crate::i18n::tr;
use crate::state::request_tab::RequestTab;
use crate::state::response_filter::FilterStatus;
use crate::ui::ops_table::scope_label;

const PREVIEW_MAX_CHARS: usize = 80;

fn truncate_preview(value: &str) -> String {
    let mut chars = value.chars();
    let head: String = chars.by_ref().take(PREVIEW_MAX_CHARS).collect();
    if chars.next().is_some() {
        format!("{head}…")
    } else {
        head
    }
}

impl RequestTab {
    /// Body 页签下的过滤条：输入框 + 「添加提取规则」+ 状态 / 错误行。
    pub(crate) fn render_filter_bar(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let input = self.ensure_filter_input(window, cx);
        let muted = cx.theme().muted_foreground;
        let can_extract = self.filter.simple_path(cx).is_some();
        let (line, danger) = match &self.filter.status {
            FilterStatus::Off => (None, false),
            FilterStatus::Matches(n) => (Some(tr!("response.filter_matches", count = n)), false),
            FilterStatus::Error(e) => (Some(e.clone()), true),
            FilterStatus::Unavailable(e) => (Some(e.clone()), false),
        };
        v_flex()
            .px_3()
            .py_1p5()
            .gap_1()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(
                        div().flex_1().min_w_0().child(
                            Input::new(&input)
                                .small()
                                .cleanable(true)
                                .aria_label(tr!("response.filter_aria")),
                        ),
                    )
                    .child(
                        Button::new("extract-filter-variable")
                            .outline()
                            .xsmall()
                            .label(tr!("response.add_extract_rule"))
                            .accessibility_label(tr!("response.add_extract_rule"))
                            .tooltip(if can_extract {
                                tr!("response.extract_variable_tooltip")
                            } else {
                                tr!("response.extract_variable_unavailable")
                            })
                            .disabled(!can_extract)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.prompt_extract_variable(window, cx)
                            })),
                    ),
            )
            .when_some(line, |v, text| {
                v.child(
                    div()
                        .text_xs()
                        .text_color(if danger { cx.theme().danger } else { muted })
                        .child(text),
                )
            })
            .into_any_element()
    }

    /// 过滤命中时正文区显示的只读结果。
    pub(crate) fn render_filter_output(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let output = self.ensure_filter_output(window, cx);
        Editor::new(&output)
            .aria_label(tr!("response.filter_result_aria"))
            .font_family(cx.theme().mono_font_family.clone())
            .text_size(cx.theme().mono_font_size)
            .readonly(true)
            .size_full()
            .into_any_element()
    }

    /// 添加提取规则对话框：展示路径、当前命中值、作用域校验（无环境 / 未归属文件夹时给出明确提示
    /// 与快捷切换，绝不静默扩大写入范围）以及可选「同时立即写入本次响应的值」。
    fn prompt_extract_variable(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if window.has_active_dialog(cx) {
            return;
        }
        let Some(path) = self.filter.simple_path(cx) else {
            return;
        };
        let current_value = self.current_filter_extract_preview(cx).map(|(_, val)| val);
        let name =
            cx.new(|cx| InputState::new(window, cx).placeholder(tr!("response.extract_name")));
        let options: Vec<String> = VarScope::ALL
            .iter()
            .map(|s| scope_label(*s).to_string())
            .collect();
        let scope = cx.new(|cx| {
            SelectState::new(
                options,
                Some(IndexPath::new(VarScope::Environment.index())),
                window,
                cx,
            )
        });
        let write_now = Rc::new(Cell::new(false));
        let tab_focus = self.focus_handle(cx);
        let weak = cx.entity().downgrade();
        let name_for_focus = name.clone();
        window.open_dialog(cx, move |dialog, _, _| {
            let name_for_content = name.clone();
            let scope_for_content = scope.clone();
            let write_now_for_content = write_now.clone();
            let weak_for_content = weak.clone();
            let tab_focus_for_content = tab_focus.clone();
            let path_display: SharedString = path.clone().into();
            let value_preview = current_value.clone();
            let value_for_ok = current_value.clone();
            let name_for_ok = name.clone();
            let scope_for_ok = scope.clone();
            let write_now_for_ok = write_now.clone();
            let weak_for_ok = weak.clone();
            dialog
                .title(tr!("response.extract_title"))
                .content(move |content, _, cx| {
                    let selected_row = scope_for_content
                        .read(cx)
                        .selected_index(cx)
                        .map(|ix| ix.row)
                        .unwrap_or(VarScope::Environment.index());
                    let selected_scope = VarScope::ALL
                        .get(selected_row)
                        .copied()
                        .unwrap_or(VarScope::Environment);
                    let (has_env, has_folder) =
                        weak_for_content.upgrade().map_or((false, false), |t| {
                            let tab = t.read(cx);
                            (
                                tab.effective_environment(cx).is_some(),
                                tab.saved_folder.is_some(),
                            )
                        });
                    let missing_env = selected_scope == VarScope::Environment && !has_env;
                    let missing_folder = selected_scope == VarScope::Folder && !has_folder;
                    let scope_ready = !missing_env && !missing_folder;
                    if !scope_ready {
                        write_now_for_content.set(false);
                    }
                    let warning = cx.theme().warning;
                    let muted = cx.theme().muted_foreground;
                    let mono = cx.theme().mono_font_family.clone();
                    let scope_to_global = scope_for_content.clone();
                    let scope_to_global_folder = scope_for_content.clone();
                    let open_env_focus = tab_focus_for_content.clone();
                    let write_now_toggle = write_now_for_content.clone();
                    let can_write_now = scope_ready && value_preview.is_some();

                    content.child(
                        v_flex()
                            .gap_2p5()
                            .child(
                                v_flex()
                                    .p_2p5()
                                    .gap_1()
                                    .rounded(cx.theme().radius)
                                    .border_1()
                                    .border_color(cx.theme().border)
                                    .bg(cx.theme().secondary.opacity(0.4))
                                    .child(
                                        h_flex()
                                            .gap_2()
                                            .items_center()
                                            .text_xs()
                                            .child(
                                                div()
                                                    .text_color(muted)
                                                    .child(tr!("response.extract_path_label")),
                                            )
                                            .child(
                                                div()
                                                    .font_family(mono.clone())
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .truncate()
                                                    .child(path_display.clone()),
                                            ),
                                    )
                                    .when_some(value_preview.as_ref(), |v, val| {
                                        v.child(
                                            h_flex()
                                                .gap_2()
                                                .items_center()
                                                .text_xs()
                                                .child(
                                                    div()
                                                        .text_color(muted)
                                                        .child(tr!("response.extract_value_label")),
                                                )
                                                .child(
                                                    div()
                                                        .font_family(mono.clone())
                                                        .truncate()
                                                        .child(truncate_preview(val)),
                                                ),
                                        )
                                    })
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(muted)
                                            .child(tr!("response.extract_timing_hint")),
                                    ),
                            )
                            .child(
                                Input::new(&name_for_content)
                                    .aria_label(tr!("response.extract_name")),
                            )
                            .child(Select::new(&scope_for_content))
                            .when(missing_env, |v| {
                                v.child(
                                    v_flex()
                                        .p_2p5()
                                        .gap_1p5()
                                        .rounded(cx.theme().radius)
                                        .border_1()
                                        .border_color(warning.opacity(0.45))
                                        .bg(warning.opacity(0.08))
                                        .child(
                                            div()
                                                .text_xs()
                                                .text_color(warning)
                                                .child(tr!("response.extract_no_env_warning")),
                                        )
                                        .child(
                                            h_flex()
                                                .gap_1p5()
                                                .items_center()
                                                .child(
                                                    Button::new("extract-open-env")
                                                        .outline()
                                                        .xsmall()
                                                        .label(tr!("response.extract_select_env"))
                                                        .accessibility_label(tr!(
                                                            "response.extract_select_env"
                                                        ))
                                                        .on_click(move |_, window, cx| {
                                                            window.close_dialog(cx);
                                                            open_env_focus.dispatch_action(
                                                                &OpenEnvironments,
                                                                window,
                                                                cx,
                                                            );
                                                        }),
                                                )
                                                .child(
                                                    Button::new("extract-use-global")
                                                        .ghost()
                                                        .xsmall()
                                                        .label(tr!("response.extract_use_global"))
                                                        .accessibility_label(tr!(
                                                            "response.extract_use_global"
                                                        ))
                                                        .on_click(move |_, window, cx| {
                                                            scope_to_global.update(cx, |s, cx| {
                                                                s.set_selected_index(
                                                                    Some(IndexPath::new(
                                                                        VarScope::Global.index(),
                                                                    )),
                                                                    window,
                                                                    cx,
                                                                );
                                                            });
                                                        }),
                                                ),
                                        ),
                                )
                            })
                            .when(missing_folder, |v| {
                                v.child(
                                    v_flex()
                                        .p_2p5()
                                        .gap_1p5()
                                        .rounded(cx.theme().radius)
                                        .border_1()
                                        .border_color(warning.opacity(0.45))
                                        .bg(warning.opacity(0.08))
                                        .child(
                                            div()
                                                .text_xs()
                                                .text_color(warning)
                                                .child(tr!("response.extract_no_folder_warning")),
                                        )
                                        .child(
                                            Button::new("extract-folder-use-global")
                                                .ghost()
                                                .xsmall()
                                                .label(tr!("response.extract_use_global"))
                                                .accessibility_label(tr!(
                                                    "response.extract_use_global"
                                                ))
                                                .on_click(move |_, window, cx| {
                                                    scope_to_global_folder.update(cx, |s, cx| {
                                                        s.set_selected_index(
                                                            Some(IndexPath::new(
                                                                VarScope::Global.index(),
                                                            )),
                                                            window,
                                                            cx,
                                                        );
                                                    });
                                                }),
                                        ),
                                )
                            })
                            .when(value_preview.is_some(), |v| {
                                v.child(
                                    Checkbox::new("extract-write-now")
                                        .small()
                                        .checked(write_now_for_content.get() && can_write_now)
                                        .disabled(!can_write_now)
                                        .label(tr!("response.extract_write_now"))
                                        .accessibility_label(tr!("response.extract_write_now"))
                                        .on_click(move |checked: &bool, _, _| {
                                            write_now_toggle.set(*checked);
                                        }),
                                )
                            }),
                    )
                })
                .footer(
                    DialogFooter::new()
                        .child(
                            DialogClose::new().child(
                                Button::new("cancel-extract-variable")
                                    .outline()
                                    .label(tr!("common.cancel")),
                            ),
                        )
                        .child(
                            DialogAction::new().child(
                                Button::new("ok-extract-variable")
                                    .primary()
                                    .label(tr!("response.extract_ok")),
                            ),
                        ),
                )
                .on_ok(move |_, window, cx| {
                    let key = name_for_ok.read(cx).value().to_string();
                    if key.trim().is_empty() {
                        return false;
                    }
                    let row = scope_for_ok
                        .read(cx)
                        .selected_index(cx)
                        .map(|ix| ix.row)
                        .unwrap_or(VarScope::Environment.index());
                    let scope = VarScope::ALL
                        .get(row)
                        .copied()
                        .unwrap_or(VarScope::Environment);
                    if let Some(tab) = weak_for_ok.upgrade() {
                        tab.update(cx, |t, cx| {
                            t.extract_filter_as_variable(&key, scope, window, cx);
                            if write_now_for_ok.get()
                                && let Some(val) = value_for_ok.as_deref()
                            {
                                let _ = t.write_extracted_variable_now(&key, val, scope, cx);
                            }
                            t.request_section = crate::state::request_tab::RequestSection::Ops;
                            cx.notify();
                        });
                    }
                    true
                })
        });
        name_for_focus.update(cx, |s, cx| s.focus(window, cx));
    }
}
