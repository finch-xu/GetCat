//! 「模型对比」抽屉：同一段提示并行发给 2–4 个已保存的大模型请求，并排看输出、TTFT、
//! token 用量、吞吐与成本估算。
//!
//! 提示以 `{{prompt}}` 覆盖层变量注入（优先级最高，同运行器的数据行）。每次运行都走完整的
//! 合成流程（文件夹继承、环境变量、鉴权），但不提交前置操作的变量写入、不跑后置操作、不写历史。
//! 结果与价格只在会话内有效。

use std::collections::HashMap;
use std::rc::Rc;
use std::time::{Duration, Instant};

use getcat_core::http::{self, HttpRequest, HttpResponse, RequestError, StreamEvent};
use getcat_core::llm::{self, Metrics, MetricsBuilder};
use getcat_core::model::{RequestOptions, SavedRequest, Ulid};
use gpui_kit::component::{
    ActiveTheme, Disableable, Sizable,
    button::{Button, ButtonVariants},
    checkbox::Checkbox,
    h_flex,
    input::{Editor, EditorState, Input, InputEvent, InputState},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use tokio::sync::mpsc;

use crate::bridge;
use crate::i18n::tr;
use crate::state::workspaces::WorkspaceToken;
use crate::state::{collections, variables, workspaces};
use crate::ui::text::error_detail;
use crate::ui::{format_duration, status_color};

pub const MODEL_COMPARE_SHEET_WIDTH: f32 = 900.;
pub const MIN_COLUMNS: usize = 2;
pub const MAX_COLUMNS: usize = 4;
/// Minimum interval between incremental full-text UI refreshes per streaming column.
const STREAM_UI_FLUSH_INTERVAL: Duration = Duration::from_millis(40);

#[derive(Debug, Clone, PartialEq)]
pub enum ColumnRun {
    Idle,
    Running {
        text: SharedString,
        ttft_ms: Option<u64>,
    },
    Done {
        metrics: Metrics,
        status: u16,
    },
    Failed(SharedString),
}

pub struct Column {
    pub id: Ulid,
    pub name: String,
    pub price_in: Entity<InputState>,
    pub price_out: Entity<InputState>,
    pub run: ColumnRun,
    done_text: SharedString,
    builder: Option<MetricsBuilder>,
    started: Option<Instant>,
    last_ui_flush: Option<Instant>,
    /// 进度 + 完成两个前台任务；drop 即放弃这一列的请求（底层 tokio 任务随之 abort）
    tasks: Vec<Task<()>>,
}

struct Candidate {
    id: Ulid,
    name: String,
}

pub struct ModelCompareSheet {
    pub prompt: Entity<EditorState>,
    pub columns: Vec<Column>,
    candidates: Vec<Candidate>,
    /// Shared read-only reference to `Workspace::saved` so refreshing never clones request drafts
    /// and drafts are fetched on demand only for the 2–4 columns actually run.
    saved_snapshot: Rc<Vec<SavedRequest>>,
    /// 每个请求的价格输入（按 id 保留：取消勾选再勾上，填过的价格还在；请求删除后清理）
    prices: HashMap<Ulid, (Entity<InputState>, Entity<InputState>)>,
    /// Per-request input subscriptions, pruned alongside `prices` when requests are deleted.
    price_subs: HashMap<Ulid, Vec<Subscription>>,
    generation: u64,
    notice: Option<SharedString>,
}

enum ChunkOutcome {
    Stop,
    Unchanged,
    Flushed,
    Deferred(Duration),
}

fn parse_price(s: &str) -> Option<f64> {
    let v: f64 = s.trim().parse().ok()?;
    (v.is_finite() && v >= 0.0).then_some(v)
}

impl ModelCompareSheet {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let prompt = cx.new(|cx| {
            EditorState::new(window, cx)
                .language("text")
                .soft_wrap(true)
        });
        Self {
            prompt,
            columns: Vec::new(),
            candidates: Vec::new(),
            saved_snapshot: Rc::new(Vec::new()),
            prices: HashMap::new(),
            price_subs: HashMap::new(),
            generation: 0,
            notice: None,
        }
    }

    /// 打开抽屉时与最新的已保存请求对齐；已删除的请求从选择与价格缓存里一并去掉。
    #[cfg(test)]
    pub fn refresh(&mut self, saved: &[SavedRequest], window: &mut Window, cx: &mut Context<Self>) {
        self.refresh_shared(Rc::new(saved.to_vec()), window, cx);
    }

    /// Zero-clone refresh sharing `Workspace::saved` via `Rc`; fetches drafts on demand when run.
    pub fn refresh_shared(
        &mut self,
        saved: Rc<Vec<SavedRequest>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let _ = window;
        self.candidates = saved
            .iter()
            .map(|r| Candidate {
                id: r.id,
                name: r.name.clone(),
            })
            .collect();
        self.candidates
            .sort_by_cached_key(|c| c.name.to_lowercase());
        let known: std::collections::HashSet<Ulid> = self.candidates.iter().map(|c| c.id).collect();
        self.columns.retain(|c| known.contains(&c.id));
        self.prices.retain(|id, _| known.contains(id));
        self.price_subs.retain(|id, _| known.contains(id));
        for col in &mut self.columns {
            if let Some(c) = self.candidates.iter().find(|c| c.id == col.id) {
                col.name = c.name.clone();
            }
        }
        self.saved_snapshot = saved;
        cx.notify();
    }

    #[cfg(test)]
    pub fn cached_price_count(&self) -> usize {
        self.prices.len()
    }

    #[cfg(test)]
    pub fn cached_sub_count(&self) -> usize {
        self.price_subs.len()
    }

    pub fn is_chosen(&self, id: Ulid) -> bool {
        self.columns.iter().any(|c| c.id == id)
    }

    /// 勾选 / 取消一个请求；最多 4 个
    pub fn toggle(&mut self, id: Ulid, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(ix) = self.columns.iter().position(|c| c.id == id) {
            self.columns.remove(ix);
            cx.notify();
            return;
        }
        if self.columns.len() >= MAX_COLUMNS {
            self.notice = Some(tr!(
                "model_compare.max_columns",
                max = MAX_COLUMNS.to_string()
            ));
            cx.notify();
            return;
        }
        let Some(name) = self
            .candidates
            .iter()
            .find(|c| c.id == id)
            .map(|c| c.name.clone())
        else {
            return;
        };
        let (price_in, price_out) = match self.prices.get(&id) {
            Some(p) => p.clone(),
            None => {
                let make = |window: &mut Window, cx: &mut Context<Self>| {
                    cx.new(|cx| InputState::new(window, cx).placeholder("0.00"))
                };
                let pin = make(window, cx);
                let pout = make(window, cx);
                let mut subs = Vec::with_capacity(2);
                for input in [&pin, &pout] {
                    // 改价格只影响成本显示：重绘即可
                    subs.push(
                        cx.subscribe_in(input, window, |_, _, ev: &InputEvent, _, cx| {
                            if matches!(ev, InputEvent::Change) {
                                cx.notify();
                            }
                        }),
                    );
                }
                self.prices.insert(id, (pin.clone(), pout.clone()));
                self.price_subs.insert(id, subs);
                (pin, pout)
            }
        };
        self.notice = None;
        self.columns.push(Column {
            id,
            name,
            price_in,
            price_out,
            run: ColumnRun::Idle,
            done_text: SharedString::default(),
            builder: None,
            started: None,
            last_ui_flush: None,
            tasks: Vec::new(),
        });
        cx.notify();
    }

    /// 第 `ix` 列按填写的单价（每百万 token）估算的成本
    pub fn column_cost(&self, ix: usize, cx: &App) -> Option<f64> {
        let col = self.columns.get(ix)?;
        let ColumnRun::Done { metrics, .. } = &col.run else {
            return None;
        };
        let pin = parse_price(&col.price_in.read(cx).value());
        let pout = parse_price(&col.price_out.read(cx).value());
        if pin.is_none() && pout.is_none() {
            return None;
        }
        llm::cost(metrics, pin.unwrap_or(0.0), pout.unwrap_or(0.0))
    }

    pub fn is_running(&self) -> bool {
        self.columns
            .iter()
            .any(|c| matches!(c.run, ColumnRun::Running { .. }))
    }

    /// 放弃所有在途请求（关抽屉、再次运行时）
    pub fn stop(&mut self, cx: &mut Context<Self>) {
        self.generation += 1;
        for col in &mut self.columns {
            col.tasks.clear();
            col.builder = None;
            col.last_ui_flush = None;
            if matches!(col.run, ColumnRun::Running { .. }) {
                col.run = ColumnRun::Idle;
                col.done_text = SharedString::default();
            }
        }
        cx.notify();
    }

    /// Resets previous-workspace columns, prices, subscriptions, and candidate refs after a
    /// workspace hot-switch.
    pub fn reset_for_workspace(
        &mut self,
        saved: Rc<Vec<SavedRequest>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.stop(cx);
        self.columns.clear();
        self.prices.clear();
        self.price_subs.clear();
        self.notice = None;
        self.refresh_shared(saved, window, cx);
    }

    /// 并行发送所有选中的请求
    pub fn run(&mut self, cx: &mut Context<Self>) {
        if workspaces::is_switching(cx) {
            return;
        }
        if self.columns.len() < MIN_COLUMNS {
            self.notice = Some(tr!("model_compare.need_two"));
            cx.notify();
            return;
        }
        self.stop(cx);
        self.notice = None;
        let generation = self.generation;
        let workspace_token = workspaces::current_token(cx);
        let prompt = self.prompt.read(cx).text().to_string();
        // Look up drafts on demand from `saved_snapshot` only for the selected columns.
        let prepared: Vec<(Ulid, Result<HttpRequest, RequestError>)> = self
            .columns
            .iter()
            .map(|col| {
                let Some(saved) = self.saved_snapshot.iter().find(|r| r.id == col.id) else {
                    return (col.id, Err(RequestError::Other("request not found".into())));
                };
                let chain = collections::chain(cx, saved.folder);
                let (effective, _) =
                    collections::effective_draft(cx, saved.folder, saved.draft.clone());
                let overlay = [llm::prompt_overlay(&effective.body, &prompt)];
                let send = getcat_core::pipeline::prepare_send(
                    effective,
                    variables::variables(cx),
                    &chain,
                    &overlay,
                );
                let mut draft = send.resolved.draft;
                draft.post_ops.clear();
                (col.id, http::prepare(&draft))
            })
            .collect();
        for (id, req) in prepared {
            let req = match req {
                Ok(req) => req,
                Err(e) => {
                    if let Some(col) = self.columns.iter_mut().find(|c| c.id == id) {
                        col.run = ColumnRun::Failed(error_detail(&e));
                    }
                    continue;
                }
            };
            let (tx, mut rx) = mpsc::channel::<StreamEvent>(64);
            let request = bridge::send(cx, req, RequestOptions::default(), tx);
            let progress = cx.spawn(async move |this, cx| {
                let mut pending_flush: Option<Task<()>> = None;
                loop {
                    let ev = match pending_flush.as_mut() {
                        Some(timer) => tokio::select! {
                            biased;
                            ev = rx.recv() => Some(ev),
                            _ = timer => None,
                        },
                        None => Some(rx.recv().await),
                    };
                    match ev {
                        None => {
                            pending_flush = None;
                            let alive = this
                                .update(cx, |t, cx| {
                                    t.flush_column_stream(generation, workspace_token, id, cx)
                                })
                                .unwrap_or(false);
                            if !alive {
                                break;
                            }
                        }
                        Some(None) => {
                            if pending_flush.take().is_some() {
                                let _ = this.update(cx, |t, cx| {
                                    t.flush_column_stream(generation, workspace_token, id, cx)
                                });
                            }
                            break;
                        }
                        Some(Some(first_ev)) => {
                            let first = match first_ev {
                                StreamEvent::Chunk(chunk) => Some(chunk),
                                _ => None,
                            };
                            let mut batch = Vec::new();
                            while let Ok(next) = rx.try_recv() {
                                if let StreamEvent::Chunk(chunk) = next {
                                    if batch.is_empty()
                                        && let Some(ref f) = first
                                    {
                                        batch.extend_from_slice(f);
                                    }
                                    batch.extend_from_slice(&chunk);
                                }
                            }
                            let slice: &[u8] = if !batch.is_empty() {
                                &batch
                            } else if let Some(ref f) = first {
                                f
                            } else {
                                continue;
                            };
                            match this.update(cx, |t, cx| {
                                t.on_chunk(generation, workspace_token, id, slice, cx)
                            }) {
                                Ok(ChunkOutcome::Stop) | Err(_) => break,
                                Ok(ChunkOutcome::Flushed) => {
                                    pending_flush = None;
                                }
                                Ok(ChunkOutcome::Unchanged) => {}
                                Ok(ChunkOutcome::Deferred(remaining)) => {
                                    if pending_flush.is_none() {
                                        pending_flush =
                                            Some(cx.background_executor().timer(remaining));
                                    }
                                }
                            }
                        }
                    }
                }
            });
            let done = cx.spawn(async move |this, cx| {
                let outcome = match request.await {
                    Ok(inner) => inner,
                    Err(e) => Err(RequestError::Other(e.to_string())),
                };
                let _ = this.update(cx, |t, cx| {
                    t.on_done(generation, workspace_token, id, outcome, cx)
                });
            });
            if let Some(col) = self.columns.iter_mut().find(|c| c.id == id) {
                col.run = ColumnRun::Running {
                    text: SharedString::default(),
                    ttft_ms: None,
                };
                col.done_text = SharedString::default();
                col.builder = Some(MetricsBuilder::new());
                col.started = Some(Instant::now());
                col.last_ui_flush = None;
                col.tasks = vec![progress, done];
            }
        }
        cx.notify();
    }

    fn on_chunk(
        &mut self,
        generation: u64,
        workspace_token: WorkspaceToken,
        id: Ulid,
        chunk: &[u8],
        cx: &mut Context<Self>,
    ) -> ChunkOutcome {
        if generation != self.generation || !workspaces::is_token_current(cx, workspace_token) {
            return ChunkOutcome::Stop;
        }
        let Some(col) = self.columns.iter_mut().find(|c| c.id == id) else {
            return ChunkOutcome::Stop;
        };
        let (Some(builder), Some(started)) = (col.builder.as_mut(), col.started) else {
            return ChunkOutcome::Stop;
        };
        let prev_len = builder.text().len();
        let prev_ttft = builder.ttft_ms();
        builder.push_chunk(chunk, started.elapsed().as_millis() as u64);
        let next_ttft = builder.ttft_ms();
        if builder.text().len() == prev_len && next_ttft == prev_ttft {
            return ChunkOutcome::Unchanged;
        }
        let now = Instant::now();
        let first_ttft_arrived = prev_ttft.is_none() && next_ttft.is_some();
        if !first_ttft_arrived && let Some(prev_flush) = col.last_ui_flush {
            let elapsed = now.saturating_duration_since(prev_flush);
            if elapsed < STREAM_UI_FLUSH_INTERVAL {
                return ChunkOutcome::Deferred(STREAM_UI_FLUSH_INTERVAL - elapsed);
            }
        }
        col.last_ui_flush = Some(now);
        col.run = ColumnRun::Running {
            text: SharedString::from(builder.text().to_string()),
            ttft_ms: next_ttft,
        };
        cx.notify();
        ChunkOutcome::Flushed
    }

    fn flush_column_stream(
        &mut self,
        generation: u64,
        workspace_token: WorkspaceToken,
        id: Ulid,
        cx: &mut Context<Self>,
    ) -> bool {
        if generation != self.generation || !workspaces::is_token_current(cx, workspace_token) {
            return false;
        }
        let Some(col) = self.columns.iter_mut().find(|c| c.id == id) else {
            return false;
        };
        let Some(builder) = col.builder.as_ref() else {
            return false;
        };
        col.last_ui_flush = Some(Instant::now());
        col.run = ColumnRun::Running {
            text: SharedString::from(builder.text().to_string()),
            ttft_ms: builder.ttft_ms(),
        };
        cx.notify();
        true
    }

    fn on_done(
        &mut self,
        generation: u64,
        workspace_token: WorkspaceToken,
        id: Ulid,
        outcome: Result<HttpResponse, RequestError>,
        cx: &mut Context<Self>,
    ) {
        if generation != self.generation || !workspaces::is_token_current(cx, workspace_token) {
            return;
        }
        let Some(col) = self.columns.iter_mut().find(|c| c.id == id) else {
            return;
        };
        let live = col.builder.take().unwrap_or_default();
        col.run = match outcome {
            Ok(resp) => {
                let duration_ms = resp.meta.duration.as_millis() as u64;
                let is_sse = getcat_core::sse::is_sse(resp.meta.content_type.as_deref());
                let metrics = match (is_sse, resp.body.memory()) {
                    // 流式：最终指标按完整正文重算（进度事件与完成事件走不同任务，可能还没处理完），
                    // TTFT 取界面实时记录的那次
                    (true, Some(body)) => {
                        let ttft = live.ttft_ms();
                        let mut b = MetricsBuilder::new();
                        b.push_chunk(body, ttft.unwrap_or(duration_ms));
                        let mut m = b.finish(duration_ms, None);
                        m.ttft_ms = ttft.or(m.ttft_ms);
                        m
                    }
                    // 正文已落盘（超大）：用实时拼出来的
                    (true, None) => live.finish(duration_ms, None),
                    (false, body) => MetricsBuilder::new().finish(duration_ms, body),
                };
                col.done_text = SharedString::from(metrics.text.clone());
                ColumnRun::Done {
                    metrics,
                    status: resp.meta.status,
                }
            }
            Err(e) => {
                col.done_text = SharedString::default();
                ColumnRun::Failed(error_detail(&e))
            }
        };
        col.tasks.clear();
        cx.notify();
    }
}

