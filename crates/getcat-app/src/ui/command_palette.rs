//! ⌘K 命令面板：输入框 + 分组结果列表；↑↓ 选择、Enter 执行、Esc 关闭。
//!
//! 候选项在打开时由 Workspace 快照进来（`set_candidates`），之后每次按键只重排，不再碰
//! Workspace。执行与关闭通过事件交给 Workspace（面板挂在对话框里，自己关不了）。

use std::rc::Rc;

use gpui_kit::component::{
    ActiveTheme, h_flex,
    input::{Input, InputEvent, InputState},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::i18n::{Locale, tr};
use crate::state::palette::{self, Candidate, PaletteEntry, PaletteItem};
use crate::ui::badge_color;

pub const PALETTE_WIDTH: f32 = 560.;
const ROW_HEIGHT: f32 = 34.;
const LIST_MAX_HEIGHT: f32 = 380.;

pub enum PaletteEvent {
    Run(PaletteItem),
    Dismiss,
}

impl EventEmitter<PaletteEvent> for CommandPalette {}

pub struct CommandPalette {
    pub input: Entity<InputState>,
    candidates: Vec<Candidate>,
    pub results: Rc<Vec<PaletteEntry>>,
    pub selected: usize,
    scroll: UniformListScrollHandle,
    _subs: Vec<Subscription>,
}

impl CommandPalette {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input =
            cx.new(|cx| InputState::new(window, cx).placeholder(tr!("palette.placeholder")));
        let subs = vec![
            cx.subscribe_in(
                &input,
                window,
                |this, input, ev: &InputEvent, _, cx| match ev {
                    InputEvent::Change => {
                        let q = input.read(cx).value().to_string();
                        this.rerank(&q, cx);
                    }
                    InputEvent::PressEnter { .. } => this.confirm(cx),
                    _ => {}
                },
            ),
            cx.observe_global_in::<Locale>(window, |this, window, cx| {
                this.input.update(cx, |s, cx| {
                    s.set_placeholder(tr!("palette.placeholder"), window, cx)
                });
            }),
        ];
        Self {
            input,
            candidates: Vec::new(),
            results: Rc::new(Vec::new()),
            selected: 0,
            scroll: UniformListScrollHandle::new(),
            _subs: subs,
        }
    }

    /// 打开面板时：换上新快照、清空查询。
    pub fn reset(
        &mut self,
        candidates: Vec<Candidate>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.candidates = candidates;
        self.input.update(cx, |s, cx| s.set_value("", window, cx));
        self.rerank("", cx);
    }

    #[cfg(test)]
    pub fn set_query(&mut self, query: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.input
            .update(cx, |s, cx| s.set_value(query.to_string(), window, cx));
        self.rerank(query, cx);
    }

    fn rerank(&mut self, query: &str, cx: &mut Context<Self>) {
        self.results = Rc::new(palette::rank(&self.candidates, query));
        self.selected = 0;
        self.scroll.scroll_to_item(0, ScrollStrategy::Top);
        cx.notify();
    }

    /// 上下移动选中项，到头不绕回（与系统菜单一致）。
    pub fn move_selection(&mut self, delta: isize, cx: &mut Context<Self>) {
        if self.results.is_empty() {
            return;
        }
        let last = self.results.len() - 1;
        self.selected = self.selected.saturating_add_signed(delta).min(last);
        self.scroll
            .scroll_to_item(self.selected, ScrollStrategy::Nearest);
        cx.notify();
    }

    pub fn selected_item(&self) -> Option<PaletteItem> {
        self.results.get(self.selected).map(|e| e.candidate.item)
    }

    pub fn confirm(&mut self, cx: &mut Context<Self>) {
        if let Some(item) = self.selected_item() {
            cx.emit(PaletteEvent::Run(item));
        }
    }

    fn on_key(&mut self, ev: &KeyDownEvent, cx: &mut Context<Self>) {
        if self.handle_key(ev.keystroke.key.as_str(), cx) {
            cx.stop_propagation();
        }
    }

    /// 输入框之前截获的按键（上下键在单行输入框里没用，回车由输入框的 PressEnter 处理）。
    /// 返回是否处理了。
    pub fn handle_key(&mut self, key: &str, cx: &mut Context<Self>) -> bool {
        match key {
            "up" => self.move_selection(-1, cx),
            "down" => self.move_selection(1, cx),
            "escape" => cx.emit(PaletteEvent::Dismiss),
            _ => return false,
        }
        true
    }

    pub fn focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.input.update(cx, |s, cx| s.focus(window, cx));
    }
}

