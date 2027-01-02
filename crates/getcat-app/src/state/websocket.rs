//! Tab 的 WebSocket 会话：连接状态、消息时间线（会话内，不落盘）与消息模板（随请求落盘）。

use std::time::{Duration, Instant};

use getcat_core::body::jsonc::pretty_jsonc;
use getcat_core::model::WsTemplate;
use getcat_core::vars;
use getcat_core::ws::{self, WsDir, WsError, WsEvent, WsKind, WsMessage, WsOutgoing};
use gpui_kit::component::scroll::ScrollbarHandle as _;
use gpui_kit::{App, Context, ScrollStrategy, SharedString, Task, Window, point, px};
use gpui_tokio::Tokio;
use tokio::sync::mpsc;

use crate::i18n::tr;
use crate::state::request_tab::{
    HistoryContext, RequestTab, bump_activity_pulse, push_protocol_history,
};
use crate::state::{collections, variables};

/// 时间线最多保留的消息数；超出后成批丢掉最早的（避免每条消息都整体搬移）
pub const MAX_MESSAGES: usize = 2000;
/// Per-tab byte budget across retained WebSocket messages.
pub const MAX_BUFFER_BYTES: usize = 32 * 1024 * 1024;
/// 「总超时 = 0（不限）」时握手仍需一个上限，免得连不上的地址一直挂在「连接中」
const DEFAULT_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum WsPhase {
    #[default]
    Idle,
    Connecting,
    Open {
        status: u16,
    },
    /// 已发 Close，等对端回应
    Closing,
    Closed {
        code: Option<u16>,
        reason: String,
    },
    Failed(SharedString),
}

/// Which direction the timeline shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WsDirFilter {
    #[default]
    All,
    Sent,
    Received,
}

impl WsDirFilter {
    pub const ALL: [WsDirFilter; 3] = [WsDirFilter::All, WsDirFilter::Sent, WsDirFilter::Received];
}

/// Message counts and payload bytes per direction, for the session status line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct WsStats {
    pub sent: usize,
    pub sent_bytes: u64,
    pub received: usize,
    pub received_bytes: u64,
}

#[derive(Default)]
pub struct WsConn {
    pub phase: WsPhase,
    pub dir_filter: WsDirFilter,
    pub messages: Vec<WsMessage<bytes::Bytes>>,
    pub(super) buffered_bytes: super::buffer::BufferBudget,
    pub selected: Option<usize>,
    stats: WsStats,
    /// When the current connection attempt began; `Some` while the session is active.
    pub started_at: Option<Instant>,
    pub handshake_headers: Vec<(String, String)>,
    outgoing: Option<mpsc::Sender<WsOutgoing>>,
    /// 接收事件的前台任务；drop 即丢弃事件接收端，后台连接随之收尾
    task: Option<Task<()>>,
    history_ctx: Option<HistoryContext>,
    generation: u64,
}

impl<B: AsRef<[u8]>> super::buffer::HistoryItem for WsMessage<B> {
    fn retained_bytes(&self) -> usize {
        self.data.as_ref().len()
    }
}

impl WsConn {
    pub(crate) fn omitted(&self) -> usize {
        self.buffered_bytes.omitted
    }

    /// Indexes of the messages the timeline shows. Text matches case-insensitively; binary
    /// messages have no text, so any search hides them.
    pub fn visible_messages(&self, dir: WsDirFilter, needle: &str) -> Vec<usize> {
        let trimmed = needle.trim();
        if dir == WsDirFilter::All && trimmed.is_empty() {
            return (0..self.messages.len()).collect();
        }
        let needle = trimmed.to_lowercase();
        self.messages
            .iter()
            .enumerate()
            .filter(|(_, m)| Self::matches_filter(m, dir, &needle))
            .map(|(ix, _)| ix)
            .collect()
    }

