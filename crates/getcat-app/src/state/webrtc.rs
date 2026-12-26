//! Session state and Tokio task lifecycle for WebRTC tabs.

use std::time::{Duration, Instant};

use getcat_core::model::{IceServerEntry, RequestKind, WebRtcManualRole, WebRtcMode};
use getcat_core::stun::GatheredCandidate;
use getcat_core::webrtc::{
    SdpSummary, WebRtcEvent, WebRtcSessionConfig, WebRtcSessionHandle, WebRtcStatsSnapshot, connect,
};
use gpui_kit::component::input::{EditorState, InputEvent, InputState};
use gpui_kit::{
    AppContext as _, Context, Entity, ScrollHandle, SharedString, Subscription, Task, Window,
};
use gpui_tokio::Tokio;

use crate::i18n::tr;
use crate::state::request_tab::{
    HistoryContext, RequestTab, bump_activity_pulse, push_protocol_history,
};
use crate::state::settings;

const MAX_MESSAGES: usize = 1000;
const MAX_MESSAGE_BYTES: usize = 32 * 1024 * 1024;
const MAX_LOGS: usize = 1000;
const MAX_LOG_BYTES: usize = 4 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum WebRtcPhase {
    #[default]
    Idle,
    Gathering,
    Signaling,
    WaitingRemoteSdp,
    Connecting,
    Connected,
    Disconnected(Option<String>),
    Failed(SharedString),
}