impl Render for ModelCompareSheet {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let columns: Vec<AnyElement> = (0..self.columns.len())
            .map(|ix| self.render_column(ix, cx))
            .collect();
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let running = self.is_running();
        let candidates = self.candidates.iter().map(|c| {
            let id = c.id;
            let checked = self.is_chosen(id);
            Checkbox::new(SharedString::from(format!("model-compare-pick-{id}")))
                .label(c.name.clone())
                .checked(checked)
                .on_click(cx.listener(move |this, _, window, cx| this.toggle(id, window, cx)))
        });

        v_flex()
            .id("model-compare")
            .size_full()
            .gap_3()
            .overflow_y_scroll()
            .child(
                div()
                    .text_xs()
                    .text_color(muted)
                    .child(tr!("model_compare.hint")),
            )
            .child(
                div()
                    .text_xs()
                    .child(tr!("model_compare.pick", max = MAX_COLUMNS.to_string())),
            )
            .child(if self.candidates.is_empty() {
                div()
                    .text_xs()
                    .text_color(muted)
                    .child(tr!("model_compare.no_saved"))
                    .into_any_element()
            } else {
                v_flex()
                    .id("model-compare-candidates")
                    .max_h(px(160.))
                    .overflow_y_scroll()
                    .gap_1()
                    .children(candidates)
                    .into_any_element()
            })
            .child(div().text_xs().child(tr!("model_compare.prompt")))
            .child(
                div()
                    .h(px(120.))
                    .flex()
                    .flex_col()
                    .rounded(theme.radius)
                    .border_1()
                    .border_color(theme.border)
                    .overflow_hidden()
                    .child(
                        Editor::new(&self.prompt)
                            .aria_label(tr!("model_compare.prompt"))
                            .size_full(),
                    ),
            )
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(
                        Button::new("model-compare-run")
                            .primary()
                            .small()
                            .label(tr!("model_compare.run"))
                            .accessibility_label(tr!("model_compare.run"))
                            .disabled(self.columns.len() < MIN_COLUMNS)
                            .on_click(cx.listener(|this, _, _, cx| this.run(cx))),
                    )
                    .when(running, |h| {
                        h.child(
                            Button::new("model-compare-stop")
                                .outline()
                                .small()
                                .label(tr!("model_compare.stop"))
                                .accessibility_label(tr!("model_compare.stop"))
                                .on_click(cx.listener(|this, _, _, cx| this.stop(cx))),
                        )
                    })
                    .when_some(self.notice.clone(), |h, n| {
                        h.child(div().text_xs().text_color(cx.theme().warning).child(n))
                    }),
            )
            .child(h_flex().gap_2().items_start().children(columns))
    }
}