    fn matches_filter(m: &WsMessage<bytes::Bytes>, dir: WsDirFilter, needle_lower: &str) -> bool {
        let dir_ok = match dir {
            WsDirFilter::All => true,
            WsDirFilter::Sent => m.dir == WsDir::Sent,
            WsDirFilter::Received => m.dir == WsDir::Received,
        };
        if !dir_ok {
            return false;
        }
        needle_lower.is_empty()
            || (m.kind == WsKind::Text
                && String::from_utf8_lossy(&m.data)
                    .to_lowercase()
                    .contains(needle_lower))
    }

    pub fn visible_count(&self, dir: WsDirFilter, needle: &str) -> usize {
        let trimmed = needle.trim();
        if dir == WsDirFilter::All && trimmed.is_empty() {
            return self.messages.len();
        }
        let needle = trimmed.to_lowercase();
        self.messages
            .iter()
            .filter(|m| Self::matches_filter(m, dir, &needle))
            .count()
    }

    pub fn has_visible(&self, dir: WsDirFilter, needle: &str) -> bool {
        let trimmed = needle.trim();
        if dir == WsDirFilter::All && trimmed.is_empty() {
            return !self.messages.is_empty();
        }
        let needle = trimmed.to_lowercase();
        self.messages
            .iter()
            .any(|m| Self::matches_filter(m, dir, &needle))
    }

    pub fn stats(&self) -> WsStats {
        if self.stats.sent + self.stats.received == self.messages.len() {
            return self.stats;
        }
        let mut s = WsStats::default();
        for m in &self.messages {
            let len = m.data.len() as u64;
            match m.dir {
                WsDir::Sent => {
                    s.sent += 1;
                    s.sent_bytes += len;
                }
                WsDir::Received => {
                    s.received += 1;
                    s.received_bytes += len;
                }
            }
        }
        s
    }

    /// 连接中 / 已连接 / 关闭中：URL 栏按钮显示「断开」
    pub fn is_active(&self) -> bool {
        matches!(
            self.phase,
            WsPhase::Connecting | WsPhase::Open { .. } | WsPhase::Closing
        )
    }

    pub fn can_send(&self) -> bool {
        self.outgoing.is_some() && matches!(self.phase, WsPhase::Open { .. })
    }

    pub(crate) fn generation(&self) -> u64 {
        self.generation
    }

    #[cfg(test)]
    pub(crate) fn set_history_ctx_for_test(&mut self, ctx: HistoryContext) {
        self.history_ctx = Some(ctx);
    }

    pub(crate) fn clear_messages(&mut self) {
        self.messages.clear();
        self.buffered_bytes.clear();
        self.selected = None;
        self.stats = WsStats::default();
    }

    fn push(&mut self, msg: WsMessage) -> usize {
        self.push_with_budget(msg, MAX_BUFFER_BYTES)
    }

    pub(crate) fn push_with_budget(&mut self, msg: WsMessage, max_bytes: usize) -> usize {
        let Some(cut) = self
            .buffered_bytes
            .admit(&self.messages, &msg, MAX_MESSAGES, max_bytes)
        else {
            return 0;
        };
        let len = msg.data.len();
        match msg.dir {
            WsDir::Sent => {
                self.stats.sent += 1;
                self.stats.sent_bytes += len as u64;
            }
            WsDir::Received => {
                self.stats.received += 1;
                self.stats.received_bytes += len as u64;
            }
        }
        self.messages.push(WsMessage {
            data: super::buffer::history_bytes(msg.data),
            dir: msg.dir,
            kind: msg.kind,
            at_ms: msg.at_ms,
        });
        if cut > 0 {
            for evicted in self.messages.drain(..cut) {
                let evicted_len = evicted.data.len();
                match evicted.dir {
                    WsDir::Sent => {
                        self.stats.sent = self.stats.sent.saturating_sub(1);
                        self.stats.sent_bytes =
                            self.stats.sent_bytes.saturating_sub(evicted_len as u64);
                    }
                    WsDir::Received => {
                        self.stats.received = self.stats.received.saturating_sub(1);
                        self.stats.received_bytes =
                            self.stats.received_bytes.saturating_sub(evicted_len as u64);
                    }
                }
            }
            self.selected = self.selected.and_then(|ix| ix.checked_sub(cut));
            cut
        } else {
            0
        }
    }

