//! 「对比响应」抽屉：两份响应正文的统一 diff（增删行着色、两侧行号）。
//!
//! 读历史正文与 diff 都在后台线程；抽屉只持有结果。与其它抽屉同一条约束：
//! `Sheet` 的 builder 里不碰 `Workspace`，只传这个实体。

use std::rc::Rc;

use getcat_core::diff::{self, DiffError, DiffLine, DiffTag};
use gpui_kit::component::{ActiveTheme, h_flex, scroll::Scrollbar, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::i18n::tr;
use crate::ui::body_view::{code_gutter_width, code_row_height};

pub const COMPARE_SHEET_WIDTH: f32 = 760.;

pub enum CompareStatus {
    Idle,
    Loading,
    Ready {
        lines: Rc<Vec<DiffLine>>,
        deleted: usize,
        inserted: usize,
    },
    Failed(SharedString),
}

pub struct CompareSheet {
    pub left: SharedString,
    pub right: SharedString,
    /// 两侧的附加说明（例如历史正文保存时被截断）。
    pub left_note: Option<SharedString>,
    pub right_note: Option<SharedString>,
    pub status: CompareStatus,
    /// 每次发起对比加一；晚到的旧结果对不上就丢掉。
    generation: u64,
    scroll: UniformListScrollHandle,
}

impl CompareSheet {
    pub fn new() -> Self {
        Self {
            left: SharedString::default(),
            right: SharedString::default(),
            left_note: None,
            right_note: None,
            status: CompareStatus::Idle,
            generation: 0,
            scroll: UniformListScrollHandle::new(),
        }
    }

    pub fn has_content(&self) -> bool {
        !matches!(self.status, CompareStatus::Idle)
    }

    /// 开始一次对比，返回本次的代号；`finish` 时带回来。
    pub fn begin(
        &mut self,
        left: (SharedString, Option<SharedString>),
        right: (SharedString, Option<SharedString>),
        cx: &mut Context<Self>,
    ) -> u64 {
        self.generation += 1;
        (self.left, self.left_note) = left;
        (self.right, self.right_note) = right;
        self.status = CompareStatus::Loading;
        cx.notify();
        self.generation
    }

    pub fn fail(&mut self, message: SharedString, cx: &mut Context<Self>) {
        self.generation += 1;
        self.status = CompareStatus::Failed(message);
        cx.notify();
    }

    pub fn finish(
        &mut self,
        generation: u64,
        result: Result<Vec<DiffLine>, SharedString>,
        cx: &mut Context<Self>,
    ) {
        if generation != self.generation {
            return;
        }
        self.status = match result {
            Ok(lines) => {
                let (deleted, inserted) = diff::counts(&lines);
                CompareStatus::Ready {
                    lines: Rc::new(lines),
                    deleted,
                    inserted,
                }
            }
            Err(e) => CompareStatus::Failed(e),
        };
        self.scroll.scroll_to_item(0, ScrollStrategy::Top);
        cx.notify();
    }
}

impl Default for CompareSheet {
    fn default() -> Self {
        Self::new()
    }
}

/// 后台：两侧正文 → diff；任何一侧取不到就报那一侧的原因。
pub fn compute(
    left: Result<String, SharedString>,
    right: Result<String, SharedString>,
) -> Result<Vec<DiffLine>, SharedString> {
    let (left, right) = (left?, right?);
    diff::lines(&left, &right).map_err(|e| match e {
        DiffError::TooLarge(_) => tr!(
            "compare.too_large",
            limit = crate::ui::format_bytes(diff::MAX_DIFF_BYTES as u64)
        ),
    })
}

impl Render for CompareSheet {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let header = v_flex()
            .gap_1()
            .px_1()
            .text_xs()
            .child(
                h_flex()
                    .gap_2()
                    .child(div().flex_none().text_color(cx.theme().danger).child("−"))
                    .child(div().min_w_0().truncate().child(self.left.clone())),
            )
            .when_some(self.left_note.clone(), |v, note| {
                v.child(div().pl_4().text_color(cx.theme().warning).child(note))
            })
            .child(
                h_flex()
                    .gap_2()
                    .child(div().flex_none().text_color(cx.theme().success).child("+"))
                    .child(div().min_w_0().truncate().child(self.right.clone())),
            )
            .when_some(self.right_note.clone(), |v, note| {
                v.child(div().pl_4().text_color(cx.theme().warning).child(note))
            });
        let body: AnyElement = match &self.status {
            CompareStatus::Idle => div().into_any_element(),
            CompareStatus::Loading => div()
                .px_1()
                .text_sm()
                .text_color(muted)
                .child(tr!("compare.loading"))
                .into_any_element(),
            CompareStatus::Failed(e) => div()
                .px_1()
                .text_sm()
                .text_color(cx.theme().danger)
                .child(e.clone())
                .into_any_element(),
            CompareStatus::Ready {
                lines,
                deleted,
                inserted,
            } => {
                let summary = if *deleted == 0 && *inserted == 0 {
                    tr!("compare.identical")
                } else {
                    tr!("compare.summary", deleted = deleted, inserted = inserted)
                };
                let lines = lines.clone();
                let row_height = code_row_height(cx);
                let gutter = code_gutter_width(lines.len(), cx).max(px(40.));
                let list = uniform_list("compare-lines", lines.len(), move |range, _, cx| {
                    let mono = cx.theme().mono_font_family.clone();
                    let size = cx.theme().mono_font_size;
                    let muted = cx.theme().muted_foreground;
                    let (del_bg, ins_bg) = (
                        cx.theme().danger.opacity(0.12),
                        cx.theme().success.opacity(0.12),
                    );
                    range
                        .map(|ix| {
                            let line = &lines[ix];
                            let (sign, bg) = match line.tag {
                                DiffTag::Equal => (" ", None),
                                DiffTag::Delete => ("−", Some(del_bg)),
                                DiffTag::Insert => ("+", Some(ins_bg)),
                            };
                            let num = |n: Option<usize>| {
                                div()
                                    .w(gutter)
                                    .flex_none()
                                    .text_right()
                                    .pr_1()
                                    .text_color(muted)
                                    .child(n.map(|n| n.to_string()).unwrap_or_default())
                            };
                            h_flex()
                                .h(row_height)
                                .w_full()
                                .font_family(mono.clone())
                                .text_size(size)
                                .when_some(bg, |h, bg| h.bg(bg))
                                .child(num(line.old_line))
                                .child(num(line.new_line))
                                .child(div().w(px(16.)).flex_none().text_color(muted).child(sign))
                                .child(div().whitespace_nowrap().child(line.text.clone()))
                        })
                        .collect()
                })
                .size_full()
                .track_scroll(&self.scroll);
                v_flex()
                    .size_full()
                    .min_h_0()
                    .gap_2()
                    .child(div().px_1().text_xs().text_color(muted).child(summary))
                    .child(
                        div()
                            .id("compare-lines-frame")
                            .relative()
                            .flex_1()
                            .min_h_0()
                            .border_1()
                            .border_color(cx.theme().border)
                            .rounded(cx.theme().radius)
                            .aria_label(tr!("compare.aria"))
                            .child(list)
                            .child(Scrollbar::vertical(&self.scroll)),
                    )
                    .into_any_element()
            }
        };
        v_flex()
            .size_full()
            .min_h_0()
            .gap_3()
            .child(header)
            .child(div().flex_1().min_h_0().child(body))
    }
}
