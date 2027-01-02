//! Socket.IO session state and Tokio task lifecycle for Socket.IO request tabs.

use std::cell::Cell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use getcat_core::model::{RequestKind, SocketIoTemplate, SocketIoTransport, SocketIoVersion};
use getcat_core::socketio::{self, SocketIoCmd, SocketIoEvent, SocketIoSession};
use getcat_core::vars;
use gpui_kit::component::input::{EditorState, InputEvent, InputState};
use gpui_kit::{
    AppContext as _, Context, Entity, ScrollHandle, SharedString, Subscription, Task, Window,
};
use gpui_tokio::Tokio;
use tokio::sync::mpsc;

use crate::i18n::tr;
use crate::state::request_tab::{
    HistoryContext, RequestTab, bump_activity_pulse, push_protocol_history,
};
use crate::state::{collections, variables};
use crate::ui::result_viewer::{
    PreparedResult, ResultViewerState, ViewMode, prepare_result, try_pretty_json,
};

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_MESSAGES: usize = 2000;
const MAX_BUFFER_BYTES: usize = 32 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum SocketIoPhase {
    #[default]
    Idle,
    Connecting,
    Connected {
        sid: String,
        namespace: String,
        transport: String,
    },
    Disconnected(String),
    Failed(SharedString),
}