    /// 立即放弃当前连接（改 URL 时）：丢掉发送端与接收任务，后台连接自行发 Close 收尾。
    fn teardown(&mut self) {
        self.generation += 1;
        self.outgoing = None;
        self.task = None;
        self.phase = WsPhase::Idle;
        self.started_at = None;
        self.history_ctx = None;
    }
}

pub fn ws_error_text(e: &WsError) -> SharedString {
    match e {
        WsError::InvalidUrl(u) => tr!("ws.error_invalid_url", url = u),
        WsError::InvalidHeader(h) => tr!("ws.error_invalid_header", name = h),
        WsError::Timeout => tr!("ws.error_timeout"),
        WsError::Http { status } => tr!("ws.error_http", status = status),
        WsError::Connect(m) => m.clone().into(),
    }
}

/// 模板名：消息第一行非空文字，过长截断
fn template_name(text: &str, ix: usize) -> String {
    let line = text.lines().map(str::trim).find(|l| !l.is_empty());
    match line {
        Some(l) if l.chars().count() > 32 => {
            let head: String = l.chars().take(32).collect();
            format!("{head}…")
        }
        Some(l) => l.to_string(),
        None => tr!("ws.template_default_name", n = ix + 1).to_string(),
    }
}

impl RequestTab {
    /// Whether this tab is a WebSocket request (an explicit kind, not inferred from the URL).
    pub fn is_websocket(&self, _cx: &App) -> bool {
        self.kind == getcat_core::model::RequestKind::WebSocket
    }

    /// URL 栏按钮：未连接则连接，否则断开
    pub fn ws_toggle(&mut self, cx: &mut Context<Self>) {
        if self.ws.is_active() {
            self.ws_disconnect(cx);
        } else {
            self.ws_connect(cx);
        }
    }

    /// 用合成后的请求（文件夹继承、变量、鉴权头）握手并记录连接结果到历史。前置 / 后置操作不执行。
    pub fn ws_connect(&mut self, cx: &mut Context<Self>) {
        if self.ws.is_active() {
            return;
        }
        let history_ctx = self.snapshot_history_context(cx);
        let (resolved_draft, _) = self.resolve_effective_draft(self.draft(cx), cx);
        let mut req_settings = crate::state::workspaces::effective_request_settings(cx);
        req_settings.proxy = crate::bridge::resolved_proxy(cx);
        let timeout = match req_settings.timeout_secs {
            0 => DEFAULT_HANDSHAKE_TIMEOUT,
            s => Duration::from_secs(s),
        };
        let req =
            match ws::request_from_draft_with_settings(&resolved_draft, &req_settings, timeout) {
                Ok(req) => req,
                Err(e) => {
                    let msg = crate::ui::text::error_detail(&e);
                    push_protocol_history(
                        history_ctx,
                        None,
                        None,
                        Some("connect".into()),
                        0,
                        None,
                        Some(msg.to_string()),
                        cx,
                    );
                    self.ws.phase = WsPhase::Failed(msg);
                    cx.notify();
                    return;
                }
            };
        self.ws.generation += 1;
        let generation = self.ws.generation;
        self.ws.clear_messages();
        self.ws_detail_cache.borrow_mut().take();
        self.ws.handshake_headers.clear();
        self.ws_timeline_scroll.set_offset(point(px(0.), px(0.)));
        self.ws.phase = WsPhase::Connecting;
        self.ws.started_at = Some(Instant::now());
        self.ws.history_ctx = Some(history_ctx);
        bump_activity_pulse(cx);
        let connect = Tokio::spawn(cx, ws::connect(req));
        self.ws.task = Some(cx.spawn(async move |this, cx| {
            let session = match connect.await {
                Ok(Ok(session)) => session,
                Ok(Err(e)) => {
                    let text = ws_error_text(&e);
                    let _ = this.update(cx, |t, cx| t.ws_fail(generation, text, cx));
                    return;
                }
                Err(e) => {
                    let text: SharedString = e.to_string().into();
                    let _ = this.update(cx, |t, cx| t.ws_fail(generation, text, cx));
                    return;
                }
            };
            let ws::WsSession {
                outgoing,
                mut events,
            } = session;
            let attached = this
                .update(cx, |t, _| {
                    if t.ws.generation != generation {
                        return false;
                    }
                    t.ws.outgoing = Some(outgoing);
                    true
                })
                .unwrap_or(false);
            if !attached {
                return;
            }
            while let Some(first) = events.recv().await {
                let mut batch = vec![first];
                while let Ok(ev) = events.try_recv() {
                    batch.push(ev);
                }
                let keep = this
                    .update(cx, |t, cx| t.ws_apply_batch(generation, batch, cx))
                    .unwrap_or(false);
                if !keep {
                    return;
                }
            }
            // 后台任务结束却没报告关闭（理论上不会）：按无关闭码的关闭处理
            let _ = this.update(cx, |t, cx| {
                if t.ws.generation == generation && t.ws.is_active() {
                    t.ws.outgoing = None;
                    t.ws.phase = WsPhase::Closed {
                        code: None,
                        reason: String::new(),
                    };
                    t.ws.started_at = None;
                    bump_activity_pulse(cx);
                    cx.notify();
                }
            });
        }));
        cx.notify();
    }