/// 标题里命中的字符加粗着色。
fn highlighted(title: &SharedString, positions: &[usize], accent: Hsla) -> StyledText {
    if positions.is_empty() {
        return StyledText::new(title.clone());
    }
    let mut highlights = Vec::new();
    for (ix, (offset, ch)) in title.char_indices().enumerate() {
        if positions.contains(&ix) {
            highlights.push((
                offset..offset + ch.len_utf8(),
                HighlightStyle {
                    color: Some(accent),
                    font_weight: Some(FontWeight::BOLD),
                    ..Default::default()
                },
            ));
        }
    }
    StyledText::new(title.clone()).with_highlights(highlights)
}

impl Render for CommandPalette {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let results = self.results.clone();
        let selected = self.selected;
        let weak = cx.entity().downgrade();
        let count = results.len();
        let row_height = (ROW_HEIGHT * crate::theme::ui_scale(cx)).round();
        let list_height = (count as f32 * row_height).min(LIST_MAX_HEIGHT);
        let list = uniform_list("palette-results", count, move |range, _, cx| {
            let accent = crate::theme::accent_foreground(cx);
            let active_bg = cx.theme().list_active;
            let hover_bg = cx.theme().list_hover;
            let muted = cx.theme().muted_foreground;
            range
                .map(|ix| {
                    let entry = &results[ix];
                    let c = &entry.candidate;
                    // 组的第一行在右侧标出组名
                    let first_of_group = ix == 0 || results[ix - 1].candidate.group != c.group;
                    let item = c.item;
                    let weak = weak.clone();
                    h_flex()
                        .id(("palette-row", ix))
                        .h(px(row_height))
                        .w_full()
                        .px_3()
                        .gap_2()
                        .items_center()
                        .rounded(cx.theme().radius)
                        .when(ix == selected, |h| h.bg(active_bg))
                        .hover(|s| s.bg(hover_bg))
                        .aria_label(c.title.clone())
                        .on_click(move |_, _, cx| {
                            if let Some(p) = weak.upgrade() {
                                p.update(cx, |_, cx| cx.emit(PaletteEvent::Run(item)));
                            }
                        })
                        .when_some(c.badge, |h, m| {
                            h.child(
                                div()
                                    .w_12()
                                    .flex_none()
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(badge_color(m, cx))
                                    .child(m.label()),
                            )
                        })
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_sm()
                                .child(highlighted(&c.title, &entry.positions, accent)),
                        )
                        .when_some(c.subtitle.clone(), |h, sub| {
                            h.child(
                                div()
                                    .max_w(px(200.))
                                    .truncate()
                                    .text_xs()
                                    .text_color(muted)
                                    .child(sub),
                            )
                        })
                        .when(first_of_group, |h| {
                            h.child(
                                div()
                                    .flex_none()
                                    .text_xs()
                                    .text_color(muted)
                                    .child(c.group.title()),
                            )
                        })
                })
                .collect()
        })
        .h(px(list_height))
        .track_scroll(&self.scroll);
        v_flex()
            .id("command-palette")
            .w_full()
            .gap_2()
            .capture_key_down(cx.listener(|this, ev: &KeyDownEvent, _, cx| this.on_key(ev, cx)))
            .child(Input::new(&self.input).aria_label(tr!("palette.aria")))
            .when(count == 0, |v| {
                v.child(
                    div()
                        .px_3()
                        .py_2()
                        .text_sm()
                        .text_color(muted)
                        .child(tr!("palette.no_results")),
                )
            })
            .when(count > 0, |v| v.child(list))
    }
}