impl ModelCompareSheet {
    fn render_column(&self, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let col = &self.columns[ix];
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let metric = |label: SharedString, value: String| {
            h_flex()
                .justify_between()
                .text_xs()
                .child(div().text_color(muted).child(label))
                .child(value)
        };
        let dash = || "—".to_string();
        let (status, body, metrics): (Option<u16>, AnyElement, Option<&Metrics>) = match &col.run {
            ColumnRun::Idle => (
                None,
                div()
                    .text_xs()
                    .text_color(muted)
                    .child(tr!("model_compare.idle"))
                    .into_any_element(),
                None,
            ),
            ColumnRun::Running { text, .. } => (
                None,
                div()
                    .text_sm()
                    .child(if text.is_empty() {
                        tr!("model_compare.waiting")
                    } else {
                        text.clone()
                    })
                    .into_any_element(),
                None,
            ),
            ColumnRun::Done { metrics, status } => (
                Some(*status),
                div()
                    .text_sm()
                    .when(col.done_text.is_empty(), |d| d.text_color(muted))
                    .child(if col.done_text.is_empty() {
                        tr!("model_compare.no_text")
                    } else {
                        col.done_text.clone()
                    })
                    .into_any_element(),
                Some(metrics),
            ),
            ColumnRun::Failed(e) => (
                None,
                div()
                    .text_sm()
                    .text_color(theme.danger)
                    .child(e.clone())
                    .into_any_element(),
                None,
            ),
        };
        let ttft = match &col.run {
            ColumnRun::Running { ttft_ms, .. } => *ttft_ms,
            ColumnRun::Done { metrics, .. } => metrics.ttft_ms,
            _ => None,
        };
        let fmt_ms = |ms: u64| format_duration(std::time::Duration::from_millis(ms));
        let tokens = metrics
            .map(|m| {
                format!(
                    "{} / {}",
                    m.input_tokens.map(|n| n.to_string()).unwrap_or_else(dash),
                    m.output_tokens.map(|n| n.to_string()).unwrap_or_else(dash)
                )
            })
            .unwrap_or_else(dash);
        let cost = self
            .column_cost(ix, cx)
            .map(|c| format!("${c:.4}"))
            .unwrap_or_else(dash);
        v_flex()
            .flex_1()
            .min_w_0()
            .gap_2()
            .p_2()
            .rounded(theme.radius)
            .border_1()
            .border_color(theme.border)
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_sm()
                            .child(col.name.clone()),
                    )
                    .when_some(status, |h, s| {
                        h.child(
                            div()
                                .text_xs()
                                .text_color(status_color(s, cx))
                                .child(s.to_string()),
                        )
                    }),
            )
            .child(metric(
                tr!("model_compare.ttft"),
                ttft.map(fmt_ms).unwrap_or_else(dash),
            ))
            .child(metric(
                tr!("model_compare.duration"),
                metrics.map(|m| fmt_ms(m.duration_ms)).unwrap_or_else(dash),
            ))
            .child(metric(tr!("model_compare.tokens"), tokens))
            .child(metric(
                tr!("model_compare.throughput"),
                metrics
                    .and_then(|m| m.tokens_per_s())
                    .map(|t| format!("{t:.1} tok/s"))
                    .unwrap_or_else(dash),
            ))
            .child(metric(tr!("model_compare.cost"), cost))
            .child(
                h_flex()
                    .gap_1()
                    .child(
                        div().flex_1().child(
                            Input::new(&col.price_in)
                                .xsmall()
                                .aria_label(tr!("model_compare.price_in", name = col.name.clone())),
                        ),
                    )
                    .child(
                        div().flex_1().child(
                            Input::new(&col.price_out).xsmall().aria_label(tr!(
                                "model_compare.price_out",
                                name = col.name.clone()
                            )),
                        ),
                    ),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(muted)
                    .child(tr!("model_compare.price_hint")),
            )
            .child(
                div()
                    .pt_2()
                    .border_t_1()
                    .border_color(theme.border)
                    .child(body),
            )
            .into_any_element()
    }
}