    fn ws_fail(&mut self, generation: u64, text: SharedString, cx: &mut Context<Self>) {
        if self.ws.generation != generation {
            return;
        }
        if let Some(ctx) = self.ws.history_ctx.take() {
            let duration_ms = self
                .ws
                .started_at
                .map(|s| s.elapsed().as_millis() as u64)
                .unwrap_or(0);
            push_protocol_history(
                ctx,
                None,
                None,
                Some("connect".into()),
                duration_ms,
                None,
                Some(text.to_string()),
                cx,
            );
        }
        self.ws.outgoing = None;
        self.ws.phase = WsPhase::Failed(text);
        self.ws.started_at = None;
        bump_activity_pulse(cx);
        cx.notify();
    }

    #[cfg(test)]
    pub(crate) fn ws_apply(
        &mut self,
        generation: u64,
        ev: WsEvent,
        cx: &mut Context<Self>,
    ) -> bool {
        self.ws_apply_batch(generation, vec![ev], cx)
    }

    fn ws_apply_batch(
        &mut self,
        generation: u64,
        events: Vec<WsEvent>,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.ws.generation != generation {
            return false;
        }
        let mut follow = None;
        let mut pushed_any = false;
        let mut total_trimmed = 0usize;
        let mut transition = false;
        for ev in events {
            // Only state transitions matter to the running list, not every message.
            if !matches!(ev, WsEvent::Message(_)) {
                transition = true;
            }
            match ev {
                WsEvent::Opened { status, headers } => {
                    if let Some(ctx) = self.ws.history_ctx.take() {
                        let duration_ms = self
                            .ws
                            .started_at
                            .map(|s| s.elapsed().as_millis() as u64)
                            .unwrap_or(0);
                        push_protocol_history(
                            ctx,
                            None,
                            Some("Connected".into()),
                            Some(format!("HTTP {status}")),
                            duration_ms,
                            None,
                            None,
                            cx,
                        );
                    }
                    self.ws.phase = WsPhase::Open { status };
                    self.ws.handshake_headers = headers;
                }
                WsEvent::Message(msg) => {
                    if follow.is_none() {
                        follow = Some(self.ws_is_at_bottom(cx));
                    }
                    total_trimmed += self.ws.push(msg);
                    pushed_any = true;
                }
                WsEvent::Closed { code, reason } => {
                    self.ws.history_ctx = None;
                    self.ws.outgoing = None;
                    self.ws.phase = WsPhase::Closed { code, reason };
                    self.ws.started_at = None;
                }
                WsEvent::Error(e) => {
                    if let Some(ctx) = self.ws.history_ctx.take() {
                        let duration_ms = self
                            .ws
                            .started_at
                            .map(|s| s.elapsed().as_millis() as u64)
                            .unwrap_or(0);
                        push_protocol_history(
                            ctx,
                            None,
                            None,
                            Some("connect".into()),
                            duration_ms,
                            None,
                            Some(e.clone()),
                            cx,
                        );
                    }
                    self.ws.outgoing = None;
                    self.ws.phase = WsPhase::Failed(e.into());
                    self.ws.started_at = None;
                }
            }
        }
        if pushed_any {
            if follow == Some(true) {
                self.ws_scroll_to_bottom_inner(cx);
            } else if total_trimmed > 0
                && self.ws.dir_filter == WsDirFilter::All
                && self
                    .ws_filter_input
                    .as_ref()
                    .is_none_or(|i| i.read(cx).value().trim().is_empty())
            {
                // Keep the inspected historical viewport steady when old leading frames are evicted.
                let cur = self.ws_timeline_scroll.offset();
                let shifted_y =
                    (cur.y + crate::ui::ws_view::row_height(cx) * total_trimmed as f32).min(px(0.));
                self.ws_timeline_scroll.set_offset(point(cur.x, shifted_y));
            }
        }
        if transition {
            bump_activity_pulse(cx);
        }
        cx.notify();
        true
    }

