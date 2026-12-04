//! B/C 档纯文本视图与 SSE 事件列表：gpui uniform_list 只渲染可见行，每帧工作量 O(可见行数)。

use std::sync::Arc;

use getcat_core::body::text::{TextDoc, clip_line};
use gpui_kit::component::{
    ActiveTheme, h_flex,
    input::SelectAll,
    scroll::{Scrollbar, ScrollbarAxis},
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, InteractiveElement, IntoElement, ListHorizontalSizingBehavior, ParentElement, Pixels,
    Role, SharedString, StatefulInteractiveElement, Styled, UniformListScrollHandle, Window, div,
    font, px, uniform_list,
};

use crate::i18n::tr;
use crate::ui::format_bytes;
use crate::ui::selectable_lines::{LinesSelection, participant_layer};

pub(crate) const MIN_CODE_ROW_HEIGHT: Pixels = px(20.);

/// Uniform lists need a single height even when visible rows use fallback fonts.
pub(crate) fn code_row_height(cx: &App) -> Pixels {
    let text = cx.text_system();
    let theme = cx.theme();
    let size = theme.mono_font_size;
    let id = text.resolve_font(&font(theme.mono_font_family.clone()));
    let font_height = text.ascent(id, size).abs() + text.descent(id, size).abs();
    MIN_CODE_ROW_HEIGHT.max((font_height.max(size) + px(2.)).ceil())
}

fn digits(n: usize) -> usize {
    n.max(1).ilog10() as usize + 1
}

pub(crate) fn code_gutter_width(line_count: usize, cx: &App) -> Pixels {
    let text = cx.text_system();
    let theme = cx.theme();
    let id = text.resolve_font(&font(theme.mono_font_family.clone()));
    let digit_width = text
        .advance(id, theme.mono_font_size, '0')
        .map_or(px(8.), |advance| advance.width.ceil().max(px(8.)));
    px(16.) + digit_width * digits(line_count)
}

/// 按行虚拟化渲染整份文档：行号 + 文本；超过 MAX_LINE_CHARS 的行截断并标注。
/// `doc` 被 move 进渲染闭包，闭包每帧只对可见区间切片并分配对应数量的 SharedString。
/// 行视图的按键上下文：main.rs 在它上面绑 ⌘A → `SelectAll`。
pub const LINES_KEY_CONTEXT: &str = "ResponseLines";

pub fn render_text_lines(
    id: &'static str,
    doc: Arc<TextDoc>,
    handle: &UniformListScrollHandle,
    selection: &LinesSelection,
    on_select_all: impl Fn(&SelectAll, &mut Window, &mut App) + 'static,
    cx: &App,
) -> impl IntoElement {
    let line_count = doc.line_count();
    let longest = doc.longest_line();
    let gutter = code_gutter_width(line_count, cx);
    let row_height = code_row_height(cx);
    selection.set_row_height(row_height);
    let muted = cx.theme().muted_foreground;
    let warning = cx.theme().warning;
    let selection_color = cx.theme().selection;
    let lines = selection.clone_for_rows();

    let list = uniform_list(id, line_count, move |range, _window, _cx| {
        range
            .map(|ix| {
                let clipped = clip_line(doc.line(ix));
                h_flex()
                    .h(row_height)
                    .items_center()
                    .whitespace_nowrap()
                    .child(
                        div()
                            .w(gutter)
                            .flex_none()
                            .pr_2()
                            .text_right()
                            .text_color(muted)
                            .child(SharedString::from((ix + 1).to_string())),
                    )
                    .child(lines.line_text(
                        ix,
                        SharedString::from(clipped.text.to_string()),
                        selection_color,
                    ))
                    .when(clipped.hidden_bytes > 0, |h| {
                        h.child(div().ml_2().text_color(warning).child(tr!(
                            "response.line_truncated",
                            size = format_bytes(clipped.hidden_bytes as u64)
                        )))
                    })
            })
            .collect::<Vec<_>>()
    })
    // 横向宽度按最长行测量，并允许横向滚动
    .with_width_from_item(longest)
    .with_horizontal_sizing_behavior(ListHorizontalSizingBehavior::Unconstrained)
    .track_scroll(handle)
    .size_full()
    .font_family(cx.theme().mono_font_family.clone())
    .text_size(cx.theme().mono_font_size);

    // uniform_list 只实现 InteractiveElement（没有 role）；外层组让屏幕阅读器知道这里是响应正文。
    // overflow_hidden 让参与者的内容遮罩就是这块视口：拖选到边缘时引擎合成的滚轮事件会落在列表上。
    div()
        .id("response-lines-region")
        .role(Role::Group)
        .aria_label(tr!("response.lines_aria"))
        .key_context(LINES_KEY_CONTEXT)
        .track_focus(&selection.focus)
        .on_action(on_select_all)
        .relative()
        .overflow_hidden()
        .size_full()
        .child(participant_layer(selection, handle))
        .child(list)
        .child(Scrollbar::new(handle).axis(ScrollbarAxis::Both))
}

