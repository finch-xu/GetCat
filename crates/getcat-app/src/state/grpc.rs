//! gRPC session state and Tokio task lifecycle for gRPC request tabs.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use getcat_core::grpc::{
    self, GrpcCallRequest, GrpcMethodKind, GrpcSchema, GrpcServiceInfo, GrpcStatus, GrpcStreamCmd,
    GrpcStreamEvent, GrpcUnaryResponse,
};
use getcat_core::model::RequestKind;
use gpui_kit::component::input::{EditorState, InputEvent};
use gpui_kit::{
    AppContext as _, Context, Entity, PathPromptOptions, ScrollHandle, SharedString, Subscription,
    Task, Window,
};
use gpui_tokio::Tokio;
use tokio::sync::mpsc;

use crate::i18n::tr;
use crate::state::request_tab::{
    HistoryContext, RequestTab, bump_activity_pulse, push_protocol_history,
};
use crate::state::settings;
use crate::ui::result_viewer::{PreparedResult, ResultViewerState, ViewMode, prepare_result};

const DEFAULT_GRPC_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_STREAM_ITEMS: usize = 1000;
const MAX_BUFFER_BYTES: usize = 32 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum GrpcSchemaStatus {
    #[default]
    Idle,
    Loading,
    Ready {
        services: usize,
    },
    Failed(SharedString),
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum GrpcPhase {
    #[default]
    Idle,
    Invoking,
    Streaming,
    Done,
    Failed(SharedString),
}

impl GrpcPhase {
    pub fn is_active(&self) -> bool {
        matches!(self, GrpcPhase::Invoking | GrpcPhase::Streaming)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum GrpcReqTab {
    #[default]
    Message,
    Metadata,
    Auth,
}

impl GrpcReqTab {
    pub const ALL: [GrpcReqTab; 3] = [GrpcReqTab::Message, GrpcReqTab::Metadata, GrpcReqTab::Auth];
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum GrpcRespTab {
    #[default]
    Body,
    Headers,
    Trailers,
}

impl GrpcRespTab {
    pub const ALL: [GrpcRespTab; 3] = [
        GrpcRespTab::Body,
        GrpcRespTab::Headers,
        GrpcRespTab::Trailers,
    ];
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GrpcStreamDir {
    Sent,
    Received,
    System,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GrpcStreamItem {
    pub dir: GrpcStreamDir,
    pub text: String,
    pub at_ms: u64,
}

#[derive(Default)]
pub struct GrpcState {
    pub schema: Option<Arc<GrpcSchema>>,
    pub schema_status: GrpcSchemaStatus,
    pub services: Vec<GrpcServiceInfo>,
    pub phase: GrpcPhase,
    pub req_tab: GrpcReqTab,
    pub resp_tab: GrpcRespTab,
    pub unary: Option<GrpcUnaryResponse>,
    pub stream_items: Vec<GrpcStreamItem>,
    stream_bytes: usize,
    pub stream_scroll: ScrollHandle,
    pub started_at: Option<Instant>,
    pub outgoing: Option<mpsc::Sender<GrpcStreamCmd>>,
    pub message_editor: Option<Entity<EditorState>>,
    pub message_sub: Option<Subscription>,
    pub response_viewer: Option<ResultViewerState>,
    pub response_prepared: Option<PreparedResult>,
    pub response_mode: ViewMode,
    pub response_synced: bool,
    schema_task: Option<Task<()>>,
    call_task: Option<Task<()>>,
    schema_gen: u64,
    call_gen: u64,
    history_ctx: Option<HistoryContext>,
    history_detail: Option<String>,
}

impl GrpcState {
    pub fn reset(&mut self) {
        self.call_gen = self.call_gen.wrapping_add(1);
        self.schema_gen = self.schema_gen.wrapping_add(1);
        self.call_task = None;
        self.schema_task = None;
        self.outgoing = None;
        self.phase = GrpcPhase::Idle;
        self.unary = None;
        self.stream_items.clear();
        self.stream_bytes = 0;
        self.response_prepared = None;
        self.response_synced = false;
        self.started_at = None;
        self.history_ctx = None;
        self.history_detail = None;
    }

    pub fn active_method_kind(&self, service: &str, method: &str) -> GrpcMethodKind {
        self.services
            .iter()
            .find(|s| s.full_name == service)
            .and_then(|s| s.methods.iter().find(|m| m.name == method))
            .map(|m| m.kind)
            .unwrap_or(GrpcMethodKind::Unary)
    }

    fn push_stream_item(&mut self, item: GrpcStreamItem) {
        self.push_stream_item_with_budget(item, MAX_BUFFER_BYTES);
    }

    pub(crate) fn push_stream_item_with_budget(&mut self, item: GrpcStreamItem, max_bytes: usize) {
        let item_bytes = item.text.len() + 32;
        self.stream_bytes = self.stream_bytes.saturating_add(item_bytes);
        self.stream_items.push(item);
        let mut cut = if self.stream_items.len() > MAX_STREAM_ITEMS {
            MAX_STREAM_ITEMS / 10
        } else {
            0
        };
        let mut remaining_bytes = self.stream_bytes;
        if cut > 0 {
            for it in &self.stream_items[..cut] {
                remaining_bytes = remaining_bytes.saturating_sub(it.text.len() + 32);
            }
        }
        while remaining_bytes > max_bytes && self.stream_items.len().saturating_sub(cut) > 1 {
            remaining_bytes =
                remaining_bytes.saturating_sub(self.stream_items[cut].text.len() + 32);
            cut += 1;
        }
        if cut > 0 {
            for evicted in self.stream_items.drain(..cut) {
                self.stream_bytes = self.stream_bytes.saturating_sub(evicted.text.len() + 32);
            }
        }
    }
}

impl RequestTab {
    pub fn is_grpc(&self) -> bool {
        self.kind == RequestKind::Grpc
    }

    pub fn ensure_grpc_message_editor(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<EditorState> {
        if let Some(ed) = &self.grpc_state.message_editor {
            return ed.clone();
        }
        let wrap = self.applied_wrap.0;
        let initial = self.grpc_settings.message.clone();
        let ed = cx.new(|cx| {
            let mut state = EditorState::new(window, cx)
                .language("json")
                .line_number(true)
                .soft_wrap(wrap);
            if !initial.is_empty() {
                state.set_value(initial, window, cx);
            }
            state
        });
        self.grpc_state.message_sub =
            Some(
                cx.subscribe_in(&ed, window, |this, _, ev: &InputEvent, _, cx| {
                    if matches!(ev, InputEvent::Change) {
                        if let Some(ed) = &this.grpc_state.message_editor {
                            this.grpc_settings.message = ed.read(cx).text().to_string();
                        }
                        this.mark_dirty(cx);
                    }
                }),
            );
        self.grpc_state.message_editor = Some(ed.clone());
        ed
    }

    pub fn grpc_set_message(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>) {
        self.grpc_settings.message = text.clone();
        let ed = self.ensure_grpc_message_editor(window, cx);
        ed.update(cx, |e, cx| e.set_value(text, window, cx));
        self.mark_dirty(cx);
    }

    pub fn grpc_add_proto_files(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some(tr!("grpc.choose_proto_prompt")),
        });
        let tab = cx.entity().downgrade();
        let wh = window.window_handle();
        cx.spawn(async move |_, cx| {
            let paths = match rx.await {
                Ok(Ok(Some(paths))) => paths,
                _ => return,
            };
            if paths.is_empty() {
                return;
            }
            let _ = wh.update(cx, |_, _, cx| {
                if let Some(tab) = tab.upgrade() {
                    tab.update(cx, |t, cx| {
                        for p in paths {
                            if !t.grpc_settings.proto_files.contains(&p) {
                                t.grpc_settings.proto_files.push(p);
                            }
                        }
                        t.mark_dirty(cx);
                        t.grpc_reload_protos(cx);
                    });
                }
            });
        })
        .detach();
    }

    pub fn grpc_remove_proto_file(&mut self, ix: usize, cx: &mut Context<Self>) {
        if ix < self.grpc_settings.proto_files.len() {
            self.grpc_settings.proto_files.remove(ix);
            self.mark_dirty(cx);
            if self.grpc_settings.proto_files.is_empty() {
                self.grpc_state.schema = None;
                self.grpc_state.services.clear();
                self.grpc_state.schema_status = GrpcSchemaStatus::Idle;
                cx.notify();
            } else {
                self.grpc_reload_protos(cx);
            }
        }
    }

    pub fn grpc_reload_protos(&mut self, cx: &mut Context<Self>) {
        let files: Vec<PathBuf> = self.grpc_settings.proto_files.clone();
        let imports: Vec<PathBuf> = self.grpc_settings.import_paths.clone();
        if files.is_empty() {
            return;
        }
        self.grpc_state.schema_gen = self.grpc_state.schema_gen.wrapping_add(1);
        let generation = self.grpc_state.schema_gen;
        self.grpc_state.schema_status = GrpcSchemaStatus::Loading;
        cx.notify();

        let task = Tokio::spawn(
            cx,
            async move { GrpcSchema::from_proto_files(&files, &imports) },
        );
        self.grpc_state.schema_task = Some(cx.spawn(async move |this, cx| {
            let res = task.await;
            let _ = this.update(cx, |t, cx| {
                if t.grpc_state.schema_gen != generation {
                    return;
                }
                match res {
                    Ok(Ok(schema)) => t.grpc_apply_schema(Arc::new(schema), cx),
                    Ok(Err(e)) => {
                        t.grpc_state.schema_status = GrpcSchemaStatus::Failed(e.to_string().into());
                    }
                    Err(e) => {
                        t.grpc_state.schema_status = GrpcSchemaStatus::Failed(e.to_string().into());
                    }
                }
                cx.notify();
            });
        }));
    }

    pub fn grpc_fetch_reflection(&mut self, cx: &mut Context<Self>) {
        let (resolved, _) = self.resolve_effective_draft(self.draft(cx), cx);
        let url = resolved.url;
        let metadata: Vec<(String, String)> = resolved
            .headers
            .into_iter()
            .filter(|h| h.enabled && !h.key.trim().is_empty())
            .map(|h| (h.key, h.value))
            .collect();
        let use_tls = self.grpc_settings.use_tls;
        let verify_tls = settings::current(cx).request.verify_tls;
        let timeout = match settings::current(cx).request.timeout_secs {
            0 => DEFAULT_GRPC_TIMEOUT,
            s => Duration::from_secs(s),
        };

        self.grpc_state.schema_gen = self.grpc_state.schema_gen.wrapping_add(1);
        let generation = self.grpc_state.schema_gen;
        self.grpc_state.schema_status = GrpcSchemaStatus::Loading;
        cx.notify();

        let task = Tokio::spawn(cx, async move {
            grpc::fetch_reflection_schema(&url, &metadata, use_tls, verify_tls, timeout).await
        });
        self.grpc_state.schema_task = Some(cx.spawn(async move |this, cx| {
            let res = task.await;
            let _ = this.update(cx, |t, cx| {
                if t.grpc_state.schema_gen != generation {
                    return;
                }
                match res {
                    Ok(Ok(schema)) => {
                        t.grpc_settings.use_reflection = true;
                        t.grpc_apply_schema(Arc::new(schema), cx);
                        t.mark_dirty(cx);
                    }
                    Ok(Err(e)) => {
                        t.grpc_state.schema_status = GrpcSchemaStatus::Failed(e.to_string().into());
                    }
                    Err(e) => {
                        t.grpc_state.schema_status = GrpcSchemaStatus::Failed(e.to_string().into());
                    }
                }
                cx.notify();
            });
        }));
    }

    fn grpc_apply_schema(&mut self, schema: Arc<GrpcSchema>, cx: &mut Context<Self>) {
        let services = schema.services();
        let count = services.len();
        self.grpc_state.schema = Some(schema);
        self.grpc_state.services = services;
        self.grpc_state.schema_status = GrpcSchemaStatus::Ready { services: count };
        if self.grpc_settings.service.is_empty()
            || !self
                .grpc_state
                .services
                .iter()
                .any(|s| s.full_name == self.grpc_settings.service)
        {
            if let Some(first_svc) = self.grpc_state.services.first() {
                self.grpc_settings.service = first_svc.full_name.clone();
                self.grpc_settings.method = first_svc
                    .methods
                    .first()
                    .map(|m| m.name.clone())
                    .unwrap_or_default();
                self.mark_dirty(cx);
            }
        } else if let Some(svc) = self
            .grpc_state
            .services
            .iter()
            .find(|s| s.full_name == self.grpc_settings.service)
            && !svc
                .methods
                .iter()
                .any(|m| m.name == self.grpc_settings.method)
            && let Some(first_m) = svc.methods.first()
        {
            self.grpc_settings.method = first_m.name.clone();
            self.mark_dirty(cx);
        }
    }

    pub fn grpc_select_service(&mut self, service: String, cx: &mut Context<Self>) {
        if self.grpc_settings.service != service {
            self.grpc_settings.service = service.clone();
            self.grpc_settings.method = self
                .grpc_state
                .services
                .iter()
                .find(|s| s.full_name == service)
                .and_then(|s| s.methods.first())
                .map(|m| m.name.clone())
                .unwrap_or_default();
            self.mark_dirty(cx);
        }
    }

    pub fn grpc_select_method(&mut self, method: String, cx: &mut Context<Self>) {
        if self.grpc_settings.method != method {
            self.grpc_settings.method = method;
            self.mark_dirty(cx);
        }
    }

    pub fn grpc_generate_sample(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(schema) = &self.grpc_state.schema else {
            return;
        };
        if let Ok(sample) =
            schema.sample_input_json(&self.grpc_settings.service, &self.grpc_settings.method)
        {
            self.grpc_set_message(sample, window, cx);
        }
    }

    pub fn grpc_primary(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.grpc_state.phase.is_active() {
            self.grpc_cancel(cx);
            return;
        }
        if let Some(ed) = &self.grpc_state.message_editor {
            self.grpc_settings.message = ed.read(cx).text().to_string();
        }
        let Some(schema) = self.grpc_state.schema.clone() else {
            self.grpc_state.phase = GrpcPhase::Failed(tr!("grpc.error_no_schema"));
            cx.notify();
            return;
        };
        let history_ctx = self.snapshot_history_context(cx);
        let (resolved, _) = self.resolve_effective_draft(self.draft(cx), cx);
        let req_settings = settings::current(cx).request.clone();
        let timeout = if resolved.grpc.timeout_ms > 0 {
            Duration::from_millis(resolved.grpc.timeout_ms)
        } else if req_settings.timeout_secs == 0 {
            DEFAULT_GRPC_TIMEOUT
        } else {
            Duration::from_secs(req_settings.timeout_secs)
        };
        let mut metadata: Vec<(String, String)> = resolved
            .headers
            .iter()
            .filter(|h| h.enabled && !h.key.trim().is_empty())
            .map(|h| (h.key.clone(), h.value.clone()))
            .collect();
        // Inject simple bearer/basic/apikey auth headers if configured via AuthEditor.
        if let Ok(http_req) = getcat_core::http::prepare(&resolved) {
            metadata = http_req.headers;
        }
        let proxy = crate::bridge::resolved_proxy(cx);
        let call_req = GrpcCallRequest {
            url: resolved.url,
            service: resolved.grpc.service.clone(),
            method: resolved.grpc.method.clone(),
            message_json: resolved.grpc.message.clone(),
            metadata,
            use_tls: resolved.grpc.use_tls,
            verify_tls: resolved
                .options
                .verify_tls
                .unwrap_or(req_settings.verify_tls),
            gzip: resolved.grpc.compression_gzip,
            timeout,
            proxy,
            custom_ca_certs: req_settings.custom_ca_certs,
            client_certs: req_settings.client_certs,
        };
        let kind = self
            .grpc_state
            .active_method_kind(&call_req.service, &call_req.method);

        let started = Instant::now();
        let detail = format!("{}/{}", call_req.service, call_req.method);
        self.grpc_state.call_gen = self.grpc_state.call_gen.wrapping_add(1);
        let generation = self.grpc_state.call_gen;
        self.grpc_state.unary = None;
        self.grpc_state.stream_items.clear();
        self.grpc_state.outgoing = None;
        self.grpc_state.response_prepared = None;
        self.grpc_state.response_synced = false;
        self.grpc_state.started_at = Some(started);
        self.grpc_state.history_ctx = None;
        self.grpc_state.history_detail = None;
        bump_activity_pulse(cx);

        if kind == GrpcMethodKind::Unary {
            self.grpc_state.phase = GrpcPhase::Invoking;
            let _ = window;
            let task = Tokio::spawn(
                cx,
                async move { grpc::invoke_unary(&schema, &call_req).await },
            );
            self.grpc_state.call_task = Some(cx.spawn(async move |this, cx| {
                let res = task.await;
                let _ = this.update(cx, |t, cx| {
                    if t.grpc_state.call_gen != generation {
                        return;
                    }
                    t.grpc_state.started_at = None;
                    match res {
                        Ok(Ok(resp)) => {
                            let ok = resp.status == GrpcStatus::OK;
                            let status_label =
                                format!("{} ({})", resp.status.name(), resp.status.0);
                            let error = (!ok).then(|| {
                                if resp.grpc_message.is_empty() {
                                    status_label.clone()
                                } else {
                                    resp.grpc_message.clone()
                                }
                            });
                            let body = (!resp.json.is_empty()).then(|| {
                                (
                                    resp.json.as_bytes(),
                                    Some("application/json".to_string()),
                                    resp.headers.clone(),
                                )
                            });
                            push_protocol_history(
                                history_ctx,
                                None,
                                Some(status_label),
                                Some(detail),
                                resp.duration_ms,
                                body,
                                error,
                                cx,
                            );
                            let body_text = if resp.json.is_empty() {
                                if resp.grpc_message.is_empty() {
                                    format!("{} ({})", resp.status.name(), resp.status.0)
                                } else {
                                    resp.grpc_message.clone()
                                }
                            } else {
                                resp.json.clone()
                            };
                            let prep =
                                prepare_result(&body_text, t.grpc_state.response_mode, false);
                            t.grpc_state.response_prepared = Some(prep);
                            t.grpc_state.response_synced = false;
                            t.grpc_state.unary = Some(resp);
                            t.grpc_state.phase = GrpcPhase::Done;
                        }
                        Ok(Err(e)) => {
                            let msg = e.to_string();
                            push_protocol_history(
                                history_ctx,
                                None,
                                None,
                                Some(detail),
                                started.elapsed().as_millis() as u64,
                                None,
                                Some(msg.clone()),
                                cx,
                            );
                            t.grpc_state.phase = GrpcPhase::Failed(msg.into());
                        }
                        Err(e) => {
                            let msg = e.to_string();
                            push_protocol_history(
                                history_ctx,
                                None,
                                None,
                                Some(detail),
                                started.elapsed().as_millis() as u64,
                                None,
                                Some(msg.clone()),
                                cx,
                            );
                            t.grpc_state.phase = GrpcPhase::Failed(msg.into());
                        }
                    }
                    bump_activity_pulse(cx);
                    cx.notify();
                });
            }));
        } else {
            self.grpc_state.history_ctx = Some(history_ctx);
            self.grpc_state.history_detail = Some(detail);
            self.grpc_state.phase = GrpcPhase::Streaming;
            let task = Tokio::spawn(cx, grpc::start_stream(schema, call_req));
            self.grpc_state.call_task = Some(cx.spawn(async move |this, cx| {
                let session = match task.await {
                    Ok(Ok(s)) => s,
                    Ok(Err(e)) => {
                        let msg: SharedString = e.to_string().into();
                        let _ = this.update(cx, |t, cx| t.grpc_fail_stream(generation, msg, cx));
                        return;
                    }
                    Err(e) => {
                        let msg: SharedString = e.to_string().into();
                        let _ = this.update(cx, |t, cx| t.grpc_fail_stream(generation, msg, cx));
                        return;
                    }
                };
                let grpc::GrpcStreamSession {
                    outgoing,
                    mut events,
                } = session;
                let attached = this
                    .update(cx, |t, _| {
                        if t.grpc_state.call_gen != generation {
                            return false;
                        }
                        t.grpc_state.outgoing = Some(outgoing);
                        true
                    })
                    .unwrap_or(false);
                if !attached {
                    return;
                }
                while let Some(ev) = events.recv().await {
                    let keep = this
                        .update(cx, |t, cx| t.grpc_apply_stream_event(generation, ev, cx))
                        .unwrap_or(false);
                    if !keep {
                        return;
                    }
                }
                let _ = this.update(cx, |t, cx| {
                    if t.grpc_state.call_gen == generation && t.grpc_state.phase.is_active() {
                        t.grpc_record_stream_history(Some("OK".into()), None, cx);
                        t.grpc_state.outgoing = None;
                        t.grpc_state.phase = GrpcPhase::Done;
                        t.grpc_state.started_at = None;
                        bump_activity_pulse(cx);
                        cx.notify();
                    }
                });
            }));
        }
        cx.notify();
    }

    fn grpc_record_stream_history(
        &mut self,
        status_label: Option<String>,
        error: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if let Some(ctx) = self.grpc_state.history_ctx.take() {
            let detail = self.grpc_state.history_detail.take();
            let duration_ms = self
                .grpc_state
                .started_at
                .map(|s| s.elapsed().as_millis() as u64)
                .unwrap_or(0);
            push_protocol_history(
                ctx,
                None,
                status_label,
                detail,
                duration_ms,
                None,
                error,
                cx,
            );
        }
    }

    fn grpc_fail_stream(&mut self, generation: u64, msg: SharedString, cx: &mut Context<Self>) {
        if self.grpc_state.call_gen != generation {
            return;
        }
        self.grpc_record_stream_history(None, Some(msg.to_string()), cx);
        self.grpc_state.outgoing = None;
        self.grpc_state.phase = GrpcPhase::Failed(msg);
        self.grpc_state.started_at = None;
        bump_activity_pulse(cx);
        cx.notify();
    }

    fn grpc_apply_stream_event(
        &mut self,
        generation: u64,
        ev: GrpcStreamEvent,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.grpc_state.call_gen != generation {
            return false;
        }
        match ev {
            GrpcStreamEvent::Opened | GrpcStreamEvent::Headers(_) => {}
            GrpcStreamEvent::Sent {
                payload_preview,
                at_ms,
            } => {
                self.grpc_state.push_stream_item(GrpcStreamItem {
                    dir: GrpcStreamDir::Sent,
                    text: payload_preview,
                    at_ms,
                });
            }
            GrpcStreamEvent::Message {
                json,
                raw_bytes,
                at_ms,
            } => {
                let text = if json.is_empty() {
                    format!("{} bytes", raw_bytes.len())
                } else {
                    json
                };
                self.grpc_state.push_stream_item(GrpcStreamItem {
                    dir: GrpcStreamDir::Received,
                    text,
                    at_ms,
                });
            }
            GrpcStreamEvent::Trailers {
                status,
                message,
                at_ms,
                ..
            } => {
                let summary = if message.is_empty() {
                    format!("Trailers: {} ({})", status.name(), status.0)
                } else {
                    format!("Trailers: {} ({}) — {message}", status.name(), status.0)
                };
                self.grpc_state.push_stream_item(GrpcStreamItem {
                    dir: GrpcStreamDir::System,
                    text: summary,
                    at_ms,
                });
                let status_label = format!("{} ({})", status.name(), status.0);
                let error = (status != GrpcStatus::OK).then(|| {
                    if message.is_empty() {
                        status_label.clone()
                    } else {
                        message.clone()
                    }
                });
                self.grpc_record_stream_history(Some(status_label), error, cx);
                self.grpc_state.outgoing = None;
                self.grpc_state.started_at = None;
                self.grpc_state.phase = if status == GrpcStatus::OK {
                    GrpcPhase::Done
                } else {
                    GrpcPhase::Failed(format!("{} ({}): {message}", status.name(), status.0).into())
                };
                bump_activity_pulse(cx);
            }
            GrpcStreamEvent::Error(e) => {
                self.grpc_record_stream_history(None, Some(e.clone()), cx);
                self.grpc_state.outgoing = None;
                self.grpc_state.started_at = None;
                self.grpc_state.phase = GrpcPhase::Failed(e.into());
                bump_activity_pulse(cx);
            }
        }
        cx.notify();
        true
    }

    pub fn grpc_stream_send(&mut self, cx: &mut Context<Self>) {
        let Some(tx) = self.grpc_state.outgoing.clone() else {
            return;
        };
        let msg = self
            .grpc_state
            .message_editor
            .as_ref()
            .map(|e| e.read(cx).text().to_string())
            .unwrap_or_else(|| self.grpc_settings.message.clone());
        let _ = tx.try_send(GrpcStreamCmd::SendJson(msg));
    }

    pub fn grpc_stream_half_close(&mut self, cx: &mut Context<Self>) {
        if let Some(tx) = &self.grpc_state.outgoing {
            let _ = tx.try_send(GrpcStreamCmd::HalfClose);
            self.grpc_state.outgoing = None;
            cx.notify();
        }
    }

    pub fn grpc_cancel(&mut self, cx: &mut Context<Self>) {
        if let Some(tx) = self.grpc_state.outgoing.take() {
            let _ = tx.try_send(GrpcStreamCmd::Cancel);
        }
        self.grpc_state.call_gen = self.grpc_state.call_gen.wrapping_add(1);
        self.grpc_state.call_task = None;
        self.grpc_state.started_at = None;
        self.grpc_state.history_ctx = None;
        self.grpc_state.history_detail = None;
        self.grpc_state.phase = GrpcPhase::Idle;
        bump_activity_pulse(cx);
        cx.notify();
    }

    pub fn grpc_reset(&mut self, cx: &mut Context<Self>) {
        self.grpc_state.reset();
        bump_activity_pulse(cx);
        cx.notify();
    }
}