    /// Returns true when the timeline scroll handle is currently at (or already queued for) the
    /// bottom. Only call from state updates, never inside `Render`, so fast-layer wheel scrolling
    /// is not invalidated.
    pub(crate) fn ws_handle_is_at_bottom(&self, cx: &App) -> bool {
        let (pending_bottom, base_handle) = {
            let state = self.ws_timeline_scroll.0.borrow();
            let pending_bottom = state
                .deferred_scroll_to_item
                .is_some_and(|d| d.strategy == ScrollStrategy::Bottom);
            (pending_bottom, state.base_handle.clone())
        };
        if pending_bottom {
            return true;
        }
        let offset = base_handle.offset();
        let max = base_handle.max_offset();
        max.y <= px(0.) || (-offset.y + crate::ui::ws_view::row_height(cx)) >= max.y
    }

    /// Returns true when new messages should auto-follow to the bottom. Treating an empty visible
    /// list as at-bottom avoids stale scroll bounds left over from an earlier filter or session.
    pub(crate) fn ws_is_at_bottom(&self, cx: &App) -> bool {
        self.ws_handle_is_at_bottom(cx) || !self.ws_has_visible(cx)
    }

    fn ws_visible_count(&self, cx: &App) -> usize {
        let needle = self
            .ws_filter_input
            .as_ref()
            .map(|i| i.read(cx).value())
            .unwrap_or_default();
        self.ws.visible_count(self.ws.dir_filter, &needle)
    }

    fn ws_has_visible(&self, cx: &App) -> bool {
        let needle = self
            .ws_filter_input
            .as_ref()
            .map(|i| i.read(cx).value())
            .unwrap_or_default();
        self.ws.has_visible(self.ws.dir_filter, &needle)
    }

    /// Queue a strict scroll to the last visible timeline row while preserving horizontal offset.
    pub(crate) fn ws_scroll_to_bottom_inner(&mut self, cx: &App) {
        let x = self.ws_timeline_scroll.offset().x;
        if let Some(last_row) = self.ws_visible_count(cx).checked_sub(1) {
            self.ws_timeline_scroll
                .scroll_to_item_strict(last_row, ScrollStrategy::Bottom);
        } else {
            self.ws_timeline_scroll.set_offset(point(x, px(0.)));
        }
    }

    /// Jump the WebSocket timeline to the latest visible row and resume sticky-bottom follow.
    pub fn ws_scroll_to_bottom(&mut self, cx: &mut Context<Self>) {
        self.ws_scroll_to_bottom_inner(cx);
        cx.notify();
    }

