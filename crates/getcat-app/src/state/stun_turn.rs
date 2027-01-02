//! Session state and Tokio task lifecycle for STUN / TURN diagnostic tabs.

use std::net::IpAddr;
use std::time::{Duration, Instant};

use getcat_core::model::{IceServerEntry, RequestKind, StunTurnAuthMode, StunTurnTransport};
use getcat_core::stun::{
    GatheredCandidate, ParsedIceUri, ProbeStep, StunTurnError, StunTurnEvent, StunTurnReport,
    run_probe_guarded,
};
use getcat_core::tls::CertificateInfo;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::{
    AppContext as _, Context, Entity, ScrollHandle, SharedString, Subscription, Task, Window,
    point, px,
};
use gpui_tokio::Tokio;
use tokio::sync::mpsc;

use crate::i18n::tr;
use crate::state::request_tab::{
    RequestTab, SendPulse, bump_activity_pulse, push_protocol_history,
};
use crate::state::settings;
use crate::ui::elapsed_tick_interval_for;

/// Execution phase of a STUN / TURN diagnostic probe.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum StunTurnPhase {
    #[default]
    Idle,
    Running {
        started: Instant,
    },
    Done {
        duration: Duration,
    },
    Failed(SharedString),
}

impl StunTurnPhase {
    pub fn is_running(&self) -> bool {
        matches!(self, StunTurnPhase::Running { .. })
    }
}

/// Detail sub-tabs inside the STUN / TURN right-hand card.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum StunTurnSubTab {
    #[default]
    Steps,
    Candidates,
    Tls,
    Report,
}

impl StunTurnSubTab {
    pub const ALL: [StunTurnSubTab; 4] = [
        StunTurnSubTab::Steps,
        StunTurnSubTab::Candidates,
        StunTurnSubTab::Tls,
        StunTurnSubTab::Report,
    ];

    pub fn index(self) -> usize {
        Self::ALL.iter().position(|t| *t == self).unwrap_or(0)
    }

    pub fn from_index(ix: usize) -> Self {
        Self::ALL.get(ix).copied().unwrap_or(StunTurnSubTab::Steps)
    }
}

/// Ephemeral runtime state for a `RequestKind::StunTurn` tab.
#[derive(Default)]
pub struct StunTurnSession {
    pub phase: StunTurnPhase,
    pub sub_tab: StunTurnSubTab,
    pub parsed: Option<ParsedIceUri>,
    pub resolved_ip: Option<IpAddr>,
    pub steps: Vec<ProbeStep>,
    pub candidates: Vec<GatheredCandidate>,
    pub tls_cert: Option<CertificateInfo>,
    pub report: Option<StunTurnReport>,
    pub summary_scroll: ScrollHandle,
    pub detail_scroll: ScrollHandle,
    pub username_input: Option<Entity<InputState>>,
    pub credential_input: Option<Entity<InputState>>,
    pub extra_server_input: Option<Entity<InputState>>,
    subs: Vec<Subscription>,
    pub generation: u64,
    task: Option<Task<()>>,
    tick: Option<Task<()>>,
}

impl StunTurnSession {
    pub fn reset(&mut self) {
        self.task = None;
        self.tick = None;
        self.phase = StunTurnPhase::Idle;
        self.parsed = None;
        self.resolved_ip = None;
        self.steps.clear();
        self.candidates.clear();
        self.tls_cert = None;
        self.report = None;
        self.summary_scroll.set_offset(point(px(0.), px(0.)));
        self.detail_scroll.set_offset(point(px(0.), px(0.)));
        self.generation = self.generation.wrapping_add(1);
    }

    pub fn stop(&mut self) {
        self.task = None;
        self.tick = None;
        if let StunTurnPhase::Running { started } = self.phase {
            self.phase = StunTurnPhase::Done {
                duration: started.elapsed(),
            };
        }
    }
}

fn format_stun_error(err: &StunTurnError) -> SharedString {
    match err {
        StunTurnError::EmptyTarget => tr!("stun_turn.error_empty"),
        other => other.to_string().into(),
    }
}

impl RequestTab {
    pub fn is_stun_turn(&self) -> bool {
        self.kind == RequestKind::StunTurn
    }

