//! Session state and Tokio task lifecycle for Network Diagnostics tabs.

use std::time::{Duration, Instant};

use getcat_core::diag::{DiagError, DiagEvent, DiagSnapshot, run_guarded};
use getcat_core::model::{DiagIpFamily, DiagSettings, RequestKind};
use gpui_kit::{Context, ScrollHandle, SharedString, Task, Window, point, px};
use gpui_tokio::Tokio;
use tokio::sync::mpsc;

use crate::bridge;
use crate::i18n::tr;
use crate::state::request_tab::{
    RequestTab, SendPulse, bump_activity_pulse, push_protocol_history,
};
use crate::state::settings;
use crate::ui::elapsed_tick_interval_for;

/// Execution phase of a diagnostics session inside a [`RequestTab`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum DiagPhase {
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

impl DiagPhase {
    pub fn is_running(&self) -> bool {
        matches!(self, DiagPhase::Running { .. })
    }
}

/// Detail sub-tabs inside the diagnostics workspace card.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DiagSubTab {
    #[default]
    Overview,
    Dns,
    Route,
    Tls,
}

impl DiagSubTab {
    pub const ALL: [DiagSubTab; 4] = [
        DiagSubTab::Overview,
        DiagSubTab::Dns,
        DiagSubTab::Route,
        DiagSubTab::Tls,
    ];

    pub fn index(self) -> usize {
        Self::ALL.iter().position(|t| *t == self).unwrap_or(0)
    }

    pub fn from_index(ix: usize) -> Self {
        Self::ALL.get(ix).copied().unwrap_or(DiagSubTab::Overview)
    }
}

/// Ephemeral (non-persisted) diagnostics runtime state owned by a [`RequestTab`].
#[derive(Default)]
pub struct DiagSession {
    pub phase: DiagPhase,
    pub sub_tab: DiagSubTab,
    pub snapshot: DiagSnapshot,
    pub summary_scroll: ScrollHandle,
    pub detail_scroll: ScrollHandle,
    pub generation: u64,
    task: Option<Task<()>>,
    tick: Option<Task<()>>,
}

impl DiagSession {
    pub fn reset(&mut self) {
        self.task = None;
        self.tick = None;
        self.phase = DiagPhase::Idle;
        self.snapshot = DiagSnapshot::default();
        self.summary_scroll.set_offset(point(px(0.), px(0.)));
        self.detail_scroll.set_offset(point(px(0.), px(0.)));
        self.generation = self.generation.wrapping_add(1);
    }

    pub fn stop(&mut self) {
        self.task = None;
        self.tick = None;
        if let DiagPhase::Running { started } = self.phase {
            self.phase = DiagPhase::Done {
                duration: started.elapsed(),
            };
        }
    }
}

fn format_diag_error(err: &DiagError) -> SharedString {
    match err {
        DiagError::EmptyTarget => tr!("diag.error_empty"),
        DiagError::InvalidTarget(detail) => tr!("diag.error_invalid", detail = detail),
        DiagError::DnsFailed(detail) => tr!("diag.error_dns", detail = detail),
        DiagError::NoMatchingIpFamily => tr!("diag.error_no_ip_family"),
        DiagError::Panicked(detail) => tr!("diag.error_panicked", detail = detail),
    }
}

impl RequestTab {
    pub fn is_diagnostics(&self) -> bool {
        self.kind == RequestKind::Diagnostics
    }

    /// Update a diagnostics setting and mark the tab dirty so it persists with the draft/request.
    pub fn set_diag_ip_family(&mut self, family: DiagIpFamily, cx: &mut Context<Self>) {
        if self.diag_settings.ip_family != family {
            self.diag_settings.ip_family = family;
            self.mark_dirty(cx);
        }
    }

    pub fn set_diag_max_hops(&mut self, max_hops: u8, cx: &mut Context<Self>) {
        let clamped = max_hops.clamp(1, 64);
        if self.diag_settings.max_hops != clamped {
            self.diag_settings.max_hops = clamped;
            self.mark_dirty(cx);
        }
    }

    pub fn set_diag_public_dns(&mut self, server: impl Into<String>, cx: &mut Context<Self>) {
        let server = server.into();
        if self.diag_settings.public_dns != server {
            self.diag_settings.public_dns = server;
            self.mark_dirty(cx);
        }
    }

    pub fn toggle_diag_ptr(&mut self, cx: &mut Context<Self>) {
        self.diag_settings.resolve_ptr = !self.diag_settings.resolve_ptr;
        self.mark_dirty(cx);
    }

