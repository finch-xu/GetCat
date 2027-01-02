//! MQTT 3.1.1 & 5.0 session state and Tokio task lifecycle for MQTT request tabs.

use std::cell::Cell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use getcat_core::model::{MqttQos, MqttSubscription, MqttTemplate, MqttVersion, RequestKind};
use getcat_core::mqtt::{self, MqttCmd, MqttDir, MqttEvent, MqttMessage, MqttSession};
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
pub enum MqttPhase {
    #[default]
    Idle,
    Connecting,
    Connected {
        session_present: bool,
    },
    Disconnected(String),
    Failed(SharedString),
}

impl MqttPhase {
    pub fn is_active(&self) -> bool {
        matches!(self, MqttPhase::Connecting | MqttPhase::Connected { .. })
    }
}

#[derive(Default)]
pub struct MqttState {
    pub phase: MqttPhase,
    pub messages: Vec<MqttMessage<bytes::Bytes>>,
    pub(super) buffered_bytes: super::buffer::BufferBudget,
    pub selected: Option<usize>,
    pub sub_qos: MqttQos,
    pub pub_qos: MqttQos,
    pub pub_retain: bool,
    pub started_at: Option<Instant>,
    pub sidebar_scroll: ScrollHandle,
    pub timeline_scroll: ScrollHandle,
    pub client_id_input: Option<Entity<InputState>>,
    pub username_input: Option<Entity<InputState>>,
    pub password_input: Option<Entity<InputState>>,
    pub will_topic_input: Option<Entity<InputState>>,
    pub will_payload_input: Option<Entity<InputState>>,
    pub sub_topic_input: Option<Entity<InputState>>,
    pub filter_input: Option<Entity<InputState>>,
    pub pub_topic_input: Option<Entity<InputState>>,
    pub pub_payload_editor: Option<Entity<EditorState>>,
    pub detail_viewer: Option<ResultViewerState>,
    pub detail_prepared: Option<PreparedResult>,
    pub detail_mode: ViewMode,
    pub detail_synced: bool,
    pub detail_open: bool,
    pub composer_collapsed: bool,
    pub timeline_height: Rc<Cell<f32>>,
    subs: Vec<Subscription>,
    outgoing: Option<mpsc::Sender<MqttCmd>>,
    task: Option<Task<()>>,
    history_ctx: Option<HistoryContext>,
    generation: u64,
}

impl<B: AsRef<[u8]>> super::buffer::HistoryItem for MqttMessage<B> {
    fn retained_bytes(&self) -> usize {
        self.topic.len() + self.payload.as_ref().len() + 64
    }
}

impl MqttState {
    pub(crate) fn omitted(&self) -> usize {
        self.buffered_bytes.omitted
    }

    pub(crate) fn clear_messages(&mut self) {
        self.messages.clear();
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
        self.phase = MqttPhase::Idle;
        self.clear_messages();
        self.started_at = None;
        self.history_ctx = None;
    }

    pub fn can_publish(&self) -> bool {
        self.outgoing.is_some() && matches!(self.phase, MqttPhase::Connected { .. })
    }

    fn push(&mut self, msg: MqttMessage) {
        self.push_with_budget(msg, MAX_BUFFER_BYTES);
    }

    pub(crate) fn push_with_budget(&mut self, msg: MqttMessage, max_bytes: usize) {
        if let Some(cut) = self
            .buffered_bytes
            .admit(&self.messages, &msg, MAX_MESSAGES, max_bytes)
        {
            self.messages.drain(..cut);
            self.messages.push(MqttMessage {
                payload: super::buffer::history_bytes(msg.payload),
                dir: msg.dir,
                topic: msg.topic,
                qos: msg.qos,
                retain: msg.retain,
                at_ms: msg.at_ms,
            });
            self.selected = self.selected.and_then(|ix| ix.checked_sub(cut));
        }
    }

    pub fn visible_indices(&self, needle: &str) -> Vec<usize> {
        let q = needle.trim().to_ascii_lowercase();
        if q.is_empty() {
            return (0..self.messages.len()).collect();
        }
        self.messages
            .iter()
            .enumerate()
            .filter(|(_, m)| {
                m.topic.to_ascii_lowercase().contains(&q)
                    || String::from_utf8_lossy(&m.payload)
                        .to_ascii_lowercase()
                        .contains(&q)
            })
            .map(|(ix, _)| ix)
            .collect()
    }
}

impl RequestTab {
    pub fn is_mqtt(&self) -> bool {
        self.kind == RequestKind::Mqtt
    }