impl SocketIoPhase {
    pub fn is_active(&self) -> bool {
        matches!(
            self,
            SocketIoPhase::Connecting | SocketIoPhase::Connected { .. }
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SocketIoDir {
    Sent,
    Received,
    Ack,
    System,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SocketIoItem<B = String> {
    pub dir: SocketIoDir,
    pub namespace: String,
    pub event: String,
    pub args_json: B,
    pub ack_id: Option<u64>,
    pub at_ms: u64,
}

#[derive(Default)]
pub struct SocketIoState {
    pub phase: SocketIoPhase,
    pub items: Vec<SocketIoItem<super::buffer::HistoryText>>,
    pub(super) buffered_bytes: super::buffer::BufferBudget,
    pub selected: Option<usize>,
    pub expect_ack: bool,
    pub started_at: Option<Instant>,
    pub sidebar_scroll: ScrollHandle,
    pub timeline_scroll: ScrollHandle,
    pub path_input: Option<Entity<InputState>>,
    pub namespace_input: Option<Entity<InputState>>,
    pub auth_editor: Option<Entity<EditorState>>,
    pub listener_input: Option<Entity<InputState>>,
    pub filter_input: Option<Entity<InputState>>,
    pub event_input: Option<Entity<InputState>>,
    pub payload_editor: Option<Entity<EditorState>>,
    pub detail_viewer: Option<ResultViewerState>,
    pub detail_prepared: Option<PreparedResult>,
    pub detail_mode: ViewMode,
    pub detail_synced: bool,
    pub detail_open: bool,
    pub composer_collapsed: bool,
    pub timeline_height: Rc<Cell<f32>>,
    subs: Vec<Subscription>,
    outgoing: Option<mpsc::Sender<SocketIoCmd>>,
    task: Option<Task<()>>,
    history_ctx: Option<HistoryContext>,
    generation: u64,
}

impl<B: AsRef<[u8]>> super::buffer::HistoryItem for SocketIoItem<B> {
    fn retained_bytes(&self) -> usize {
        self.namespace.len() + self.event.len() + self.args_json.as_ref().len() + 64
    }
}

impl SocketIoState {
    pub(crate) fn omitted(&self) -> usize {
        self.buffered_bytes.omitted
    }

    pub(crate) fn clear_messages(&mut self) {
        self.items.clear();
        self.buffered_bytes.clear();
        self.selected = None;
        self.detail_prepared = None;
        self.detail_synced = false;
        self.detail_open = false;
    }

    pub fn reset(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.outgoing = None;
        self.task = None;
        self.phase = SocketIoPhase::Idle;
        self.clear_messages();
        self.started_at = None;
        self.history_ctx = None;
    }

    pub fn can_emit(&self) -> bool {
        self.outgoing.is_some() && matches!(self.phase, SocketIoPhase::Connected { .. })
    }

    fn push(&mut self, item: SocketIoItem) {
        self.push_with_budget(item, MAX_BUFFER_BYTES);
    }

    pub(crate) fn push_with_budget(&mut self, item: SocketIoItem, max_bytes: usize) {
        if let Some(cut) = self
            .buffered_bytes
            .admit(&self.items, &item, MAX_MESSAGES, max_bytes)
        {
            self.items.drain(..cut);
            self.items.push(SocketIoItem {
                args_json: item.args_json.into(),
                dir: item.dir,
                namespace: item.namespace,
                event: item.event,
                ack_id: item.ack_id,
                at_ms: item.at_ms,
            });
            self.selected = self.selected.and_then(|ix| ix.checked_sub(cut));
        }
    }

    pub fn visible_indices(&self, needle: &str, active_listeners: &[String]) -> Vec<usize> {
        let q = needle.trim().to_ascii_lowercase();
        self.items
            .iter()
            .enumerate()
            .filter(|(_, item)| {
                let listener_ok = active_listeners.is_empty()
                    || item.dir == SocketIoDir::System
                    || item.dir == SocketIoDir::Ack
                    || active_listeners
                        .iter()
                        .any(|l| l.eq_ignore_ascii_case(&item.event));
                if !listener_ok {
                    return false;
                }
                if q.is_empty() {
                    return true;
                }
                item.event.to_ascii_lowercase().contains(&q)
                    || item.args_json.to_ascii_lowercase().contains(&q)
            })
            .map(|(ix, _)| ix)
            .collect()
    }
}

impl RequestTab {
    pub fn is_socketio(&self) -> bool {
        self.kind == RequestKind::SocketIo
    }

    pub fn ensure_socketio_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.socketio_state.path_input.is_none() {
            let initial = self.socketio_settings.path.clone();
            let input = cx.new(|cx| {
                let mut s = InputState::new(window, cx).placeholder("/socket.io");
                s.set_value(initial, window, cx);
                s
            });
            let sub = cx.subscribe_in(&input, window, |this, inp, ev: &InputEvent, _, cx| {
                if matches!(ev, InputEvent::Change) {
                    this.socketio_settings.path = inp.read(cx).value().to_string();
                    this.mark_dirty(cx);
                }
            });
            self.socketio_state.subs.push(sub);
            self.socketio_state.path_input = Some(input);
        }
        if self.socketio_state.namespace_input.is_none() {
            let initial = self.socketio_settings.namespace.clone();
            let input = cx.new(|cx| {
                let mut s = InputState::new(window, cx).placeholder("/");
                s.set_value(initial, window, cx);
                s
            });
            let sub = cx.subscribe_in(&input, window, |this, inp, ev: &InputEvent, _, cx| {
                if matches!(ev, InputEvent::Change) {
                    this.socketio_settings.namespace = inp.read(cx).value().to_string();
                    this.mark_dirty(cx);
                }
            });
            self.socketio_state.subs.push(sub);
            self.socketio_state.namespace_input = Some(input);
        }
        if self.socketio_state.auth_editor.is_none() {
            let initial = self.socketio_settings.auth_json.clone();
            let ed = cx.new(|cx| {
                let mut s = EditorState::new(window, cx)
                    .language("json")
                    .soft_wrap(true);
                if !initial.is_empty() {
                    s.set_value(initial, window, cx);
                }
                s
            });
            let sub = cx.subscribe_in(&ed, window, |this, editor, ev: &InputEvent, _, cx| {
                if matches!(ev, InputEvent::Change) {
                    this.socketio_settings.auth_json = editor.read(cx).text().to_string();
                    this.mark_dirty(cx);
                }
            });
            self.socketio_state.subs.push(sub);
            self.socketio_state.auth_editor = Some(ed);
        }
        if self.socketio_state.listener_input.is_none() {
            let input = cx.new(|cx| {
                InputState::new(window, cx).placeholder(tr!("socketio.listener_placeholder"))
            });
            self.socketio_state.listener_input = Some(input);
        }
        if self.socketio_state.filter_input.is_none() {
            let input = cx.new(|cx| {
                InputState::new(window, cx).placeholder(tr!("socketio.filter_placeholder"))
            });
            let sub = cx.observe(&input, |_, _, cx| cx.notify());
            self.socketio_state.subs.push(sub);
            self.socketio_state.filter_input = Some(input);
        }
        if self.socketio_state.event_input.is_none() {
            let input = cx.new(|cx| {
                let mut s =
                    InputState::new(window, cx).placeholder(tr!("socketio.event_placeholder"));
                s.set_value("message", window, cx);
                s
            });
            self.socketio_state.event_input = Some(input);
        }
        if self.socketio_state.payload_editor.is_none() {
            let ed = cx.new(|cx| {
                EditorState::new(window, cx)
                    .language("json")
                    .soft_wrap(self.applied_wrap.0)
            });
            self.socketio_state.payload_editor = Some(ed);
        }
    }

    pub(super) fn sync_socketio_placeholders(&self, window: &mut Window, cx: &mut gpui_kit::App) {
        for (input, key) in [
            (
                &self.socketio_state.listener_input,
                "socketio.listener_placeholder",
            ),
            (
                &self.socketio_state.filter_input,
                "socketio.filter_placeholder",
            ),
            (
                &self.socketio_state.event_input,
                "socketio.event_placeholder",
            ),
        ] {
            if let Some(inp) = input {
                inp.update(cx, |s, cx| s.set_placeholder(tr!(key), window, cx));
            }
        }
    }

    pub fn sync_socketio_inputs_from_settings(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(p) = &self.socketio_state.path_input {
            p.update(cx, |s, cx| {
                s.set_value(self.socketio_settings.path.clone(), window, cx)
            });
        }
        if let Some(ns) = &self.socketio_state.namespace_input {
            ns.update(cx, |s, cx| {
                s.set_value(self.socketio_settings.namespace.clone(), window, cx)
            });
        }
        if let Some(auth) = &self.socketio_state.auth_editor {
            auth.update(cx, |s, cx| {
                s.set_value(self.socketio_settings.auth_json.clone(), window, cx)
            });
        }
    }

    pub fn socketio_toggle(&mut self, cx: &mut Context<Self>) {
        if self.socketio_state.phase.is_active() {
            self.socketio_disconnect(cx);
        } else {
            self.socketio_connect(cx);
        }
    }

    pub fn socketio_connect(&mut self, cx: &mut Context<Self>) {
        if self.socketio_state.phase.is_active() {
            return;
        }
        let history_ctx = self.snapshot_history_context(cx);
        let (resolved, _) = self.resolve_effective_draft(self.draft(cx), cx);
        let req_settings = crate::state::workspaces::effective_request_settings(cx);
        let timeout = match req_settings.timeout_secs {
            0 => DEFAULT_TIMEOUT,
            s => Duration::from_secs(s),
        };
        let req = match socketio::request_from_draft(&resolved, req_settings.verify_tls, timeout) {
            Ok(r) => r,
            Err(e) => {
                let msg = e.to_string();
                push_protocol_history(
                    history_ctx,
                    None,
                    None,
                    Some("connect".into()),
                    0,
                    None,
                    Some(msg.clone()),
                    cx,
                );
                self.socketio_state.phase = SocketIoPhase::Failed(msg.into());
                cx.notify();
                return;
            }
        };
        self.socketio_state.generation = self.socketio_state.generation.wrapping_add(1);
        let generation = self.socketio_state.generation;
        self.socketio_state.clear_messages();
        self.socketio_state.phase = SocketIoPhase::Connecting;
        self.socketio_state.started_at = Some(Instant::now());
        self.socketio_state.history_ctx = Some(history_ctx);
        bump_activity_pulse(cx);

        let connect = Tokio::spawn(cx, socketio::connect(req));
        self.socketio_state.task = Some(cx.spawn(async move |this, cx| {
            let session = match connect.await {
                Ok(Ok(s)) => s,
                Ok(Err(e)) => {
                    let msg: SharedString = e.to_string().into();
                    let _ = this.update(cx, |t, cx| t.socketio_fail(generation, msg, cx));
                    return;
                }
                Err(e) => {
                    let msg: SharedString = e.to_string().into();
                    let _ = this.update(cx, |t, cx| t.socketio_fail(generation, msg, cx));
                    return;
                }
            };
            let SocketIoSession {
                outgoing,
                mut events,
            } = session;
            let attached = this
                .update(cx, |t, _| {
                    if t.socketio_state.generation != generation {
                        return false;
                    }
                    t.socketio_state.outgoing = Some(outgoing);
                    true
                })
                .unwrap_or(false);
            if !attached {
                return;
            }
            while let Some(ev) = events.recv().await {
                let keep = this
                    .update(cx, |t, cx| t.socketio_apply_event(generation, ev, cx))
                    .unwrap_or(false);
                if !keep {
                    return;
                }
            }
            let _ = this.update(cx, |t, cx| {
                if t.socketio_state.generation == generation && t.socketio_state.phase.is_active() {
                    t.socketio_state.outgoing = None;
                    t.socketio_state.started_at = None;
                    t.socketio_state.phase = SocketIoPhase::Disconnected(String::new());
                    bump_activity_pulse(cx);
                    cx.notify();
                }
            });
        }));
        cx.notify();
    }

    fn socketio_fail(&mut self, generation: u64, msg: SharedString, cx: &mut Context<Self>) {
        if self.socketio_state.generation != generation {
            return;
        }
        if let Some(ctx) = self.socketio_state.history_ctx.take() {
            let duration_ms = self
                .socketio_state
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
                Some(msg.to_string()),
                cx,
            );
        }
        self.socketio_state.outgoing = None;
        self.socketio_state.started_at = None;
        self.socketio_state.phase = SocketIoPhase::Failed(msg);
        bump_activity_pulse(cx);
        cx.notify();
    }

    fn socketio_apply_event(
        &mut self,
        generation: u64,
        ev: SocketIoEvent,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.socketio_state.generation != generation {
            return false;
        }
        match ev {
            SocketIoEvent::Connected {
                sid,
                namespace,
                transport,
            } => {
                if let Some(ctx) = self.socketio_state.history_ctx.take() {
                    let duration_ms = self
                        .socketio_state
                        .started_at
                        .map(|s| s.elapsed().as_millis() as u64)
                        .unwrap_or(0);
                    push_protocol_history(
                        ctx,
                        None,
                        Some("Connected".into()),
                        Some(format!("{namespace} ({transport})")),
                        duration_ms,
                        None,
                        None,
                        cx,
                    );
                }
                self.socketio_state.phase = SocketIoPhase::Connected {
                    sid,
                    namespace,
                    transport,
                };
                bump_activity_pulse(cx);
            }
            SocketIoEvent::Sent {
                namespace,
                event,
                args_json,
                ack_id,
                at_ms,
            } => {
                self.socketio_state.push(SocketIoItem {
                    dir: SocketIoDir::Sent,
                    namespace,
                    event,
                    args_json,
                    ack_id,
                    at_ms,
                });
            }
            SocketIoEvent::Received {
                namespace,
                event,
                args_json,
                ack_id,
                at_ms,
            } => {
                self.socketio_state.push(SocketIoItem {
                    dir: SocketIoDir::Received,
                    namespace,
                    event,
                    args_json,
                    ack_id,
                    at_ms,
                });
            }
            SocketIoEvent::Ack {
                id,
                args_json,
                at_ms,
            } => {
                self.socketio_state.push(SocketIoItem {
                    dir: SocketIoDir::Ack,
                    namespace: self.socketio_settings.namespace.clone(),
                    event: format!("ack#{id}"),
                    args_json,
                    ack_id: Some(id),
                    at_ms,
                });
            }
            SocketIoEvent::System { text, at_ms } => {
                self.socketio_state.push(SocketIoItem {
                    dir: SocketIoDir::System,
                    namespace: self.socketio_settings.namespace.clone(),
                    event: "system".to_string(),
                    args_json: text,
                    ack_id: None,
                    at_ms,
                });
            }
            SocketIoEvent::Disconnected { reason } => {
                self.socketio_state.history_ctx = None;
                self.socketio_state.outgoing = None;
                self.socketio_state.started_at = None;
                self.socketio_state.phase = SocketIoPhase::Disconnected(reason);
                bump_activity_pulse(cx);
            }
            SocketIoEvent::Error(e) => {
                if let Some(ctx) = self.socketio_state.history_ctx.take() {
                    let duration_ms = self
                        .socketio_state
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
                self.socketio_state.outgoing = None;
                self.socketio_state.started_at = None;
                self.socketio_state.phase = SocketIoPhase::Failed(e.into());
                bump_activity_pulse(cx);
            }
        }
        cx.notify();
        true
    }

    pub fn socketio_disconnect(&mut self, cx: &mut Context<Self>) {
        if let Some(tx) = self.socketio_state.outgoing.take() {
            let _ = tx.try_send(SocketIoCmd::Disconnect);
        }
        self.socketio_state.generation = self.socketio_state.generation.wrapping_add(1);
        self.socketio_state.task = None;
        self.socketio_state.started_at = None;
        self.socketio_state.history_ctx = None;
        self.socketio_state.phase = SocketIoPhase::Disconnected("Disconnected".into());
        bump_activity_pulse(cx);
        cx.notify();
    }

    pub fn socketio_emit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tx) = self.socketio_state.outgoing.clone() else {
            return;
        };
        let mut event = self
            .socketio_state
            .event_input
            .as_ref()
            .map(|i| i.read(cx).value().to_string())
            .unwrap_or_default();
        if event.trim().is_empty() {
            return;
        }
        let mut args_json = self
            .socketio_state
            .payload_editor
            .as_ref()
            .map(|e| e.read(cx).text().to_string())
            .unwrap_or_default();
        let chain = collections::chain(cx, self.saved_folder);
        let env_id = self.effective_environment(cx);
        let ctx = variables::variables(cx).context_for_env(&chain, env_id);
        let mut resolver = vars::Resolver::new(&ctx);
        resolver.resolve_in(&mut event);
        resolver.resolve_in(&mut args_json);

        let expect_ack = self.socketio_state.expect_ack;
        if tx
            .try_send(SocketIoCmd::Emit {
                event: event.trim().to_string(),
                args_json,
                expect_ack,
            })
            .is_ok()
        {
            if let Some(ed) = &self.socketio_state.payload_editor {
                ed.update(cx, |e, cx| e.set_value("", window, cx));
            }
            cx.notify();
        }
    }

    pub fn socketio_select(&mut self, ix: usize, cx: &mut Context<Self>) {
        if let Some(item) = self.socketio_state.items.get(ix) {
            self.socketio_state.selected = Some(ix);
            self.socketio_state.detail_open = true;
            self.socketio_state.detail_mode = if try_pretty_json(&item.args_json).is_some() {
                ViewMode::Formatted
            } else {
                ViewMode::Raw
            };
            self.socketio_state.detail_prepared = Some(prepare_result(
                &item.args_json,
                self.socketio_state.detail_mode,
                false,
            ));
            self.socketio_state.detail_synced = false;
            cx.notify();
        }
    }

    pub fn socketio_add_listener(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(inp) = self.socketio_state.listener_input.clone() else {
            return;
        };
        let name = inp.read(cx).value().trim().to_string();
        if name.is_empty() {
            return;
        }
        if !self
            .socketio_settings
            .listeners
            .iter()
            .any(|l| l.eq_ignore_ascii_case(&name))
        {
            self.socketio_settings.listeners.push(name);
            self.mark_dirty(cx);
        }
        inp.update(cx, |s, cx| s.set_value("", window, cx));
        cx.notify();
    }

    pub fn socketio_remove_listener(&mut self, ix: usize, cx: &mut Context<Self>) {
        if ix < self.socketio_settings.listeners.len() {
            self.socketio_settings.listeners.remove(ix);
            self.mark_dirty(cx);
            cx.notify();
        }
    }

    pub fn socketio_save_template(&mut self, cx: &mut Context<Self>) {
        let event = self
            .socketio_state
            .event_input
            .as_ref()
            .map(|i| i.read(cx).value().trim().to_string())
            .unwrap_or_default();
        let payload = self
            .socketio_state
            .payload_editor
            .as_ref()
            .map(|e| e.read(cx).text().to_string())
            .unwrap_or_default();
        if event.is_empty() {
            return;
        }
        self.socketio_settings.templates.push(SocketIoTemplate {
            name: event.clone(),
            event,
            payload,
            ack: self.socketio_state.expect_ack,
        });
        self.mark_dirty(cx);
        cx.notify();
    }

    pub fn socketio_apply_template(
        &mut self,
        ix: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(t) = self.socketio_settings.templates.get(ix).cloned() else {
            return;
        };
        if let Some(inp) = &self.socketio_state.event_input {
            inp.update(cx, |s, cx| s.set_value(t.event, window, cx));
        }
        if let Some(ed) = &self.socketio_state.payload_editor {
            ed.update(cx, |e, cx| e.set_value(t.payload, window, cx));
        }
        self.socketio_state.expect_ack = t.ack;
        cx.notify();
    }

    pub fn socketio_delete_template(&mut self, ix: usize, cx: &mut Context<Self>) {
        if ix < self.socketio_settings.templates.len() {
            self.socketio_settings.templates.remove(ix);
            self.mark_dirty(cx);
            cx.notify();
        }
    }

    pub fn socketio_set_version(&mut self, v: SocketIoVersion, cx: &mut Context<Self>) {
        if self.socketio_settings.version != v {
            self.socketio_settings.version = v;
            self.mark_dirty(cx);
            cx.notify();
        }
    }

    pub fn socketio_set_transport(&mut self, t: SocketIoTransport, cx: &mut Context<Self>) {
        if self.socketio_settings.transport != t {
            self.socketio_settings.transport = t;
            self.mark_dirty(cx);
            cx.notify();
        }
    }

    pub fn socketio_reset(&mut self, cx: &mut Context<Self>) {
        if self.socketio_state.phase.is_active() {
            self.socketio_disconnect(cx);
        }
        self.socketio_state.reset();
        cx.notify();
    }
}