/// SSE 事件列表：每行一个事件——序号 + event 名 + data（data 内的换行以 ⏎ 标注）。
/// 行宽按最长事件测量、可横向滚动（与 B/C 档行视图一致）；超过 MAX_LINE_CHARS
/// 的 data 截断并标注，完整原文在「原始」视图里。
pub fn render_sse_events(
    rows: Arc<[(SharedString, SharedString)]>,
    handle: &UniformListScrollHandle,
    cx: &App,
) -> impl IntoElement {
    let count = rows.len();
    let muted = cx.theme().muted_foreground;
    let accent = cx.theme().primary;
    let warning = cx.theme().warning;
    let gutter = code_gutter_width(count, cx);
    let row_height = code_row_height(cx);
    // 最长行给 with_width_from_item 量宽用。event 名列定宽，行宽只由 data 决定；
    // 按字节数近似字符数（len() 是 O(1)，整趟 O(行数)），并对齐 clip_line 的截断上限。
    let longest = rows
        .iter()
        .enumerate()
        .max_by_key(|(_, (_, data))| data.len().min(getcat_core::body::text::MAX_LINE_CHARS * 4))
        .map(|(ix, _)| ix);
    let list = uniform_list("sse-events", count, move |range, _window, _cx| {
        range
            .map(|ix| {
                let (event, data) = &rows[ix];
                let clipped = clip_line(data);
                h_flex()
                    .h(row_height)
                    .items_center()
                    .whitespace_nowrap()
                    .child(
                        div()
                            .w(gutter)
                            .flex_none()
                            .pr_2()
                            .text_right()
                            .text_color(muted)
                            .child(SharedString::from((ix + 1).to_string())),
                    )
                    .child(
                        div()
                            .w(px(200.))
                            .flex_none()
                            .pr_3()
                            .truncate()
                            .text_color(accent)
                            .child(if event.is_empty() {
                                // event 字段缺省时规范默认为 "message"
                                tr!("response.sse_default_event")
                            } else {
                                event.clone()
                            }),
                    )
                    .child(div().child(SharedString::from(clipped.text.replace('\n', "⏎"))))
                    .when(clipped.hidden_bytes > 0, |h| {
                        h.child(div().ml_2().text_color(warning).child(tr!(
                            "response.line_truncated",
                            size = format_bytes(clipped.hidden_bytes as u64)
                        )))
                    })
            })
            .collect::<Vec<_>>()
    })
    // 横向宽度按最长事件测量，并允许横向滚动
    .with_width_from_item(longest)
    .with_horizontal_sizing_behavior(ListHorizontalSizingBehavior::Unconstrained)
    .track_scroll(handle)
    .size_full()
    .font_family(cx.theme().mono_font_family.clone())
    .text_size(cx.theme().mono_font_size);

    div()
        .id("sse-events-region")
        .role(Role::Group)
        .aria_label(tr!("response.sse_events_aria"))
        .relative()
        .size_full()
        .child(list)
        .child(Scrollbar::new(handle).axis(ScrollbarAxis::Both))
}