    pub fn ensure_mqtt_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.mqtt_state.client_id_input.is_none() {
            let initial = self.mqtt_settings.client_id.clone();
            let inp = cx.new(|cx| {
                let mut s = InputState::new(window, cx).placeholder("getcat-client");
                s.set_value(initial, window, cx);
                s
            });
            let sub = cx.subscribe_in(&inp, window, |this, inp, ev: &InputEvent, _, cx| {
                if matches!(ev, InputEvent::Change) {
                    this.mqtt_settings.client_id = inp.read(cx).value().to_string();
                    this.mark_dirty(cx);
                }
            });
            self.mqtt_state.subs.push(sub);
            self.mqtt_state.client_id_input = Some(inp);
        }
        if self.mqtt_state.username_input.is_none() {
            let initial = self.mqtt_settings.username.clone();
            let inp = cx.new(|cx| {
                let mut s = InputState::new(window, cx).placeholder(tr!("mqtt.username"));
                s.set_value(initial, window, cx);
                s
            });
            let sub = cx.subscribe_in(&inp, window, |this, inp, ev: &InputEvent, _, cx| {
                if matches!(ev, InputEvent::Change) {
                    this.mqtt_settings.username = inp.read(cx).value().to_string();
                    this.mark_dirty(cx);
                }
            });
            self.mqtt_state.subs.push(sub);
            self.mqtt_state.username_input = Some(inp);
        }
        if self.mqtt_state.password_input.is_none() {
            let initial = self.mqtt_settings.password.clone();
            let inp = cx.new(|cx| {
                let mut s = InputState::new(window, cx)
                    .masked(true)
                    .placeholder(tr!("mqtt.password"));
                s.set_value(initial, window, cx);
                s
            });
            let sub = cx.subscribe_in(&inp, window, |this, inp, ev: &InputEvent, _, cx| {
                if matches!(ev, InputEvent::Change) {
                    this.mqtt_settings.password = inp.read(cx).value().to_string();
                    this.mark_dirty(cx);
                }
            });
            self.mqtt_state.subs.push(sub);
            self.mqtt_state.password_input = Some(inp);
        }
        if self.mqtt_state.will_topic_input.is_none() {
            let initial = self.mqtt_settings.will_topic.clone();
            let inp = cx.new(|cx| {
                let mut s = InputState::new(window, cx).placeholder(tr!("mqtt.will_topic"));
                s.set_value(initial, window, cx);
                s
            });
            let sub = cx.subscribe_in(&inp, window, |this, inp, ev: &InputEvent, _, cx| {
                if matches!(ev, InputEvent::Change) {
                    this.mqtt_settings.will_topic = inp.read(cx).value().to_string();
                    this.mark_dirty(cx);
                }
            });
            self.mqtt_state.subs.push(sub);
            self.mqtt_state.will_topic_input = Some(inp);
        }
        if self.mqtt_state.will_payload_input.is_none() {
            let initial = self.mqtt_settings.will_payload.clone();
            let inp = cx.new(|cx| {
                let mut s = InputState::new(window, cx).placeholder(tr!("mqtt.will_payload"));
                s.set_value(initial, window, cx);
                s
            });
            let sub = cx.subscribe_in(&inp, window, |this, inp, ev: &InputEvent, _, cx| {
                if matches!(ev, InputEvent::Change) {
                    this.mqtt_settings.will_payload = inp.read(cx).value().to_string();
                    this.mark_dirty(cx);
                }
            });
            self.mqtt_state.subs.push(sub);
            self.mqtt_state.will_payload_input = Some(inp);
        }
        if self.mqtt_state.sub_topic_input.is_none() {
            let inp = cx.new(|cx| InputState::new(window, cx).placeholder("sensors/#"));
            self.mqtt_state.sub_topic_input = Some(inp);
        }
        if self.mqtt_state.filter_input.is_none() {
            let inp = cx
                .new(|cx| InputState::new(window, cx).placeholder(tr!("mqtt.filter_placeholder")));
            let sub = cx.observe(&inp, |_, _, cx| cx.notify());
            self.mqtt_state.subs.push(sub);
            self.mqtt_state.filter_input = Some(inp);
        }
        if self.mqtt_state.pub_topic_input.is_none() {
            let inp = cx.new(|cx| {
                let mut s = InputState::new(window, cx).placeholder(tr!("mqtt.topic_placeholder"));
                s.set_value("test/topic", window, cx);
                s
            });
            self.mqtt_state.pub_topic_input = Some(inp);
        }
        if self.mqtt_state.pub_payload_editor.is_none() {
            let ed = cx.new(|cx| {
                EditorState::new(window, cx)
                    .language("json")
                    .soft_wrap(self.applied_wrap.0)
            });
            self.mqtt_state.pub_payload_editor = Some(ed);
        }
    }

    pub(super) fn sync_mqtt_placeholders(&self, window: &mut Window, cx: &mut gpui_kit::App) {
        for (input, key) in [
            (&self.mqtt_state.username_input, "mqtt.username"),
            (&self.mqtt_state.password_input, "mqtt.password"),
            (&self.mqtt_state.will_topic_input, "mqtt.will_topic"),
            (&self.mqtt_state.will_payload_input, "mqtt.will_payload"),
            (&self.mqtt_state.filter_input, "mqtt.filter_placeholder"),
            (&self.mqtt_state.pub_topic_input, "mqtt.topic_placeholder"),
        ] {
            if let Some(inp) = input {
                inp.update(cx, |s, cx| s.set_placeholder(tr!(key), window, cx));
            }
        }
    }

    pub fn sync_mqtt_inputs_from_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(i) = &self.mqtt_state.client_id_input {
            i.update(cx, |s, cx| {
                s.set_value(self.mqtt_settings.client_id.clone(), window, cx)
            });
        }
        if let Some(i) = &self.mqtt_state.username_input {
            i.update(cx, |s, cx| {
                s.set_value(self.mqtt_settings.username.clone(), window, cx)
            });
        }
        if let Some(i) = &self.mqtt_state.password_input {
            i.update(cx, |s, cx| {
                s.set_value(self.mqtt_settings.password.clone(), window, cx)
            });
        }
        if let Some(i) = &self.mqtt_state.will_topic_input {
            i.update(cx, |s, cx| {
                s.set_value(self.mqtt_settings.will_topic.clone(), window, cx)
            });
        }
        if let Some(i) = &self.mqtt_state.will_payload_input {
            i.update(cx, |s, cx| {
                s.set_value(self.mqtt_settings.will_payload.clone(), window, cx)
            });
        }
    }

    pub fn mqtt_toggle(&mut self, cx: &mut Context<Self>) {
        if self.mqtt_state.phase.is_active() {
            self.mqtt_disconnect(cx);
        } else {
            self.mqtt_connect(cx);
        }
    }

    pub fn mqtt_connect(&mut self, cx: &mut Context<Self>) {
        if self.mqtt_state.phase.is_active() {
            return;
        }
        let history_ctx = self.snapshot_history_context(cx);
        let (resolved, _) = self.resolve_effective_draft(self.draft(cx), cx);
        let req_settings = crate::state::workspaces::effective_request_settings(cx);
        let timeout = match req_settings.timeout_secs {
            0 => DEFAULT_TIMEOUT,
            s => Duration::from_secs(s),
        };
        let req = mqtt::request_from_draft_with_settings(&resolved, &req_settings, timeout);

        self.mqtt_state.generation = self.mqtt_state.generation.wrapping_add(1);
        let generation = self.mqtt_state.generation;
        self.mqtt_state.clear_messages();
        self.mqtt_state.phase = MqttPhase::Connecting;
        self.mqtt_state.started_at = Some(Instant::now());
        self.mqtt_state.history_ctx = Some(history_ctx);
        bump_activity_pulse(cx);

        let connect = Tokio::spawn(cx, mqtt::connect(req));
        self.mqtt_state.task = Some(cx.spawn(async move |this, cx| {
            let session = match connect.await {
                Ok(Ok(s)) => s,
                Ok(Err(e)) => {
                    let msg: SharedString = e.to_string().into();
                    let _ = this.update(cx, |t, cx| t.mqtt_fail(generation, msg, cx));
                    return;
                }
                Err(e) => {
                    let msg: SharedString = e.to_string().into();
                    let _ = this.update(cx, |t, cx| t.mqtt_fail(generation, msg, cx));
                    return;
                }
            };
            let MqttSession {
                outgoing,
                mut events,
            } = session;
            let attached = this
                .update(cx, |t, _| {
                    if t.mqtt_state.generation != generation {
                        return false;
                    }
                    t.mqtt_state.outgoing = Some(outgoing);
                    true
                })
                .unwrap_or(false);
            if !attached {
                return;
            }
            while let Some(ev) = events.recv().await {
                let keep = this
                    .update(cx, |t, cx| t.mqtt_apply_event(generation, ev, cx))
                    .unwrap_or(false);
                if !keep {
                    return;
                }
            }
            let _ = this.update(cx, |t, cx| {
                if t.mqtt_state.generation == generation && t.mqtt_state.phase.is_active() {
                    t.mqtt_state.outgoing = None;
                    t.mqtt_state.started_at = None;
                    t.mqtt_state.phase = MqttPhase::Disconnected(String::new());
                    bump_activity_pulse(cx);
                    cx.notify();
                }
            });
        }));
        cx.notify();
    }

    fn mqtt_fail(&mut self, generation: u64, msg: SharedString, cx: &mut Context<Self>) {
        if self.mqtt_state.generation != generation {
            return;
        }
        if let Some(ctx) = self.mqtt_state.history_ctx.take() {
            let duration_ms = self
                .mqtt_state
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
        self.mqtt_state.outgoing = None;
        self.mqtt_state.started_at = None;
        self.mqtt_state.phase = MqttPhase::Failed(msg);
        bump_activity_pulse(cx);
        cx.notify();
    }

    fn mqtt_apply_event(&mut self, generation: u64, ev: MqttEvent, cx: &mut Context<Self>) -> bool {
        if self.mqtt_state.generation != generation {
            return false;
        }
        match ev {
            MqttEvent::Connected { session_present } => {
                if let Some(ctx) = self.mqtt_state.history_ctx.take() {
                    let duration_ms = self
                        .mqtt_state
                        .started_at
                        .map(|s| s.elapsed().as_millis() as u64)
                        .unwrap_or(0);
                    let detail = (!self.mqtt_settings.client_id.trim().is_empty())
                        .then(|| self.mqtt_settings.client_id.clone());
                    push_protocol_history(
                        ctx,
                        None,
                        Some("Connected".into()),
                        detail,
                        duration_ms,
                        None,
                        None,
                        cx,
                    );
                }
                self.mqtt_state.phase = MqttPhase::Connected { session_present };
                bump_activity_pulse(cx);
            }
            MqttEvent::Subscribed { .. } | MqttEvent::Unsubscribed { .. } => {}
            MqttEvent::Message(msg) => {
                self.mqtt_state.push(msg);
            }
            MqttEvent::Disconnected { reason } => {
                self.mqtt_state.history_ctx = None;
                self.mqtt_state.outgoing = None;
                self.mqtt_state.started_at = None;
                self.mqtt_state.phase = MqttPhase::Disconnected(reason);
                bump_activity_pulse(cx);
            }
            MqttEvent::Error(e) => {
                if let Some(ctx) = self.mqtt_state.history_ctx.take() {
                    let duration_ms = self
                        .mqtt_state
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
                self.mqtt_state.outgoing = None;
                self.mqtt_state.started_at = None;
                self.mqtt_state.phase = MqttPhase::Failed(e.into());
                bump_activity_pulse(cx);
            }
        }
        cx.notify();
        true
    }

    pub fn mqtt_disconnect(&mut self, cx: &mut Context<Self>) {
        if let Some(tx) = self.mqtt_state.outgoing.take() {
            let _ = tx.try_send(MqttCmd::Disconnect);
        }
        self.mqtt_state.generation = self.mqtt_state.generation.wrapping_add(1);
        self.mqtt_state.task = None;
        self.mqtt_state.started_at = None;
        self.mqtt_state.history_ctx = None;
        self.mqtt_state.phase = MqttPhase::Disconnected("Disconnected".into());
        bump_activity_pulse(cx);
        cx.notify();
    }

    pub fn mqtt_add_subscription(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(inp) = &self.mqtt_state.sub_topic_input else {
            return;
        };
        let topic = inp.read(cx).value().trim().to_string();
        if topic.is_empty() {
            return;
        }
        let qos = self.mqtt_state.sub_qos;
        if let Some(existing) = self
            .mqtt_settings
            .subscriptions
            .iter_mut()
            .find(|s| s.topic == topic)
        {
            existing.qos = qos;
            existing.enabled = true;
        } else {
            self.mqtt_settings.subscriptions.push(MqttSubscription {
                topic: topic.clone(),
                qos,
                enabled: true,
            });
        }
        if let Some(tx) = &self.mqtt_state.outgoing {
            let _ = tx.try_send(MqttCmd::Subscribe { topic, qos });
        }
        inp.update(cx, |s, cx| s.set_value("", window, cx));
        self.mark_dirty(cx);
        cx.notify();
    }

    pub fn mqtt_remove_subscription(&mut self, ix: usize, cx: &mut Context<Self>) {
        if ix < self.mqtt_settings.subscriptions.len() {
            let removed = self.mqtt_settings.subscriptions.remove(ix);
            if let Some(tx) = &self.mqtt_state.outgoing {
                let _ = tx.try_send(MqttCmd::Unsubscribe {
                    topic: removed.topic,
                });
            }
            self.mark_dirty(cx);
            cx.notify();
        }
    }

    pub fn mqtt_publish(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tx) = self.mqtt_state.outgoing.clone() else {
            return;
        };
        let mut topic = self
            .mqtt_state
            .pub_topic_input
            .as_ref()
            .map(|i| i.read(cx).value().to_string())
            .unwrap_or_default();
        if topic.trim().is_empty() {
            return;
        }
        let mut payload = self
            .mqtt_state
            .pub_payload_editor
            .as_ref()
            .map(|e| e.read(cx).text().to_string())
            .unwrap_or_default();
        let chain = collections::chain(cx, self.saved_folder);
        let env_id = self.effective_environment(cx);
        let ctx = variables::variables(cx).context_for_env(&chain, env_id);
        let mut resolver = vars::Resolver::new(&ctx);
        resolver.resolve_in(&mut topic);
        resolver.resolve_in(&mut payload);

        if tx
            .try_send(MqttCmd::Publish {
                topic: topic.trim().to_string(),
                payload: payload.into_bytes(),
                qos: self.mqtt_state.pub_qos,
                retain: self.mqtt_state.pub_retain,
            })
            .is_ok()
        {
            if let Some(ed) = &self.mqtt_state.pub_payload_editor {
                ed.update(cx, |e, cx| e.set_value("", window, cx));
            }
            cx.notify();
        }
    }

    pub fn mqtt_select(&mut self, ix: usize, cx: &mut Context<Self>) {
        if let Some(msg) = self.mqtt_state.messages.get(ix) {
            self.mqtt_state.selected = Some(ix);
            self.mqtt_state.detail_open = true;
            let raw = String::from_utf8_lossy(&msg.payload).into_owned();
            let is_json = try_pretty_json(&raw).is_some();
            self.mqtt_state.detail_mode = if is_json {
                ViewMode::Formatted
            } else {
                ViewMode::Raw
            };
            self.mqtt_state.detail_prepared =
                Some(prepare_result(&raw, self.mqtt_state.detail_mode, false));
            self.mqtt_state.detail_synced = false;
            cx.notify();
        }
    }

    pub fn mqtt_save_template(&mut self, cx: &mut Context<Self>) {
        let topic = self
            .mqtt_state
            .pub_topic_input
            .as_ref()
            .map(|i| i.read(cx).value().trim().to_string())
            .unwrap_or_default();
        let payload = self
            .mqtt_state
            .pub_payload_editor
            .as_ref()
            .map(|e| e.read(cx).text().to_string())
            .unwrap_or_default();
        if topic.is_empty() {
            return;
        }
        self.mqtt_settings.templates.push(MqttTemplate {
            name: topic.clone(),
            topic,
            qos: self.mqtt_state.pub_qos,
            retain: self.mqtt_state.pub_retain,
            payload,
        });
        self.mark_dirty(cx);
        cx.notify();
    }

    pub fn mqtt_apply_template(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(t) = self.mqtt_settings.templates.get(ix).cloned() else {
            return;
        };
        if let Some(inp) = &self.mqtt_state.pub_topic_input {
            inp.update(cx, |s, cx| s.set_value(t.topic, window, cx));
        }
        if let Some(ed) = &self.mqtt_state.pub_payload_editor {
            ed.update(cx, |e, cx| e.set_value(t.payload, window, cx));
        }
        self.mqtt_state.pub_qos = t.qos;
        self.mqtt_state.pub_retain = t.retain;
        cx.notify();
    }

    pub fn mqtt_delete_template(&mut self, ix: usize, cx: &mut Context<Self>) {
        if ix < self.mqtt_settings.templates.len() {
            self.mqtt_settings.templates.remove(ix);
            self.mark_dirty(cx);
            cx.notify();
        }
    }

    pub fn mqtt_set_version(&mut self, v: MqttVersion, cx: &mut Context<Self>) {
        if self.mqtt_settings.version != v {
            self.mqtt_settings.version = v;
            self.mark_dirty(cx);
            cx.notify();
        }
    }

    pub fn mqtt_reset(&mut self, cx: &mut Context<Self>) {
        if self.mqtt_state.phase.is_active() {
            self.mqtt_disconnect(cx);
        }
        self.mqtt_state.reset();
        cx.notify();
    }

    pub fn mqtt_stats(&self) -> (usize, usize) {
        let mut published = 0usize;
        let mut received = 0usize;
        for m in &self.mqtt_state.messages {
            match m.dir {
                MqttDir::Published => published += 1,
                MqttDir::Received => received += 1,
            }
        }
        (published, received)
    }
}