    /// 主动断开：丢掉发送端即让后台发 Close（1000）并等对端回应；握手中直接放弃。
    pub fn ws_disconnect(&mut self, cx: &mut Context<Self>) {
        match self.ws.phase {
            WsPhase::Open { .. } => {
                self.ws.outgoing = None;
                self.ws.phase = WsPhase::Closing;
            }
            // 握手未完成或对端迟迟不回 Close：直接放弃
            WsPhase::Connecting | WsPhase::Closing => self.ws.teardown(),
            _ => return,
        }
        bump_activity_pulse(cx);
        cx.notify();
    }

    /// URL 改动时调用：连接属于旧地址，立即放弃
    pub(crate) fn ws_on_url_changed(&mut self) {
        if self.ws.is_active() {
            self.ws.teardown();
        }
    }

    /// Send the composer text (expanding `{{var}}` from active env/folder) and clear the composer
    /// once queued; keeps the text intact if the channel is full (`Notice::WsBusy`).
    pub fn ws_send(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tx) = self.ws.outgoing.clone() else {
            return;
        };
        let Some(composer) = self.ws_composer.clone() else {
            return;
        };
        let mut text = composer.read(cx).text().to_string();
        if text.is_empty() {
            return;
        }
        let chain = collections::chain(cx, self.saved_folder);
        let env_id = self.effective_environment(cx);
        let ctx = variables::variables(cx).context_for_env(&chain, env_id);
        vars::Resolver::new(&ctx).resolve_in(&mut text);
        if tx.try_send(WsOutgoing::Text(text)).is_err() {
            // Channel full means peer is slow or closing: warn without discarding the unsent draft.
            self.notice = Some(crate::state::request_tab::Notice::WsBusy);
        } else {
            composer.update(cx, |e, cx| e.set_value("", window, cx));
            self.ws_composer_invalid_json = false;
            self.ws_scroll_to_bottom_inner(cx);
        }
        cx.notify();
    }

    pub fn ws_select(&mut self, ix: usize, cx: &mut Context<Self>) {
        if let Some(msg) = self.ws.messages.get(ix) {
            self.ws.selected = Some(ix);
            self.ws_detail_open = true;
            let raw = crate::ui::ws_view::detail(msg);
            self.ws_detail_mode = if msg.kind == WsKind::Text
                && crate::ui::result_viewer::try_pretty_json(&raw).is_some()
            {
                crate::ui::result_viewer::ViewMode::Formatted
            } else {
                crate::ui::result_viewer::ViewMode::Raw
            };
        } else {
            self.ws.selected = None;
            self.ws_detail_open = false;
        }
        cx.notify();
    }

    pub fn ws_clear_selection(&mut self, cx: &mut Context<Self>) {
        let changed = self.ws.selected.take().is_some() || self.ws_detail_open;
        self.ws_detail_open = false;
        if changed {
            cx.notify();
        }
    }

    /// Closes the full-area compact detail view while keeping the message row highlighted
    /// in the timeline so the user remembers where they were.
    pub fn ws_back_to_list(&mut self, cx: &mut Context<Self>) {
        if self.ws_detail_open {
            self.ws_detail_open = false;
            cx.notify();
        }
    }

    pub fn ws_toggle_composer_collapsed(&mut self, cx: &mut Context<Self>) {
        self.ws_composer_collapsed = !self.ws_composer_collapsed;
        cx.notify();
    }

    /// Re-indent JSON in the WebSocket composer without reordering keys. Invalid JSON leaves
    /// the editor untouched and shows a non-blocking hint under the composer.
    pub fn ws_format_composer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(composer) = self.ws_composer.clone() else {
            if self.ws_composer_invalid_json {
                self.ws_composer_invalid_json = false;
                cx.notify();
            }
            return;
        };
        let text = composer.read(cx).text().to_string();
        if text.trim().is_empty() {
            if self.ws_composer_invalid_json {
                self.ws_composer_invalid_json = false;
                cx.notify();
            }
            return;
        }
        let Some(formatted_bytes) = pretty_jsonc(text.as_bytes()) else {
            self.ws_composer_invalid_json = true;
            cx.notify();
            return;
        };
        self.ws_composer_invalid_json = false;
        let formatted = String::from_utf8_lossy(&formatted_bytes).into_owned();
        if formatted == text {
            cx.notify();
            return;
        }
        // `replace_all` keeps a single undo step so the user can revert formatting with Cmd/Ctrl+Z.
        composer.update(cx, |e, cx| e.replace_all(formatted, window, cx));
    }

    pub fn set_ws_dir_filter(&mut self, filter: WsDirFilter, cx: &mut Context<Self>) {
        let follow = self.ws_is_at_bottom(cx);
        self.ws.dir_filter = filter;
        self.ws.selected = None;
        self.ws_detail_open = false;
        if follow {
            self.ws_scroll_to_bottom_inner(cx);
        }
        cx.notify();
    }

    /// Timeline rows after the direction filter and the search box.
    pub fn ws_visible(&self, cx: &App) -> Vec<usize> {
        let needle = self
            .ws_filter_input
            .as_ref()
            .map(|i| i.read(cx).value())
            .unwrap_or_default();
        self.ws.visible_messages(self.ws.dir_filter, &needle)
    }

    pub fn ws_clear_messages(&mut self, cx: &mut Context<Self>) {
        self.ws.clear_messages();
        self.ws_detail_cache.borrow_mut().take();
        self.ws_timeline_scroll.set_offset(point(px(0.), px(0.)));
        cx.notify();
    }

    /// 把编辑器当前内容存为模板（随请求保存）
    pub fn ws_save_template(&mut self, cx: &mut Context<Self>) {
        let Some(composer) = &self.ws_composer else {
            return;
        };
        let text = composer.read(cx).text().to_string();
        if text.trim().is_empty() {
            return;
        }
        let name = template_name(&text, self.ws_templates.len());
        self.ws_templates.push(WsTemplate { name, text });
        self.mark_dirty(cx);
        cx.notify();
    }

    pub fn ws_apply_template(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(t) = self.ws_templates.get(ix) else {
            return;
        };
        let text = t.text.clone();
        self.ws_composer_invalid_json = false;
        let composer = self.ensure_ws_composer(window, cx);
        composer.update(cx, |e, cx| e.set_value(text, window, cx));
        cx.notify();
    }

    pub fn ws_delete_template(&mut self, ix: usize, cx: &mut Context<Self>) {
        if ix < self.ws_templates.len() {
            self.ws_templates.remove(ix);
            self.mark_dirty(cx);
            cx.notify();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use getcat_core::ws::{WsDir, WsKind};

    fn msg(n: u8) -> WsMessage {
        WsMessage {
            dir: WsDir::Received,
            kind: WsKind::Text,
            data: vec![n],
            at_ms: 0,
        }
    }

    #[test]
    fn timeline_trims_in_batches_and_keeps_selection() {
        let mut conn = WsConn::default();
        for i in 0..MAX_MESSAGES {
            conn.push(msg((i % 250) as u8));
        }
        conn.selected = Some(MAX_MESSAGES - 1);
        conn.push(msg(1));
        assert_eq!(conn.messages.len(), MAX_MESSAGES + 1 - MAX_MESSAGES / 10);
        assert_eq!(conn.omitted(), MAX_MESSAGES / 10);
        assert_eq!(conn.selected, Some(MAX_MESSAGES - 1 - MAX_MESSAGES / 10));
        conn.selected = Some(0);
        for _ in 0..MAX_MESSAGES {
            conn.push(msg(2));
        }
        assert_eq!(conn.selected, None);
    }

    #[test]
    fn template_names_use_first_line() {
        assert_eq!(template_name("\n  {\"op\":1}\nmore", 0), "{\"op\":1}");
        let long = "x".repeat(40);
        assert_eq!(template_name(&long, 0), format!("{}…", "x".repeat(32)));
    }
}