    pub fn ensure_stun_turn_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.stun_turn_state.username_input.is_none() {
            let initial = self.stun_turn_settings.username.clone();
            let inp = cx.new(|cx| {
                let mut s =
                    InputState::new(window, cx).placeholder(tr!("stun_turn.username_placeholder"));
                s.set_value(initial, window, cx);
                s
            });
            let sub = cx.subscribe_in(&inp, window, |this, inp, ev: &InputEvent, _, cx| {
                if matches!(ev, InputEvent::Change) {
                    this.stun_turn_settings.username = inp.read(cx).value().to_string();
                    this.mark_dirty(cx);
                }
            });
            self.stun_turn_state.subs.push(sub);
            self.stun_turn_state.username_input = Some(inp);
        }
        if self.stun_turn_state.credential_input.is_none() {
            let initial = self.stun_turn_settings.credential.clone();
            let inp = cx.new(|cx| {
                let mut s = InputState::new(window, cx)
                    .placeholder(tr!("stun_turn.credential_placeholder"));
                s.set_value(initial, window, cx);
                s
            });
            let sub = cx.subscribe_in(&inp, window, |this, inp, ev: &InputEvent, _, cx| {
                if matches!(ev, InputEvent::Change) {
                    this.stun_turn_settings.credential = inp.read(cx).value().to_string();
                    this.mark_dirty(cx);
                }
            });
            self.stun_turn_state.subs.push(sub);
            self.stun_turn_state.credential_input = Some(inp);
        }
        if self.stun_turn_state.extra_server_input.is_none() {
            let inp = cx.new(|cx| {
                InputState::new(window, cx).placeholder(tr!("stun_turn.extra_server_placeholder"))
            });
            let sub = cx.subscribe_in(&inp, window, |this, _, ev: &InputEvent, window, cx| {
                if matches!(ev, InputEvent::PressEnter { .. }) {
                    this.stun_turn_add_extra_server(window, cx);
                }
            });
            self.stun_turn_state.subs.push(sub);
            self.stun_turn_state.extra_server_input = Some(inp);
        }
    }

    pub fn sync_stun_turn_inputs_from_settings(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(i) = &self.stun_turn_state.username_input {
            i.update(cx, |s, cx| {
                s.set_value(self.stun_turn_settings.username.clone(), window, cx)
            });
        }
        if let Some(i) = &self.stun_turn_state.credential_input {
            i.update(cx, |s, cx| {
                s.set_value(self.stun_turn_settings.credential.clone(), window, cx)
            });
        }
    }

    pub fn sync_stun_turn_placeholders(&self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(i) = &self.stun_turn_state.username_input {
            i.update(cx, |s, cx| {
                s.set_placeholder(tr!("stun_turn.username_placeholder"), window, cx)
            });
        }
        if let Some(i) = &self.stun_turn_state.credential_input {
            i.update(cx, |s, cx| {
                s.set_placeholder(tr!("stun_turn.credential_placeholder"), window, cx)
            });
        }
        if let Some(i) = &self.stun_turn_state.extra_server_input {
            i.update(cx, |s, cx| {
                s.set_placeholder(tr!("stun_turn.extra_server_placeholder"), window, cx)
            });
        }
    }

    pub fn set_stun_turn_transport(&mut self, t: StunTurnTransport, cx: &mut Context<Self>) {
        if self.stun_turn_settings.transport != t {
            self.stun_turn_settings.transport = t;
            self.mark_dirty(cx);
        }
    }

    pub fn set_stun_turn_auth_mode(&mut self, mode: StunTurnAuthMode, cx: &mut Context<Self>) {
        if self.stun_turn_settings.auth_mode != mode {
            self.stun_turn_settings.auth_mode = mode;
            self.mark_dirty(cx);
        }
    }

    pub fn set_stun_turn_timeout(&mut self, timeout_ms: u64, cx: &mut Context<Self>) {
        if self.stun_turn_settings.timeout_ms != timeout_ms {
            self.stun_turn_settings.timeout_ms = timeout_ms;
            self.mark_dirty(cx);
        }
    }

    pub fn set_stun_turn_rest_ttl(&mut self, ttl_secs: u64, cx: &mut Context<Self>) {
        if self.stun_turn_settings.rest_ttl_secs != ttl_secs {
            self.stun_turn_settings.rest_ttl_secs = ttl_secs;
            self.mark_dirty(cx);
        }
    }

    pub fn toggle_stun_turn_nat_check(&mut self, cx: &mut Context<Self>) {
        self.stun_turn_settings.run_nat_mapping_check =
            !self.stun_turn_settings.run_nat_mapping_check;
        self.mark_dirty(cx);
    }

    pub fn toggle_stun_turn_loopback(&mut self, cx: &mut Context<Self>) {
        self.stun_turn_settings.run_relay_loopback = !self.stun_turn_settings.run_relay_loopback;
        self.mark_dirty(cx);
    }

    pub fn stun_turn_add_extra_server(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(inp) = &self.stun_turn_state.extra_server_input else {
            return;
        };
        let raw = inp.read(cx).value().trim().to_string();
        if raw.is_empty() {
            return;
        }
        self.stun_turn_settings.extra_servers.push(IceServerEntry {
            urls: raw,
            username: self.stun_turn_settings.username.clone(),
            credential: self.stun_turn_settings.credential.clone(),
            enabled: true,
        });
        inp.update(cx, |s, cx| s.set_value(String::new(), window, cx));
        self.mark_dirty(cx);
    }

    pub fn stun_turn_remove_extra_server(&mut self, ix: usize, cx: &mut Context<Self>) {
        if ix < self.stun_turn_settings.extra_servers.len() {
            self.stun_turn_settings.extra_servers.remove(ix);
            self.mark_dirty(cx);
        }
    }

    pub fn set_stun_turn_sub_tab(&mut self, tab: StunTurnSubTab, cx: &mut Context<Self>) {
        if self.stun_turn_state.sub_tab != tab {
            self.stun_turn_state.sub_tab = tab;
            cx.notify();
        }
    }

    pub fn stun_turn_start(&mut self, cx: &mut Context<Self>) {
        let history_ctx = self.snapshot_history_context(cx);
        let raw_draft = self.draft(cx);
        let (resolved, _) = self.resolve_effective_draft(raw_draft, cx);
        let target = resolved.url.trim().to_string();
        if target.is_empty() {
            self.stun_turn_state.phase = StunTurnPhase::Failed(tr!("stun_turn.error_empty"));
            cx.notify();
            return;
        }

        let started = Instant::now();
        self.prepare_error = None;
        self.stun_turn_state.reset();
        let generation = self.stun_turn_state.generation;
        self.stun_turn_state.phase = StunTurnPhase::Running { started };
        cx.default_global::<SendPulse>().0 += 1;
        bump_activity_pulse(cx);

        let verify_tls = crate::state::workspaces::effective_request_settings(cx).verify_tls;
        let probe_settings = resolved.stun_turn;
        let (tx, mut rx) = mpsc::unbounded_channel::<StunTurnEvent>();
        let bg = Tokio::spawn(cx, async move {
            run_probe_guarded(target, probe_settings, verify_tls, tx).await
        });

        self.stun_turn_state.task = Some(cx.spawn(async move |this, cx| {
            while let Some(ev) = rx.recv().await {
                let _ = this.update(cx, |this, cx| {
                    if this.stun_turn_state.generation != generation {
                        return;
                    }
                    match ev {
                        StunTurnEvent::TargetParsed {
                            parsed,
                            resolved_ip,
                        } => {
                            this.stun_turn_state.parsed = Some(parsed);
                            this.stun_turn_state.resolved_ip = Some(resolved_ip);
                        }
                        StunTurnEvent::StepCompleted(step) => {
                            this.stun_turn_state.steps.push(step);
                        }
                        StunTurnEvent::CandidateGathered(cand) => {
                            this.stun_turn_state.candidates.push(cand);
                        }
                        StunTurnEvent::TlsCertCaptured(cert) => {
                            this.stun_turn_state.tls_cert = Some(cert);
                        }
                        StunTurnEvent::Finished(report) => {
                            this.stun_turn_state.report = Some(*report);
                        }
                    }
                    cx.notify();
                });
            }

            let res = bg.await;
            let _ = this.update(cx, |this, cx| {
                if this.stun_turn_state.generation != generation {
                    return;
                }
                this.stun_turn_state.tick = None;
                let duration = started.elapsed();
                match res {
                    Ok(Ok(report)) => {
                        push_protocol_history(
                            history_ctx,
                            None,
                            Some("Done".into()),
                            None,
                            duration.as_millis() as u64,
                            None,
                            None,
                            cx,
                        );
                        this.stun_turn_state.report = Some(report);
                        this.stun_turn_state.phase = StunTurnPhase::Done { duration };
                    }
                    Ok(Err(err)) => {
                        let msg = format_stun_error(&err);
                        push_protocol_history(
                            history_ctx,
                            None,
                            None,
                            None,
                            duration.as_millis() as u64,
                            None,
                            Some(msg.to_string()),
                            cx,
                        );
                        this.stun_turn_state.phase = StunTurnPhase::Failed(msg);
                    }
                    Err(e) => {
                        let msg = e.to_string();
                        push_protocol_history(
                            history_ctx,
                            None,
                            None,
                            None,
                            duration.as_millis() as u64,
                            None,
                            Some(msg.clone()),
                            cx,
                        );
                        this.stun_turn_state.phase = StunTurnPhase::Failed(msg.into());
                    }
                }
                bump_activity_pulse(cx);
                cx.notify();
            });
        }));

        let tick_started = cx.background_executor().now();
        self.stun_turn_state.tick = Some(cx.spawn(async move |this, cx| {
            loop {
                let elapsed = cx
                    .background_executor()
                    .now()
                    .saturating_duration_since(tick_started);
                let mode = this
                    .read_with(cx, |_, cx| settings::current(cx).render_mode)
                    .unwrap_or_default();
                cx.background_executor()
                    .timer(elapsed_tick_interval_for(elapsed, mode))
                    .await;
                let keep = this
                    .update(cx, |this, cx| {
                        if this.stun_turn_state.generation == generation
                            && this.stun_turn_state.phase.is_running()
                        {
                            cx.notify();
                            true
                        } else {
                            false
                        }
                    })
                    .unwrap_or(false);
                if !keep {
                    break;
                }
            }
        }));

        cx.notify();
    }

    pub fn stun_turn_stop(&mut self, cx: &mut Context<Self>) {
        self.stun_turn_state.stop();
        bump_activity_pulse(cx);
        cx.notify();
    }

    pub(crate) fn stun_turn_reset(&mut self, cx: &mut Context<Self>) {
        self.stun_turn_state.reset();
        bump_activity_pulse(cx);
        cx.notify();
    }
}
