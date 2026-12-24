//! B/C 档纯文本视图与 SSE 事件列表：gpui uniform_list 只渲染可见行，每帧工作量 O(可见行数)。

use std::fmt::Write as _;
use std::sync::Arc;

use getcat_core::body::text::{TextDoc, clip_line};
use getcat_core::http::BodyStore;
use gpui_kit::component::{
    ActiveTheme, Sizable,
    alert::Alert,
    h_flex,
    input::SelectAll,
    scroll::{Scrollbar, ScrollbarAxis},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, FontWeight, InteractiveElement, IntoElement, ListHorizontalSizingBehavior, ParentElement,
    Pixels, Role, ScrollHandle, SharedString, StatefulInteractiveElement, Styled,
    UniformListScrollHandle, Window, div, font, px, uniform_list,
};

use crate::i18n::tr;
use crate::state::response::{JSON_TABLE_MAX_COLS, JSON_TABLE_MAX_ROWS, JsonTable};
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
    longest: Option<usize>,
    handle: &UniformListScrollHandle,
    cx: &App,
) -> impl IntoElement {
    let count = rows.len();
    let muted = cx.theme().muted_foreground;
    let accent = crate::theme::accent_foreground(cx);
    let warning = cx.theme().warning;
    let gutter = code_gutter_width(count, cx);
    let row_height = code_row_height(cx);
    // 最长行给 with_width_from_item 量宽用。event 名列定宽，行宽只由 data 决定；
    // 按字节数近似字符数（len() 是 O(1)，整趟 O(行数)），并对齐 clip_line 的截断上限。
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

/// Number of raw bytes rendered per row in the virtualized Hex viewer.
pub const HEX_BYTES_PER_ROW: usize = 16;

/// Zero-copy reference-counted handle to response bytes for virtualized Hex rendering.
#[derive(Clone)]
pub struct HexData {
    inner: Arc<dyn AsRef<[u8]> + Send + Sync>,
}

impl HexData {
    /// Borrows in-memory bytes or the spilled head slice zero-copy from `BodyStore`.
    /// Returns `(data, truncated)` where `truncated` is `true` for spilled bodies.
    pub fn from_body_store(body: &BodyStore) -> (Self, bool) {
        match body {
            BodyStore::Memory(bytes) => (
                Self {
                    inner: Arc::new(bytes.clone()),
                },
                false,
            ),
            BodyStore::Spilled { head, .. } => (
                Self {
                    inner: Arc::new(Arc::clone(head)),
                },
                true,
            ),
        }
    }

    pub fn as_bytes(&self) -> &[u8] {
        self.inner.as_ref().as_ref()
    }

    pub fn len(&self) -> usize {
        self.as_bytes().len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn row_count(&self) -> usize {
        self.len().div_ceil(HEX_BYTES_PER_ROW)
    }
}

/// Formats one 16-byte chunk into `(offset, hex_bytes, ascii)` columns with stable alignment.
pub fn format_hex_parts(offset: usize, chunk: &[u8]) -> (String, String, String) {
    let chunk = &chunk[..chunk.len().min(HEX_BYTES_PER_ROW)];
    let offset_str = format!("{offset:08x}");

    // 16 bytes -> 16 * 3 - 1 + 1 extra mid-separator = 48 chars fixed width.
    let mut hex_str = String::with_capacity(48);
    for i in 0..HEX_BYTES_PER_ROW {
        if i > 0 {
            hex_str.push(' ');
        }
        if i == 8 {
            hex_str.push(' ');
        }
        if let Some(&b) = chunk.get(i) {
            let _ = write!(hex_str, "{b:02x}");
        } else {
            hex_str.push_str("  ");
        }
    }

    let mut ascii_str = String::with_capacity(chunk.len() + 2);
    ascii_str.push('|');
    for &b in chunk {
        if (0x20..=0x7E).contains(&b) {
            ascii_str.push(b as char);
        } else {
            ascii_str.push('.');
        }
    }
    ascii_str.push('|');

    (offset_str, hex_str, ascii_str)
}

/// Formats a single hex dump row: `00000000  48 65 6c 6c 6f ...  |Hello...|`.
#[cfg(test)]
pub fn format_hex_row(offset: usize, chunk: &[u8]) -> String {
    let (off, hex, ascii) = format_hex_parts(offset, chunk);
    format!("{off}  {hex}  {ascii}")
}

/// Virtualized binary Hex viewer using `uniform_list` (16 bytes per row).
pub fn render_hex_lines(
    id: &'static str,
    data: HexData,
    handle: &UniformListScrollHandle,
    cx: &App,
) -> impl IntoElement {
    let row_count = data.row_count();
    let row_height = code_row_height(cx);
    let muted = cx.theme().muted_foreground;
    let accent = crate::theme::accent_foreground(cx);

    let list = uniform_list(id, row_count, move |range, _window, _cx| {
        let bytes = data.as_bytes();
        range
            .map(|row_ix| {
                let start = row_ix.saturating_mul(HEX_BYTES_PER_ROW);
                let end = start.saturating_add(HEX_BYTES_PER_ROW).min(bytes.len());
                let chunk = bytes.get(start..end).unwrap_or(&[]);
                let (offset_s, hex_s, ascii_s) = format_hex_parts(start, chunk);
                h_flex()
                    .h(row_height)
                    .px_3()
                    .items_center()
                    .whitespace_nowrap()
                    .child(
                        div()
                            .flex_none()
                            .pr_3()
                            .text_color(muted)
                            .child(SharedString::from(offset_s)),
                    )
                    .child(div().flex_none().pr_3().child(SharedString::from(hex_s)))
                    .child(
                        div()
                            .flex_none()
                            .text_color(accent)
                            .child(SharedString::from(ascii_s)),
                    )
            })
            .collect::<Vec<_>>()
    })
    .with_width_from_item(row_count.checked_sub(1).map(|_| 0))
    .with_horizontal_sizing_behavior(ListHorizontalSizingBehavior::Unconstrained)
    .track_scroll(handle)
    .size_full()
    .font_family(cx.theme().mono_font_family.clone())
    .text_size(cx.theme().mono_font_size);

    div()
        .id("response-hex-region")
        .role(Role::Group)
        .aria_label(tr!("media_view.hex_viewer_aria"))
        .relative()
        .overflow_hidden()
        .size_full()
        .child(list)
        .child(Scrollbar::new(handle).axis(ScrollbarAxis::Both))
}

/// Virtualized JSON array-of-objects table with sticky header and synchronized horizontal +
/// vertical scrolling.
pub fn render_json_table(
    table: &JsonTable,
    v_handle: &UniformListScrollHandle,
    h_handle: &ScrollHandle,
    cx: &App,
) -> impl IntoElement {
    let row_count = table.rows.len();
    let col_count = table.columns.len();
    let row_height = code_row_height(cx).max(px(26.));
    let header_height = px(30.);
    let idx_col_w = code_gutter_width(row_count, cx).max(px(44.));
    let total_data_w: f32 = table.col_widths.iter().map(|&w| w as f32).sum();
    let total_width = idx_col_w + px(total_data_w);

    let border = cx.theme().border;
    let muted = cx.theme().muted_foreground;
    let header_bg = cx.theme().secondary.opacity(0.45);
    let stripe_bg = cx.theme().secondary.opacity(0.18);
    let mono_family = cx.theme().mono_font_family.clone();
    let mono_size = cx.theme().mono_font_size;

    let columns = Arc::clone(&table.columns);
    let col_widths = Arc::clone(&table.col_widths);
    let rows = Arc::clone(&table.rows);

    let header_row = h_flex()
        .flex_none()
        .h(header_height)
        .w(total_width)
        .min_w_full()
        .items_center()
        .bg(header_bg)
        .border_b_1()
        .border_color(border)
        .text_xs()
        .font_weight(FontWeight::SEMIBOLD)
        .child(
            div()
                .w(idx_col_w)
                .h_full()
                .flex_none()
                .flex()
                .items_center()
                .justify_end()
                .px_2()
                .border_r_1()
                .border_color(border)
                .text_color(muted)
                .child("#"),
        )
        .children(columns.iter().zip(col_widths.iter()).map(|(col, &w)| {
            div()
                .w(px(w as f32))
                .h_full()
                .flex_none()
                .flex()
                .items_center()
                .px_2()
                .border_r_1()
                .border_color(border)
                .overflow_hidden()
                .truncate()
                .child(col.clone())
        }));

    let body_list = uniform_list("json-table-rows", row_count, move |range, _window, _cx| {
        range
            .map(|row_ix| {
                let row = &rows[row_ix];
                let is_odd = row_ix % 2 == 1;
                h_flex()
                    .h(row_height)
                    .w(total_width)
                    .min_w_full()
                    .items_center()
                    .border_b_1()
                    .border_color(border.opacity(0.5))
                    .when(is_odd, |h| h.bg(stripe_bg))
                    .child(
                        div()
                            .w(idx_col_w)
                            .h_full()
                            .flex_none()
                            .flex()
                            .items_center()
                            .justify_end()
                            .px_2()
                            .border_r_1()
                            .border_color(border.opacity(0.5))
                            .text_color(muted)
                            .child(SharedString::from((row_ix + 1).to_string())),
                    )
                    .children(row.iter().zip(col_widths.iter()).map(|(cell, &w)| {
                        div()
                            .w(px(w as f32))
                            .h_full()
                            .flex_none()
                            .flex()
                            .items_center()
                            .px_2()
                            .border_r_1()
                            .border_color(border.opacity(0.5))
                            .overflow_hidden()
                            .truncate()
                            .child(cell.clone())
                    }))
            })
            .collect::<Vec<_>>()
    })
    .track_scroll(v_handle)
    .size_full()
    .font_family(mono_family)
    .text_size(mono_size);

    let cap_notice = match (table.truncated_rows, table.truncated_cols) {
        (true, true) => Some(tr!(
            "media_view.table_truncated_both",
            max_rows = JSON_TABLE_MAX_ROWS,
            max_cols = JSON_TABLE_MAX_COLS
        )),
        (true, false) => Some(tr!(
            "media_view.table_truncated_rows",
            max = JSON_TABLE_MAX_ROWS
        )),
        (false, true) => Some(tr!(
            "media_view.table_truncated_cols",
            max = JSON_TABLE_MAX_COLS
        )),
        (false, false) => None,
    };

    v_flex()
        .id("response-json-table-region")
        .role(Role::Group)
        .aria_label(tr!("media_view.table_aria"))
        .size_full()
        .min_h_0()
        .when_some(cap_notice, |v, msg| {
            v.child(Alert::info("json-table-cap-notice", msg).banner().xsmall())
        })
        .child(
            h_flex()
                .flex_none()
                .px_3()
                .py_1()
                .border_b_1()
                .border_color(border)
                .text_xs()
                .text_color(muted)
                .child(tr!(
                    "media_view.table_row_count",
                    rows = row_count,
                    cols = col_count
                )),
        )
        .child(
            div()
                .relative()
                .flex_1()
                .min_h_0()
                .w_full()
                .overflow_hidden()
                .child(
                    div()
                        .id("json-table-hscroll")
                        .size_full()
                        .overflow_x_scroll()
                        .track_scroll(h_handle)
                        .child(
                            v_flex()
                                .w(total_width)
                                .min_w_full()
                                .h_full()
                                .min_h_0()
                                .child(header_row)
                                .child(div().flex_1().min_h_0().w_full().child(body_list)),
                        ),
                )
                .child(
                    div()
                        .absolute()
                        .top(header_height)
                        .right_0()
                        .bottom_0()
                        .child(Scrollbar::vertical(v_handle)),
                )
                .child(Scrollbar::new(h_handle).axis(ScrollbarAxis::Horizontal)),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_hex_row_aligns_full_and_partial_rows() {
        let full = b"Hello, World!\x00\x7f\xff";
        assert_eq!(
            format_hex_row(0, full),
            "00000000  48 65 6c 6c 6f 2c 20 57  6f 72 6c 64 21 00 7f ff  |Hello, World!...|"
        );

        let partial = b"Hello";
        let partial_row = format_hex_row(0x10, partial);
        assert_eq!(
            partial_row,
            "00000010  48 65 6c 6c 6f                                    |Hello|"
        );
        // The `|` ASCII column starts at the exact same character index for full and partial rows.
        assert_eq!(
            format_hex_row(0, full).find('|'),
            partial_row.find('|'),
            "ASCII column must align vertically on partial final row"
        );
    }

    #[test]
    fn hex_data_counts_rows_from_body_store() {
        let empty = BodyStore::in_memory(Vec::new());
        let (data, truncated) = HexData::from_body_store(&empty);
        assert!(!truncated);
        assert_eq!(data.row_count(), 0);

        let seventeen = BodyStore::in_memory(vec![0xAB; 17]);
        let (data, truncated) = HexData::from_body_store(&seventeen);
        assert!(!truncated);
        assert_eq!(data.len(), 17);
        assert_eq!(data.row_count(), 2);
    }
}