impl WebRtcPhase {
    pub fn is_active(&self) -> bool {
        matches!(
            self,
            WebRtcPhase::Gathering
                | WebRtcPhase::Signaling
                | WebRtcPhase::WaitingRemoteSdp
                | WebRtcPhase::Connecting
                | WebRtcPhase::Connected
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WebRtcSubTab {
    #[default]
    DataChannel,
    SdpIce,
    Stats,
    Events,
}

impl WebRtcSubTab {
    pub const ALL: [WebRtcSubTab; 4] = [
        WebRtcSubTab::DataChannel,
        WebRtcSubTab::SdpIce,
        WebRtcSubTab::Stats,
        WebRtcSubTab::Events,
    ];

    pub fn index(self) -> usize {
        Self::ALL.iter().position(|t| *t == self).unwrap_or(0)
    }

    pub fn from_index(ix: usize) -> Self {
        Self::ALL
            .get(ix)
            .copied()
            .unwrap_or(WebRtcSubTab::DataChannel)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DataDir {
    Sent,
    Received,
}

#[derive(Debug, Clone)]
pub struct WebRtcDataMessage {
    pub dir: DataDir,
    pub channel_label: String,
    pub binary: bool,
    pub payload: Vec<u8>,
}

#[derive(Debug, Clone)]
pub struct WebRtcOpenChannel {
    pub id: u64,
    pub label: String,
}

#[derive(Debug, Clone)]
pub struct WebRtcLogEntry {
    pub level: String,
    pub message: String,
}

#[derive(Default)]
pub struct WebRtcSession {
    pub phase: WebRtcPhase,
    pub sub_tab: WebRtcSubTab,
    pub started_at: Option<Instant>,
    pub ice_state: Option<String>,
    pub dtls_fingerprint: Option<String>,
    pub resource_url: Option<String>,
    pub local_sdp: String,
    pub local_sdp_kind: Option<String>,
    pub local_sdp_summary: Option<SdpSummary>,
    pub remote_sdp_summary: Option<SdpSummary>,
    pub candidates: Vec<GatheredCandidate>,
    pub media_tracks: Vec<(String, String, String)>,
    pub channels: Vec<WebRtcOpenChannel>,
    pub selected_channel: Option<u64>,
    pub messages: Vec<WebRtcDataMessage>,
    message_bytes: usize,
    pub logs: Vec<WebRtcLogEntry>,
    log_bytes: usize,
    pub stats: WebRtcStatsSnapshot,
    pub send_binary: bool,
    pub sidebar_scroll: ScrollHandle,
    pub detail_scroll: ScrollHandle,
    pub messages_scroll: ScrollHandle,
    pub bearer_input: Option<Entity<InputState>>,
    pub channel_label_input: Option<Entity<InputState>>,
    pub ice_server_input: Option<Entity<InputState>>,
    pub remote_sdp_editor: Option<Entity<EditorState>>,
    pub remote_candidate_input: Option<Entity<InputState>>,
    pub message_editor: Option<Entity<EditorState>>,
    subs: Vec<Subscription>,
    handle: Option<WebRtcSessionHandle>,
    task: Option<Task<()>>,
    history_ctx: Option<HistoryContext>,
    pub generation: u64,
}

impl WebRtcSession {
    pub fn reset(&mut self) {
        if let Some(h) = self.handle.take() {
            h.disconnect();
        }
        self.task = None;
        self.phase = WebRtcPhase::Idle;
        self.started_at = None;
        self.ice_state = None;
        self.dtls_fingerprint = None;
        self.resource_url = None;
        self.local_sdp.clear();
        self.local_sdp_kind = None;
        self.local_sdp_summary = None;
        self.remote_sdp_summary = None;
        self.candidates.clear();
        self.media_tracks.clear();
        self.channels.clear();
        self.selected_channel = None;
        self.messages.clear();
        self.message_bytes = 0;
        self.logs.clear();
        self.log_bytes = 0;
        self.stats = WebRtcStatsSnapshot::default();
        self.history_ctx = None;
        self.generation = self.generation.wrapping_add(1);
    }

    pub fn push_message(&mut self, msg: WebRtcDataMessage) {
        self.push_message_with_budget(msg, MAX_MESSAGE_BYTES);
    }

    pub(crate) fn push_message_with_budget(&mut self, msg: WebRtcDataMessage, max_bytes: usize) {
        let entry_bytes = msg.channel_label.len() + msg.payload.len() + 32;
        self.message_bytes = self.message_bytes.saturating_add(entry_bytes);
        self.messages.push(msg);
        let mut cut = if self.messages.len() > MAX_MESSAGES {
            MAX_MESSAGES / 10
        } else {
            0
        };
        let mut remaining_bytes = self.message_bytes;
        if cut > 0 {
            for m in &self.messages[..cut] {
                remaining_bytes =
                    remaining_bytes.saturating_sub(m.channel_label.len() + m.payload.len() + 32);
            }
        }
        while remaining_bytes > max_bytes && self.messages.len().saturating_sub(cut) > 1 {
            let m = &self.messages[cut];
            remaining_bytes =
                remaining_bytes.saturating_sub(m.channel_label.len() + m.payload.len() + 32);
            cut += 1;
        }
        if cut > 0 {
            for evicted in self.messages.drain(..cut) {
                self.message_bytes = self
                    .message_bytes
                    .saturating_sub(evicted.channel_label.len() + evicted.payload.len() + 32);
            }
        }
    }

    pub fn push_log(&mut self, level: impl Into<String>, message: impl Into<String>) {
        let entry = WebRtcLogEntry {
            level: level.into(),
            message: message.into(),
        };
        let entry_bytes = entry.level.len() + entry.message.len() + 32;
        self.log_bytes = self.log_bytes.saturating_add(entry_bytes);
        self.logs.push(entry);
        let mut cut = if self.logs.len() > MAX_LOGS {
            MAX_LOGS / 10
        } else {
            0
        };
        let mut remaining_bytes = self.log_bytes;
        if cut > 0 {
            for l in &self.logs[..cut] {
                remaining_bytes =
                    remaining_bytes.saturating_sub(l.level.len() + l.message.len() + 32);
            }
        }
        while remaining_bytes > MAX_LOG_BYTES && self.logs.len().saturating_sub(cut) > 1 {
            let l = &self.logs[cut];
            remaining_bytes = remaining_bytes.saturating_sub(l.level.len() + l.message.len() + 32);
            cut += 1;
        }
        if cut > 0 {
            for evicted in self.logs.drain(..cut) {
                self.log_bytes = self
                    .log_bytes
                    .saturating_sub(evicted.level.len() + evicted.message.len() + 32);
            }
        }
    }

    pub fn can_send(&self) -> bool {
        self.handle.is_some()
            && matches!(self.phase, WebRtcPhase::Connected)
            && !self.channels.is_empty()
    }
}

impl RequestTab {
    pub fn is_webrtc(&self) -> bool {
        self.kind == RequestKind::WebRtc
    }

    pub fn ensure_webrtc_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.webrtc_state.bearer_input.is_none() {
            let initial = self.webrtc_settings.bearer_token.clone();
            let inp = cx.new(|cx| {
                let mut s =
                    InputState::new(window, cx).placeholder(tr!("webrtc.bearer_placeholder"));
                s.set_value(initial, window, cx);
                s
            });
            let sub = cx.subscribe_in(&inp, window, |this, inp, ev: &InputEvent, _, cx| {
                if matches!(ev, InputEvent::Change) {
                    this.webrtc_settings.bearer_token = inp.read(cx).value().to_string();
                    this.mark_dirty(cx);
                }
            });
            self.webrtc_state.subs.push(sub);
            self.webrtc_state.bearer_input = Some(inp);
        }

        if self.webrtc_state.channel_label_input.is_none() {
            let initial = self.webrtc_settings.data_channel_label.clone();
            let inp = cx.new(|cx| {
                let mut s = InputState::new(window, cx).placeholder("getcat");
                s.set_value(initial, window, cx);
                s
            });
            let sub = cx.subscribe_in(&inp, window, |this, inp, ev: &InputEvent, _, cx| {
                if matches!(ev, InputEvent::Change) {
                    this.webrtc_settings.data_channel_label = inp.read(cx).value().to_string();
                    this.mark_dirty(cx);
                }
            });
            self.webrtc_state.subs.push(sub);
            self.webrtc_state.channel_label_input = Some(inp);
        }

        if self.webrtc_state.ice_server_input.is_none() {
            let inp = cx.new(|cx| {
                InputState::new(window, cx).placeholder(tr!("webrtc.ice_server_placeholder"))
            });
            let sub = cx.subscribe_in(&inp, window, |this, _, ev: &InputEvent, window, cx| {
                if matches!(ev, InputEvent::PressEnter { .. }) {
                    this.webrtc_add_ice_server(window, cx);
                }
            });
            self.webrtc_state.subs.push(sub);
            self.webrtc_state.ice_server_input = Some(inp);
        }

        if self.webrtc_state.remote_sdp_editor.is_none() {
            let initial = self.webrtc_settings.remote_sdp.clone();
            let ed = cx.new(|cx| {
                let mut s =
                    EditorState::new(window, cx).placeholder(tr!("webrtc.remote_sdp_placeholder"));
                s.set_value(initial, window, cx);
                s
            });
            let sub = cx.subscribe_in(&ed, window, |this, ed, ev: &InputEvent, _, cx| {
                if matches!(ev, InputEvent::Change) {
                    this.webrtc_settings.remote_sdp = ed.read(cx).text().to_string();
                    this.mark_dirty(cx);
                }
            });
            self.webrtc_state.subs.push(sub);
            self.webrtc_state.remote_sdp_editor = Some(ed);
        }

        if self.webrtc_state.remote_candidate_input.is_none() {
            let inp = cx.new(|cx| {
                InputState::new(window, cx).placeholder(tr!("webrtc.remote_cand_placeholder"))
            });
            let sub = cx.subscribe_in(&inp, window, |this, _, ev: &InputEvent, window, cx| {
                if matches!(ev, InputEvent::PressEnter { .. }) {
                    this.webrtc_add_remote_candidate(window, cx);
                }
            });
            self.webrtc_state.subs.push(sub);
            self.webrtc_state.remote_candidate_input = Some(inp);
        }

        if self.webrtc_state.message_editor.is_none() {
            let ed = cx.new(|cx| {
                EditorState::new(window, cx).placeholder(tr!("webrtc.message_placeholder"))
            });
            self.webrtc_state.message_editor = Some(ed);
        }
    }

    pub fn sync_webrtc_inputs_from_settings(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(i) = &self.webrtc_state.bearer_input {
            i.update(cx, |s, cx| {
                s.set_value(self.webrtc_settings.bearer_token.clone(), window, cx)
            });
        }
        if let Some(i) = &self.webrtc_state.channel_label_input {
            i.update(cx, |s, cx| {
                s.set_value(self.webrtc_settings.data_channel_label.clone(), window, cx)
            });
        }
        if let Some(ed) = &self.webrtc_state.remote_sdp_editor {
            ed.update(cx, |s, cx| {
                s.set_value(self.webrtc_settings.remote_sdp.clone(), window, cx)
            });
        }
    }

    pub fn sync_webrtc_placeholders(&self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(i) = &self.webrtc_state.bearer_input {
            i.update(cx, |s, cx| {
                s.set_placeholder(tr!("webrtc.bearer_placeholder"), window, cx)
            });
        }
        if let Some(i) = &self.webrtc_state.ice_server_input {
            i.update(cx, |s, cx| {
                s.set_placeholder(tr!("webrtc.ice_server_placeholder"), window, cx)
            });
        }
        if let Some(ed) = &self.webrtc_state.remote_sdp_editor {
            ed.update(cx, |s, cx| {
                s.set_placeholder(tr!("webrtc.remote_sdp_placeholder"), window, cx)
            });
        }
        if let Some(i) = &self.webrtc_state.remote_candidate_input {
            i.update(cx, |s, cx| {
                s.set_placeholder(tr!("webrtc.remote_cand_placeholder"), window, cx)
            });
        }
        if let Some(ed) = &self.webrtc_state.message_editor {
            ed.update(cx, |s, cx| {
                s.set_placeholder(tr!("webrtc.message_placeholder"), window, cx)
            });
        }
    }

    pub fn set_webrtc_mode(&mut self, mode: WebRtcMode, cx: &mut Context<Self>) {
        if self.webrtc_settings.mode != mode {
            self.webrtc_settings.mode = mode;
            self.mark_dirty(cx);
        }
    }

    pub fn set_webrtc_manual_role(&mut self, role: WebRtcManualRole, cx: &mut Context<Self>) {
        if self.webrtc_settings.manual_role != role {
            self.webrtc_settings.manual_role = role;
            self.mark_dirty(cx);
        }
    }

    pub fn toggle_webrtc_data_channel(&mut self, cx: &mut Context<Self>) {
        self.webrtc_settings.enable_data_channel = !self.webrtc_settings.enable_data_channel;
        self.mark_dirty(cx);
    }

    pub fn toggle_webrtc_synthetic_audio(&mut self, cx: &mut Context<Self>) {
        self.webrtc_settings.synthetic_audio = !self.webrtc_settings.synthetic_audio;
        self.mark_dirty(cx);
    }

    pub fn toggle_webrtc_synthetic_video(&mut self, cx: &mut Context<Self>) {
        self.webrtc_settings.synthetic_video = !self.webrtc_settings.synthetic_video;
        self.mark_dirty(cx);
    }

    pub fn set_webrtc_sub_tab(&mut self, tab: WebRtcSubTab, cx: &mut Context<Self>) {
        if self.webrtc_state.sub_tab != tab {
            self.webrtc_state.sub_tab = tab;
            cx.notify();
        }
    }

    pub fn toggle_webrtc_send_binary(&mut self, cx: &mut Context<Self>) {
        self.webrtc_state.send_binary = !self.webrtc_state.send_binary;
        cx.notify();
    }

    pub fn select_webrtc_channel(&mut self, channel_id: u64, cx: &mut Context<Self>) {
        self.webrtc_state.selected_channel = Some(channel_id);
        cx.notify();
    }

    pub fn webrtc_add_ice_server(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(inp) = &self.webrtc_state.ice_server_input else {
            return;
        };
        let raw = inp.read(cx).value().trim().to_string();
        if raw.is_empty() {
            return;
        }
        self.webrtc_settings.ice_servers.push(IceServerEntry {
            urls: raw,
            username: String::new(),
            credential: String::new(),
            enabled: true,
        });
        inp.update(cx, |s, cx| s.set_value(String::new(), window, cx));
        self.mark_dirty(cx);
    }

    pub fn webrtc_remove_ice_server(&mut self, ix: usize, cx: &mut Context<Self>) {
        if ix < self.webrtc_settings.ice_servers.len() {
            self.webrtc_settings.ice_servers.remove(ix);
            self.mark_dirty(cx);
        }
    }

    pub fn webrtc_toggle(&mut self, cx: &mut Context<Self>) {
        if self.webrtc_state.phase.is_active() {
            self.webrtc_disconnect(cx);
        } else {
            self.webrtc_connect(cx);
        }
    }

    pub fn webrtc_connect(&mut self, cx: &mut Context<Self>) {
        if self.webrtc_state.phase.is_active() {
            return;
        }
        let history_ctx = self.snapshot_history_context(cx);
        let (resolved, _) = self.resolve_effective_draft(self.draft(cx), cx);
        let verify_tls = settings::current(cx).request.verify_tls;
        let timeout_secs = settings::current(cx).request.timeout_secs;
        let timeout = if timeout_secs == 0 {
            Duration::from_secs(15)
        } else {
            Duration::from_secs(timeout_secs)
        };

        self.webrtc_state.reset();
        let generation = self.webrtc_state.generation;
        self.webrtc_state.started_at = Some(Instant::now());
        self.webrtc_state.history_ctx = Some(history_ctx);
        self.webrtc_state.phase = match resolved.webrtc.mode {
            WebRtcMode::Whip | WebRtcMode::Whep => WebRtcPhase::Signaling,
            WebRtcMode::ManualSdp => WebRtcPhase::Connecting,
        };
        bump_activity_pulse(cx);

        let cfg = WebRtcSessionConfig {
            url: resolved.url,
            settings: resolved.webrtc,
            headers: resolved.headers,
            verify_tls,
            timeout,
        };

        let start_task = Tokio::spawn(cx, async move { connect(cfg) });
        self.webrtc_state.task = Some(cx.spawn(async move |this, cx| {
            let (handle, mut ev_rx, bg_task) = match start_task.await {
                Ok(tuple) => tuple,
                Err(e) => {
                    let msg: SharedString = e.to_string().into();
                    let _ = this.update(cx, |t, cx| t.webrtc_fail(generation, msg, cx));
                    return;
                }
            };
            let _ = this.update(cx, |t, cx| {
                if t.webrtc_state.generation == generation {
                    t.webrtc_state.handle = Some(handle);
                    cx.notify();
                }
            });
            let _bg = bg_task;
            while let Some(ev) = ev_rx.recv().await {
                let stop = matches!(ev, WebRtcEvent::Disconnected { .. });
                let updated = this.update(cx, |t, cx| {
                    t.webrtc_apply_event(generation, ev, cx);
                });
                if updated.is_err() || stop {
                    break;
                }
            }
        }));
        cx.notify();
    }

    fn webrtc_fail(&mut self, generation: u64, msg: SharedString, cx: &mut Context<Self>) {
        if self.webrtc_state.generation != generation {
            return;
        }
        if let Some(ctx) = self.webrtc_state.history_ctx.take() {
            let duration_ms = self
                .webrtc_state
                .started_at
                .map(|s| s.elapsed().as_millis() as u64)
                .unwrap_or(0);
            push_protocol_history(
                ctx,
                None,
                None,
                Some(self.webrtc_settings.mode.label().to_string()),
                duration_ms,
                None,
                Some(msg.to_string()),
                cx,
            );
        }
        self.webrtc_state.handle = None;
        self.webrtc_state.phase = WebRtcPhase::Failed(msg);
        bump_activity_pulse(cx);
        cx.notify();
    }

    fn webrtc_apply_event(&mut self, generation: u64, ev: WebRtcEvent, cx: &mut Context<Self>) {
        if self.webrtc_state.generation != generation {
            return;
        }
        match ev {
            WebRtcEvent::GatheringCandidates => {
                self.webrtc_state.phase = WebRtcPhase::Gathering;
            }
            WebRtcEvent::CandidateGathered(c) => {
                self.webrtc_state.candidates.push(c);
            }
            WebRtcEvent::LocalSdpReady { kind, sdp, summary } => {
                if kind == "offer" && self.webrtc_settings.mode == WebRtcMode::ManualSdp {
                    self.webrtc_state.phase = WebRtcPhase::WaitingRemoteSdp;
                }
                self.webrtc_state.local_sdp_kind = Some(kind);
                self.webrtc_state.local_sdp = sdp;
                self.webrtc_state.local_sdp_summary = Some(summary);
            }
            WebRtcEvent::RemoteSdpApplied { summary, .. } => {
                self.webrtc_state.remote_sdp_summary = Some(summary);
                self.webrtc_state.phase = WebRtcPhase::Connecting;
            }
            WebRtcEvent::ResourceCreated { resource_url, .. } => {
                self.webrtc_state.resource_url = Some(resource_url);
            }
            WebRtcEvent::IceStateChanged(s) => {
                self.webrtc_state.ice_state = Some(s);
            }
            WebRtcEvent::Connected { dtls_fingerprint } => {
                if let Some(ctx) = self.webrtc_state.history_ctx.take() {
                    let duration_ms = self
                        .webrtc_state
                        .started_at
                        .map(|s| s.elapsed().as_millis() as u64)
                        .unwrap_or(0);
                    push_protocol_history(
                        ctx,
                        None,
                        Some("Connected".into()),
                        Some(self.webrtc_settings.mode.label().to_string()),
                        duration_ms,
                        None,
                        None,
                        cx,
                    );
                }
                self.webrtc_state.dtls_fingerprint = Some(dtls_fingerprint);
                self.webrtc_state.phase = WebRtcPhase::Connected;
                bump_activity_pulse(cx);
            }
            WebRtcEvent::MediaAdded {
                mid,
                kind,
                direction,
            } => {
                self.webrtc_state.media_tracks.push((mid, kind, direction));
            }
            WebRtcEvent::ChannelOpen { channel_id, label } => {
                self.webrtc_state.channels.push(WebRtcOpenChannel {
                    id: channel_id,
                    label,
                });
                if self.webrtc_state.selected_channel.is_none() {
                    self.webrtc_state.selected_channel = Some(channel_id);
                }
            }
            WebRtcEvent::ChannelData {
                label,
                binary,
                payload,
                ..
            } => {
                self.webrtc_state.push_message(WebRtcDataMessage {
                    dir: DataDir::Received,
                    channel_label: label,
                    binary,
                    payload,
                });
            }
            WebRtcEvent::ChannelClosed { channel_id } => {
                self.webrtc_state.channels.retain(|c| c.id != channel_id);
                if self.webrtc_state.selected_channel == Some(channel_id) {
                    self.webrtc_state.selected_channel =
                        self.webrtc_state.channels.first().map(|c| c.id);
                }
            }
            WebRtcEvent::StatsUpdated(stats) => {
                self.webrtc_state.stats = stats;
            }
            WebRtcEvent::Log { level, message } => {
                self.webrtc_state.push_log(level, message);
            }
            WebRtcEvent::Error(err) => {
                if let Some(ctx) = self.webrtc_state.history_ctx.take() {
                    let duration_ms = self
                        .webrtc_state
                        .started_at
                        .map(|s| s.elapsed().as_millis() as u64)
                        .unwrap_or(0);
                    push_protocol_history(
                        ctx,
                        None,
                        None,
                        Some(self.webrtc_settings.mode.label().to_string()),
                        duration_ms,
                        None,
                        Some(err.clone()),
                        cx,
                    );
                }
                self.webrtc_state.push_log("error", err.clone());
                self.webrtc_state.phase = WebRtcPhase::Failed(err.into());
            }
            WebRtcEvent::Disconnected { reason } => {
                self.webrtc_state.history_ctx = None;
                self.webrtc_state.handle = None;
                self.webrtc_state.task = None;
                if !matches!(self.webrtc_state.phase, WebRtcPhase::Failed(_)) {
                    self.webrtc_state.phase = WebRtcPhase::Disconnected(reason);
                }
                bump_activity_pulse(cx);
            }
        }
        cx.notify();
    }

    pub fn webrtc_apply_remote_sdp(&mut self, cx: &mut Context<Self>) {
        let sdp = self
            .webrtc_state
            .remote_sdp_editor
            .as_ref()
            .map(|e| e.read(cx).text().to_string())
            .unwrap_or_else(|| self.webrtc_settings.remote_sdp.clone());
        if sdp.trim().is_empty() {
            return;
        }
        if let Some(handle) = &self.webrtc_state.handle {
            let _ = handle.apply_remote_sdp(sdp);
        } else if self.webrtc_settings.mode == WebRtcMode::ManualSdp {
            self.webrtc_settings.remote_sdp = sdp;
            self.webrtc_connect(cx);
        }
    }

    pub fn webrtc_add_remote_candidate(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(inp) = &self.webrtc_state.remote_candidate_input else {
            return;
        };
        let raw = inp.read(cx).value().trim().to_string();
        if raw.is_empty() {
            return;
        }
        if let Some(handle) = &self.webrtc_state.handle {
            let _ = handle.add_remote_candidate(raw);
            inp.update(cx, |s, cx| s.set_value(String::new(), window, cx));
        }
    }

    pub fn webrtc_send_data(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(handle) = &self.webrtc_state.handle else {
            return;
        };
        let Some(channel_id) = self
            .webrtc_state
            .selected_channel
            .or_else(|| self.webrtc_state.channels.first().map(|c| c.id))
        else {
            return;
        };
        let Some(ed) = self.webrtc_state.message_editor.clone() else {
            return;
        };
        let text = ed.read(cx).text().to_string();
        if text.is_empty() {
            return;
        }
        let binary = self.webrtc_state.send_binary;
        let payload = text.into_bytes();
        let label = self
            .webrtc_state
            .channels
            .iter()
            .find(|c| c.id == channel_id)
            .map(|c| c.label.clone())
            .unwrap_or_else(|| "data".to_string());
        if handle.send_data(channel_id, payload.clone(), binary) {
            self.webrtc_state.push_message(WebRtcDataMessage {
                dir: DataDir::Sent,
                channel_label: label,
                binary,
                payload,
            });
            ed.update(cx, |s, cx| s.set_value(String::new(), window, cx));
            cx.notify();
        }
    }

    pub fn webrtc_disconnect(&mut self, cx: &mut Context<Self>) {
        if let Some(h) = self.webrtc_state.handle.take() {
            h.disconnect();
        }
        self.webrtc_state.task = None;
        if self.webrtc_state.phase.is_active() {
            self.webrtc_state.phase =
                WebRtcPhase::Disconnected(Some("Disconnected by user".to_string()));
        }
        bump_activity_pulse(cx);
        cx.notify();
    }

    pub(crate) fn webrtc_reset(&mut self, cx: &mut Context<Self>) {
        self.webrtc_state.reset();
        bump_activity_pulse(cx);
        cx.notify();
    }
}
