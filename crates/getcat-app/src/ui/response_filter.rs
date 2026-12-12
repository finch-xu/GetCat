//! 响应 Body 的 JSONPath 过滤条与「提取为变量」对话框（状态见 `state::response_filter`）。

use getcat_core::model::VarScope;
use gpui_kit::component::{
    ActiveTheme, Disableable, IndexPath, Sizable, WindowExt,
    button::{Button, ButtonVariants},
    dialog::{DialogAction, DialogClose, DialogFooter},
    h_flex,
    input::{Editor, Input, InputState},
    select::{Select, SelectState},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, AppContext as _, Context, IntoElement, ParentElement, Styled, Window, div,
};

use crate::i18n::tr;
use crate::state::request_tab::RequestTab;
use crate::state::response_filter::FilterStatus;
use crate::ui::ops_table::scope_label;

impl RequestTab {
    /// Body 页签下的过滤条：输入框 + 「提取为变量」+ 状态 / 错误行。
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
                            .label(tr!("response.extract_variable"))
                            .accessibility_label(tr!("response.extract_variable"))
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

    /// 变量名 + 作用域对话框；确定后追加一条提取后置操作。
    fn prompt_extract_variable(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if window.has_active_dialog(cx) || self.filter.simple_path(cx).is_none() {
            return;
        }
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
        let weak = cx.entity().downgrade();
        let name_for_focus = name.clone();
        window.open_dialog(cx, move |dialog, _, _| {
            let name_for_content = name.clone();
            let scope_for_content = scope.clone();
            let name_for_ok = name.clone();
            let scope_for_ok = scope.clone();
            let weak = weak.clone();
            dialog
                .title(tr!("response.extract_title"))
                .content(move |content, _, _| {
                    content.child(
                        v_flex()
                            .gap_2()
                            .child(
                                Input::new(&name_for_content)
                                    .aria_label(tr!("response.extract_name")),
                            )
                            .child(Select::new(&scope_for_content)),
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
                        .unwrap_or(0);
                    let scope = VarScope::ALL.get(row).copied().unwrap_or(VarScope::Global);
                    if let Some(tab) = weak.upgrade() {
                        tab.update(cx, |t, cx| {
                            t.extract_filter_as_variable(&key, scope, window, cx);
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