    /// Start a new network diagnostics run against the resolved tab URL/host.
    pub fn diag_start(&mut self, cx: &mut Context<Self>) {
        if self.diag.phase.is_running() {
            return;
        }

        // Resolve folder `base_url` inheritance and `{{variables}}` read-only without running HTTP
        // pre-ops or mutating variable state.
        let history_ctx = self.snapshot_history_context(cx);
        let (resolved_draft, _) = self.resolve_effective_draft(self.draft(cx), cx);
        let target_text = resolved_draft.url.trim().to_string();

        if target_text.is_empty() {
            self.diag.phase = DiagPhase::Failed(tr!("diag.error_empty"));
            cx.notify();
            return;
        }

        let started = Instant::now();
        self.prepare_error = None;
        self.diag.generation = self.diag.generation.wrapping_add(1);
        let generation = self.diag.generation;
        self.diag.snapshot = DiagSnapshot::default();
        self.diag.summary_scroll.set_offset(point(px(0.), px(0.)));
        self.diag.detail_scroll.set_offset(point(px(0.), px(0.)));
        self.diag.phase = DiagPhase::Running { started };
        cx.default_global::<SendPulse>().0 += 1;
        bump_activity_pulse(cx);

        let settings: DiagSettings = self.diag_settings.clone();
        let proxy = bridge::resolved_proxy(cx);
        let (tx, mut rx) = mpsc::channel::<DiagEvent>(128);

        let bg = Tokio::spawn(cx, async move {
            run_guarded(target_text, settings, proxy, tx).await;
        });

        self.diag.task = Some(cx.spawn(async move |this, cx| {
            // Keep the tokio task handle alive until either the stream finishes or this task is dropped.
            let _bg = bg;
            let mut history_ctx = Some(history_ctx);
            while let Some(ev) = rx.recv().await {
                let stop_loop = matches!(ev, DiagEvent::Finished | DiagEvent::Failed(_));
                let updated = this.update(cx, |this, cx| {
                    if this.diag.generation != generation {
                        return;
                    }
                    match ev {
                        DiagEvent::Finished => {
                            let duration = started.elapsed();
                            if let Some(ctx) = history_ctx.take() {
                                push_protocol_history(
                                    ctx,
                                    None,
                                    Some("Done".into()),
                                    None,
                                    duration.as_millis() as u64,
                                    None,
                                    None,
                                    cx,
                                );
                            }
                            this.diag.tick = None;
                            this.diag.phase = DiagPhase::Done { duration };
                        }
                        DiagEvent::Failed(err) => {
                            let msg = format_diag_error(&err);
                            if let Some(ctx) = history_ctx.take() {
                                push_protocol_history(
                                    ctx,
                                    None,
                                    None,
                                    None,
                                    started.elapsed().as_millis() as u64,
                                    None,
                                    Some(msg.to_string()),
                                    cx,
                                );
                            }
                            this.diag.tick = None;
                            this.diag.phase = DiagPhase::Failed(msg);
                        }
                        other => {
                            this.diag.snapshot.apply(other);
                        }
                    }
                    if stop_loop {
                        bump_activity_pulse(cx);
                    }
                    cx.notify();
                });
                if updated.is_err() || stop_loop {
                    break;
                }
            }
            let _ = this.update(cx, |this, cx| {
                if this.diag.generation == generation && this.diag.phase.is_running() {
                    let duration = started.elapsed();
                    if let Some(ctx) = history_ctx.take() {
                        push_protocol_history(
                            ctx,
                            None,
                            Some("Done".into()),
                            None,
                            duration.as_millis() as u64,
                            None,
                            None,
                            cx,
                        );
                    }
                    this.diag.tick = None;
                    this.diag.phase = DiagPhase::Done { duration };
                    bump_activity_pulse(cx);
                    cx.notify();
                }
            });
        }));

        let tick_started = cx.background_executor().now();
        self.diag.tick = Some(cx.spawn(async move |this, cx| {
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
                        if this.diag.generation == generation && this.diag.phase.is_running() {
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

    /// Cancel an in-progress diagnostics run by dropping its foreground & tokio tasks.
    pub fn diag_stop(&mut self, cx: &mut Context<Self>) {
        self.diag.stop();
        bump_activity_pulse(cx);
        cx.notify();
    }

    /// Reset diagnostics state when leaving `RequestKind::Diagnostics` or loading a new draft.
    pub(crate) fn diag_reset(&mut self, cx: &mut Context<Self>) {
        self.diag.reset();
        bump_activity_pulse(cx);
        cx.notify();
    }

    /// Update the URL input placeholder to match the active request kind.
    pub(crate) fn sync_url_placeholder(&self, window: &mut Window, cx: &mut Context<Self>) {
        let placeholder = if self.is_diagnostics() {
            tr!("diag.target_placeholder")
        } else if self.is_grpc() {
            tr!("grpc.url_placeholder")
        } else if self.is_socketio() {
            tr!("socketio.url_placeholder")
        } else if self.is_mqtt() {
            tr!("mqtt.url_placeholder")
        } else if self.is_stun_turn() {
            tr!("stun_turn.url_placeholder")
        } else if self.is_webrtc() {
            tr!("webrtc.url_placeholder")
        } else if self.is_storage() {
            self.storage_url_placeholder()
        } else if self.is_mcp() {
            match self.mcp_settings.transport {
                getcat_core::mcp::McpTransport::StreamableHttp => tr!("mcp.url_placeholder_http"),
                getcat_core::mcp::McpTransport::LegacySse => tr!("mcp.url_placeholder_sse"),
                getcat_core::mcp::McpTransport::Stdio => tr!("mcp.command_placeholder"),
            }
        } else {
            tr!("url_bar.placeholder")
        };
        self.url.update(cx, |state, cx| {
            state.set_placeholder(placeholder, window, cx)
        });
    }
}
