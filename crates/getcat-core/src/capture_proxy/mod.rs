//! Local pure-Rust HTTP capture proxy supporting standard HTTP forwarding (with streaming
//! responses and `RequestDraft` synthesis) and transparent HTTPS `CONNECT` tunneling.

#[cfg(test)]
mod tests;

use std::collections::{HashMap, HashSet};
use std::convert::Infallible;
use std::future::Future;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use bytes::Bytes;
use futures::StreamExt;
use http::header::{HeaderName, HeaderValue};
use http::{Method as HttpMethod, Request, Response, StatusCode};
use http_body_util::combinators::BoxBody;
use http_body_util::{BodyExt, Empty, Full, Limited, StreamBody};
use hyper::body::{Frame, Incoming};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use serde::{Deserialize, Serialize};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Notify, OwnedSemaphorePermit, Semaphore, mpsc, watch};
use tokio::task::{AbortHandle, JoinHandle};
use url::Url;

use crate::model::{AuthConfig, BodyKind, KeyValue, Method, RawFormat, RequestDraft, Ulid, now_ms};

/// Default local port for the HTTP capture proxy.
pub const DEFAULT_PROXY_PORT: u16 = 8888;
/// Default maximum bytes kept for request/response body previews.
pub const DEFAULT_MAX_PREVIEW_BYTES: usize = 64 * 1024;
/// Default maximum inbound request body size buffered before forwarding.
pub const DEFAULT_MAX_REQUEST_BODY_BYTES: usize = 16 * 1024 * 1024;
/// Default maximum request body size embedded inside [`CapturedExchange::draft`].
/// Larger or binary bodies keep a flagged summary (`draft = None`, `draft_body_omitted = true`)
/// so the UI never replays truncated or corrupted payloads.
pub const DEFAULT_MAX_DRAFT_BODY_BYTES: usize = 512 * 1024;
/// Default capacity for the bounded capture event channel.
pub const DEFAULT_EVENT_CHANNEL_CAPACITY: usize = 256;
/// Estimated bytes held by queued captures, including batches awaiting a UI update.
pub const MAX_QUEUED_BYTES: usize = 16 * 1024 * 1024;

/// Keep the charge until a capture enters history or is discarded.
#[derive(Debug)]
pub struct QueuedCapture {
    exchange: CapturedExchange,
    _permit: OwnedSemaphorePermit,
}

impl QueuedCapture {
    pub fn into_exchange(self) -> CapturedExchange {
        self.exchange
    }
}

impl std::ops::Deref for QueuedCapture {
    type Target = CapturedExchange;
    fn deref(&self) -> &Self::Target {
        &self.exchange
    }
}
/// Default grace window given to active proxy connections/tunnels on shutdown before aborting.
pub const DEFAULT_SHUTDOWN_GRACE: Duration = Duration::from_secs(2);

/// Errors raised while configuring or starting [`CaptureProxy`].
#[derive(Debug, thiserror::Error)]
pub enum CaptureProxyError {
    #[error("failed to bind capture proxy on {addr}: {source}")]
    Bind {
        addr: SocketAddr,
        #[source]
        source: std::io::Error,
    },
    #[error("failed to read local bound address: {0}")]
    LocalAddr(#[source] std::io::Error),
    #[error("failed to construct outbound HTTP client: {0}")]
    HttpClient(#[source] reqwest::Error),
}

/// Configuration for [`CaptureProxy`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaptureProxyConfig {
    /// Local port to bind on `127.0.0.1` (`0` requests an OS-assigned ephemeral port).
    pub port: u16,
    /// Maximum UTF-8 preview bytes retained in [`CapturedExchange`].
    pub max_preview_bytes: usize,
    /// Maximum request body bytes accepted from proxy clients.
    pub max_request_body_bytes: usize,
    /// Maximum request body bytes retained inside [`CapturedExchange::draft`].
    pub max_draft_body_bytes: usize,
    /// Bounded capacity of the observer event channel.
    pub event_channel_capacity: usize,
    /// Grace window for active connections/tunnels during shutdown before aborting.
    pub shutdown_grace: Duration,
    /// Whether outbound HTTPS requests (when forwarded in plain HTTP proxy form) verify TLS certs.
    pub verify_tls: bool,
    /// Timeout for upstream connect / response headers.
    pub request_timeout: Duration,
}

impl Default for CaptureProxyConfig {
    fn default() -> Self {
        Self {
            port: DEFAULT_PROXY_PORT,
            max_preview_bytes: DEFAULT_MAX_PREVIEW_BYTES,
            max_request_body_bytes: DEFAULT_MAX_REQUEST_BODY_BYTES,
            max_draft_body_bytes: DEFAULT_MAX_DRAFT_BODY_BYTES,
            event_channel_capacity: DEFAULT_EVENT_CHANNEL_CAPACITY,
            shutdown_grace: DEFAULT_SHUTDOWN_GRACE,
            verify_tls: true,
            request_timeout: Duration::from_secs(60),
        }
    }
}

/// Captured HTTP exchange or HTTPS `CONNECT` tunnel event emitted by [`CaptureProxy`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapturedExchange {
    pub id: Ulid,
    pub timestamp_ms: i64,
    pub is_connect_tunnel: bool,
    pub method: String,
    pub url: String,
    pub request_headers: Vec<(String, String)>,
    pub request_body_preview: String,
    pub status: u16,
    pub response_headers: Vec<(String, String)>,
    pub response_body_preview: String,
    pub duration_ms: u64,
    pub draft: Option<RequestDraft>,
    /// True when the request body was omitted from `draft` (oversized or binary) so the UI does
    /// not offer replaying a truncated or corrupted body.
    #[serde(default)]
    pub draft_body_omitted: bool,
    /// Actual request body length in bytes forwarded by the proxy.
    #[serde(default)]
    pub request_body_bytes: u64,
}

impl CapturedExchange {
    /// Approximate heap byte footprint of this exchange (headers, previews, and stored draft).
    pub fn estimated_bytes(&self) -> usize {
        let mut total = std::mem::size_of::<Self>()
            + self.method.len()
            + self.url.len()
            + self.request_body_preview.len()
            + self.response_body_preview.len();
        for (k, v) in &self.request_headers {
            total = total.saturating_add(k.len() + v.len() + 32);
        }
        for (k, v) in &self.response_headers {
            total = total.saturating_add(k.len() + v.len() + 32);
        }
        if let Some(draft) = &self.draft {
            total = total.saturating_add(estimate_draft_bytes(draft));
        }
        total
    }
}

fn estimate_draft_bytes(draft: &RequestDraft) -> usize {
    let mut total = std::mem::size_of::<RequestDraft>() + draft.url.len();
    for kv in &draft.params {
        total = total.saturating_add(kv.key.len() + kv.value.len() + 32);
    }
    for kv in &draft.headers {
        total = total.saturating_add(kv.key.len() + kv.value.len() + 32);
    }
    match &draft.body {
        BodyKind::None => {}
        BodyKind::Raw { text, .. } => total = total.saturating_add(text.len()),
        BodyKind::FormUrlEncoded { fields } => {
            for kv in fields {
                total = total.saturating_add(kv.key.len() + kv.value.len() + 32);
            }
        }
        BodyKind::FormData { fields } => {
            for f in fields {
                total = total.saturating_add(f.key.len() + 32);
                if let crate::model::FormValue::Text { value } = &f.value {
                    total = total.saturating_add(value.len());
                }
            }
        }
        BodyKind::Binary { path, content_type } => {
            total = total.saturating_add(
                path.as_os_str().len() + content_type.as_ref().map_or(0, String::len),
            );
        }
        BodyKind::GraphQl {
            query,
            variables,
            operation_name,
        } => {
            total = total.saturating_add(query.len() + variables.len() + operation_name.len());
        }
    }
    total
}

/// Tracks child tasks (connections, tunnels, response forwarders) so completed tasks reap
/// themselves immediately while shutdown can await drain and abort any stragglers.
#[derive(Default)]
struct TaskRegistry {
    next_id: AtomicU64,
    active: AtomicUsize,
    handles: Mutex<HashMap<u64, AbortHandle>>,
    drained: Notify,
}

impl TaskRegistry {
    fn spawn<F>(self: &Arc<Self>, fut: F)
    where
        F: Future<Output = ()> + Send + 'static,
    {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        self.active.fetch_add(1, Ordering::SeqCst);
        let reg = Arc::clone(self);
        let handle = tokio::spawn(async move {
            let _guard = TaskGuard {
                id,
                registry: Arc::clone(&reg),
            };
            fut.await;
        });
        let abort = handle.abort_handle();
        let mut map = self.handles.lock().unwrap_or_else(|e| e.into_inner());
        if !handle.is_finished() {
            map.insert(id, abort);
        }
    }

    fn active_count(&self) -> usize {
        self.active.load(Ordering::SeqCst)
    }

    fn abort_all(&self) {
        let aborts: Vec<AbortHandle> = {
            let mut map = self.handles.lock().unwrap_or_else(|e| e.into_inner());
            map.drain().map(|(_, h)| h).collect()
        };
        for h in aborts {
            h.abort();
        }
    }

    async fn wait_drained(&self) {
        loop {
            let notified = self.drained.notified();
            if self.active.load(Ordering::SeqCst) == 0 {
                return;
            }
            notified.await;
        }
    }
}

struct TaskGuard {
    id: u64,
    registry: Arc<TaskRegistry>,
}

impl Drop for TaskGuard {
    fn drop(&mut self) {
        {
            let mut map = self
                .registry
                .handles
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            map.remove(&self.id);
        }
        if self.registry.active.fetch_sub(1, Ordering::SeqCst) == 1 {
            self.registry.drained.notify_waiters();
        }
    }
}

/// Handle to a running [`CaptureProxy`]. Dropping the handle signals graceful shutdown and reaps
/// straggler tasks after `shutdown_grace`.
pub struct CaptureProxyHandle {
    pub addr: SocketAddr,
    shutdown: watch::Sender<bool>,
    join: Option<JoinHandle<()>>,
    tasks: Arc<TaskRegistry>,
    dropped_events: Arc<AtomicU64>,
    shutdown_grace: Duration,
    reaper_scheduled: bool,
}

impl CaptureProxyHandle {
    /// Local socket address the proxy is bound to.
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// Proxy URL suitable for `HTTP_PROXY` / `HTTPS_PROXY` (`http://127.0.0.1:<port>`).
    pub fn proxy_url(&self) -> String {
        format!("http://{}", self.addr)
    }

    /// Number of captured events dropped because the bounded observer channel was full.
    pub fn dropped_events(&self) -> u64 {
        self.dropped_events.load(Ordering::Relaxed)
    }

    /// Shared counter of dropped observer events (can be read without holding the handle).
    pub fn dropped_events_counter(&self) -> Arc<AtomicU64> {
        Arc::clone(&self.dropped_events)
    }

    /// Number of currently live proxy connection/tunnel/forwarder tasks.
    pub fn active_tasks(&self) -> usize {
        self.tasks.active_count()
    }

    /// Signals shutdown to the accept loop and all child tasks without blocking.
    pub fn trigger_shutdown(&mut self) {
        let _ = self.shutdown.send(true);
        if !self.reaper_scheduled {
            self.reaper_scheduled = true;
            let tasks = Arc::clone(&self.tasks);
            let grace = self.shutdown_grace;
            if let Ok(rt) = tokio::runtime::Handle::try_current() {
                rt.spawn(async move {
                    if tokio::time::timeout(grace, tasks.wait_drained())
                        .await
                        .is_err()
                    {
                        tasks.abort_all();
                    }
                });
            }
        }
    }

    /// Signals shutdown, awaits accept loop termination, gives active connections/tunnels up to
    /// `shutdown_grace` to finish, then aborts any remaining tasks and awaits full drain.
    pub async fn shutdown(mut self) {
        self.reaper_scheduled = true;
        let _ = self.shutdown.send(true);
        if let Some(join) = self.join.take() {
            let _ = join.await;
        }
        if tokio::time::timeout(self.shutdown_grace, self.tasks.wait_drained())
            .await
            .is_err()
        {
            self.tasks.abort_all();
            let _ =
                tokio::time::timeout(Duration::from_millis(500), self.tasks.wait_drained()).await;
        }
    }
}

impl Drop for CaptureProxyHandle {
    fn drop(&mut self) {
        self.trigger_shutdown();
    }
}

/// Entry point for starting a local HTTP capture proxy.
pub struct CaptureProxy;

impl CaptureProxy {
    /// Binds `127.0.0.1:<config.port>` and begins proxying and capturing traffic.
    pub async fn start(
        config: CaptureProxyConfig,
    ) -> Result<(CaptureProxyHandle, mpsc::Receiver<QueuedCapture>), CaptureProxyError> {
        // Always disable system proxy detection on the proxy's own outbound client to prevent
        // proxy loops when the user sets HTTP_PROXY to point at this server.
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .danger_accept_invalid_certs(!config.verify_tls)
            .connect_timeout(config.request_timeout)
            .build()
            .map_err(CaptureProxyError::HttpClient)?;

        let bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), config.port);
        let listener =
            TcpListener::bind(bind_addr)
                .await
                .map_err(|source| CaptureProxyError::Bind {
                    addr: bind_addr,
                    source,
                })?;
        let addr = listener
            .local_addr()
            .map_err(CaptureProxyError::LocalAddr)?;

        let channel_cap = config.event_channel_capacity.max(1);
        let shutdown_grace = config.shutdown_grace;
        let (event_tx, event_rx) = mpsc::channel(channel_cap);
        let (shutdown_tx, mut shutdown_rx) = watch::channel(false);
        let tasks = Arc::new(TaskRegistry::default());
        let dropped_events = Arc::new(AtomicU64::new(0));
        let state = Arc::new(ProxyState {
            client,
            config,
            event_tx,
            queued_bytes: Arc::new(Semaphore::new(MAX_QUEUED_BYTES)),
            dropped_events: Arc::clone(&dropped_events),
            shutdown_rx: shutdown_rx.clone(),
            tasks: Arc::clone(&tasks),
        });

        let join = tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = wait_shutdown(&mut shutdown_rx) => {
                        break;
                    }
                    accepted = listener.accept() => {
                        match accepted {
                            Ok((stream, _peer)) => {
                                let state = Arc::clone(&state);
                                let tasks = Arc::clone(&state.tasks);
                                let mut conn_shutdown = state.shutdown_rx.clone();
                                tasks.spawn(async move {
                                    let io = TokioIo::new(stream);
                                    let service = service_fn(move |req| {
                                        let state = Arc::clone(&state);
                                        async move {
                                            Ok::<_, Infallible>(handle_proxy_request(state, req).await)
                                        }
                                    });
                                    // `with_upgrades` is required for HTTP CONNECT tunneling.
                                    let conn = http1::Builder::new()
                                        .preserve_header_case(true)
                                        .title_case_headers(true)
                                        .serve_connection(io, service)
                                        .with_upgrades();
                                    tokio::pin!(conn);
                                    let res = tokio::select! {
                                        res = &mut conn => res,
                                        _ = wait_shutdown(&mut conn_shutdown) => {
                                            conn.as_mut().graceful_shutdown();
                                            conn.await
                                        }
                                    };
                                    if let Err(err) = res {
                                        tracing::debug!("capture proxy connection closed: {err}");
                                    }
                                });
                            }
                            Err(err) => {
                                tracing::warn!("capture proxy accept error: {err}");
                                tokio::select! {
                                    _ = wait_shutdown(&mut shutdown_rx) => break,
                                    _ = tokio::time::sleep(Duration::from_millis(25)) => {}
                                }
                            }
                        }
                    }
                }
            }
        });

        let handle = CaptureProxyHandle {
            addr,
            shutdown: shutdown_tx,
            join: Some(join),
            tasks,
            dropped_events,
            shutdown_grace,
            reaper_scheduled: false,
        };
        Ok((handle, event_rx))
    }
}

async fn wait_shutdown(rx: &mut watch::Receiver<bool>) {
    if *rx.borrow() {
        return;
    }
    while rx.changed().await.is_ok() {
        if *rx.borrow() {
            return;
        }
    }
}

struct ProxyState {
    client: reqwest::Client,
    config: CaptureProxyConfig,
    event_tx: mpsc::Sender<QueuedCapture>,
    queued_bytes: Arc<Semaphore>,
    dropped_events: Arc<AtomicU64>,
    shutdown_rx: watch::Receiver<bool>,
    tasks: Arc<TaskRegistry>,
}

impl ProxyState {
    fn emit_event(&self, event: CapturedExchange) {
        let bytes = u32::try_from(event.estimated_bytes()).unwrap_or(u32::MAX);
        let Ok(permit) = self.queued_bytes.clone().try_acquire_many_owned(bytes) else {
            self.dropped_events.fetch_add(1, Ordering::Relaxed);
            return;
        };
        if let Err(mpsc::error::TrySendError::Full(_)) = self.event_tx.try_send(QueuedCapture {
            exchange: event,
            _permit: permit,
        }) {
            self.dropped_events.fetch_add(1, Ordering::Relaxed);
        }
    }
}

type ProxyBody = BoxBody<Bytes, std::io::Error>;

fn empty_body() -> ProxyBody {
    Empty::<Bytes>::new()
        .map_err(|never| match never {})
        .boxed()
}

fn full_body(bytes: impl Into<Bytes>) -> ProxyBody {
    Full::new(bytes.into())
        .map_err(|never| match never {})
        .boxed()
}

fn error_response(status: StatusCode, message: &str) -> Response<ProxyBody> {
    Response::builder()
        .status(status)
        .header("Content-Type", "text/plain; charset=utf-8")
        .body(full_body(message.as_bytes().to_vec()))
        .unwrap_or_else(|_| Response::new(empty_body()))
}

struct ChannelBodyStream {
    rx: mpsc::Receiver<Result<Frame<Bytes>, std::io::Error>>,
}

impl futures::Stream for ChannelBodyStream {
    type Item = Result<Frame<Bytes>, std::io::Error>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.rx.poll_recv(cx)
    }
}

async fn handle_proxy_request(
    state: Arc<ProxyState>,
    req: Request<Incoming>,
) -> Response<ProxyBody> {
    if *req.method() == HttpMethod::CONNECT {
        handle_connect_tunnel(state, req).await
    } else {
        handle_http_forward(state, req).await
    }
}

async fn handle_connect_tunnel(
    state: Arc<ProxyState>,
    req: Request<Incoming>,
) -> Response<ProxyBody> {
    let started = Instant::now();
    let timestamp_ms = now_ms();
    let target = req
        .uri()
        .authority()
        .map(|a| a.as_str().to_string())
        .or_else(|| {
            let s = req.uri().to_string();
            (!s.trim().is_empty()).then_some(s)
        });

    let Some(target) = target else {
        return error_response(StatusCode::BAD_REQUEST, "missing CONNECT target authority");
    };

    let request_headers = collect_clean_headers(req.headers(), true);

    let connect_res =
        tokio::time::timeout(state.config.request_timeout, TcpStream::connect(&target)).await;
    let mut upstream = match connect_res {
        Ok(Ok(stream)) => stream,
        Ok(Err(err)) => {
            let msg = format!("CONNECT upstream error: {err}");
            state.emit_event(CapturedExchange {
                id: Ulid::generate(),
                timestamp_ms,
                is_connect_tunnel: true,
                method: "CONNECT".to_string(),
                url: target,
                request_headers,
                request_body_preview: String::new(),
                status: StatusCode::BAD_GATEWAY.as_u16(),
                response_headers: Vec::new(),
                response_body_preview: msg.clone(),
                duration_ms: started.elapsed().as_millis() as u64,
                draft: None,
                draft_body_omitted: false,
                request_body_bytes: 0,
            });
            return error_response(StatusCode::BAD_GATEWAY, &msg);
        }
        Err(_) => {
            let msg = "CONNECT upstream timed out".to_string();
            state.emit_event(CapturedExchange {
                id: Ulid::generate(),
                timestamp_ms,
                is_connect_tunnel: true,
                method: "CONNECT".to_string(),
                url: target,
                request_headers,
                request_body_preview: String::new(),
                status: StatusCode::GATEWAY_TIMEOUT.as_u16(),
                response_headers: Vec::new(),
                response_body_preview: msg.clone(),
                duration_ms: started.elapsed().as_millis() as u64,
                draft: None,
                draft_body_omitted: false,
                request_body_bytes: 0,
            });
            return error_response(StatusCode::GATEWAY_TIMEOUT, &msg);
        }
    };

    let state_for_tunnel = Arc::clone(&state);
    let mut shutdown_rx = state.shutdown_rx.clone();
    state.tasks.spawn(async move {
        let status = tokio::select! {
            res = async {
                match hyper::upgrade::on(req).await {
                    Ok(upgraded) => {
                        let mut client_io = TokioIo::new(upgraded);
                        let _ = tokio::io::copy_bidirectional(&mut client_io, &mut upstream).await;
                        StatusCode::OK.as_u16()
                    }
                    Err(err) => {
                        tracing::debug!("CONNECT upgrade failed for {target}: {err}");
                        StatusCode::BAD_GATEWAY.as_u16()
                    }
                }
            } => res,
            _ = wait_shutdown(&mut shutdown_rx) => StatusCode::OK.as_u16(),
        };
        state_for_tunnel.emit_event(CapturedExchange {
            id: Ulid::generate(),
            timestamp_ms,
            is_connect_tunnel: true,
            method: "CONNECT".to_string(),
            url: target,
            request_headers,
            request_body_preview: String::new(),
            status,
            response_headers: Vec::new(),
            response_body_preview: String::new(),
            duration_ms: started.elapsed().as_millis() as u64,
            draft: None,
            draft_body_omitted: false,
            request_body_bytes: 0,
        });
    });

    Response::builder()
        .status(StatusCode::OK)
        .body(empty_body())
        .unwrap_or_else(|_| Response::new(empty_body()))
}

async fn handle_http_forward(
    state: Arc<ProxyState>,
    req: Request<Incoming>,
) -> Response<ProxyBody> {
    let started = Instant::now();
    let timestamp_ms = now_ms();
    let method_str = req.method().as_str().to_string();

    let Some(target_url) = resolve_target_url(&req) else {
        return error_response(
            StatusCode::BAD_REQUEST,
            "missing target URL or Host header in proxy request",
        );
    };

    let cleaned_headers = collect_clean_headers(req.headers(), false);

    let limited = Limited::new(req.into_body(), state.config.max_request_body_bytes);
    let req_body_bytes = match limited.collect().await {
        Ok(collected) => collected.to_bytes(),
        Err(err) => {
            return error_response(
                StatusCode::PAYLOAD_TOO_LARGE,
                &format!("request body read failed or exceeded limit: {err}"),
            );
        }
    };

    let request_body_bytes = req_body_bytes.len() as u64;
    let request_body_preview = format_preview(&req_body_bytes, state.config.max_preview_bytes);
    let (draft, draft_body_omitted) = build_captured_draft(
        &method_str,
        &target_url,
        &cleaned_headers,
        &req_body_bytes,
        state.config.max_draft_body_bytes,
    );

    let outbound_method = match reqwest::Method::from_bytes(method_str.as_bytes()) {
        Ok(m) => m,
        Err(_) => {
            return error_response(StatusCode::BAD_REQUEST, "unsupported HTTP method");
        }
    };

    let mut outbound = state
        .client
        .request(outbound_method, &target_url)
        .timeout(state.config.request_timeout);

    for (name, value) in &cleaned_headers {
        if name.eq_ignore_ascii_case("host") || name.eq_ignore_ascii_case("content-length") {
            continue;
        }
        if let (Ok(hn), Ok(hv)) = (
            reqwest::header::HeaderName::from_bytes(name.as_bytes()),
            reqwest::header::HeaderValue::from_str(value),
        ) {
            outbound = outbound.header(hn, hv);
        }
    }
    if !req_body_bytes.is_empty() {
        outbound = outbound.body(req_body_bytes);
    }

    let upstream_resp = match outbound.send().await {
        Ok(resp) => resp,
        Err(err) => {
            let msg = format!("upstream request failed: {err}");
            state.emit_event(CapturedExchange {
                id: Ulid::generate(),
                timestamp_ms,
                is_connect_tunnel: false,
                method: method_str,
                url: target_url,
                request_headers: cleaned_headers,
                request_body_preview,
                status: StatusCode::BAD_GATEWAY.as_u16(),
                response_headers: Vec::new(),
                response_body_preview: msg.clone(),
                duration_ms: started.elapsed().as_millis() as u64,
                draft,
                draft_body_omitted,
                request_body_bytes,
            });
            return error_response(StatusCode::BAD_GATEWAY, &msg);
        }
    };

    let status_code = upstream_resp.status().as_u16();
    let hyper_status = StatusCode::from_u16(status_code).unwrap_or(StatusCode::BAD_GATEWAY);
    let response_headers = collect_clean_headers(upstream_resp.headers(), false);

    let mut resp_builder = Response::builder().status(hyper_status);
    for (name, value) in &response_headers {
        if name.eq_ignore_ascii_case("content-length") {
            continue;
        }
        if let (Ok(hn), Ok(hv)) = (
            HeaderName::from_bytes(name.as_bytes()),
            HeaderValue::from_str(value),
        ) {
            resp_builder = resp_builder.header(hn, hv);
        }
    }

    let (chunk_tx, chunk_rx) = mpsc::channel::<Result<Frame<Bytes>, std::io::Error>>(16);
    let max_preview = state.config.max_preview_bytes;
    let state_for_stream = Arc::clone(&state);
    let mut shutdown_rx = state.shutdown_rx.clone();

    state.tasks.spawn(async move {
        let mut stream = upstream_resp.bytes_stream();
        let mut preview_buf: Vec<u8> = Vec::new();

        loop {
            let next_item = tokio::select! {
                item = stream.next() => item,
                _ = wait_shutdown(&mut shutdown_rx) => None,
            };
            let Some(item) = next_item else {
                break;
            };
            match item {
                Ok(chunk) => {
                    if preview_buf.len() < max_preview {
                        let remaining = max_preview - preview_buf.len();
                        let take = remaining.min(chunk.len());
                        preview_buf.extend_from_slice(&chunk[..take]);
                    }
                    if chunk_tx.send(Ok(Frame::data(chunk))).await.is_err() {
                        break;
                    }
                }
                Err(err) => {
                    let _ = chunk_tx.send(Err(std::io::Error::other(err))).await;
                    break;
                }
            }
        }

        let response_body_preview = format_preview(&preview_buf, max_preview);
        state_for_stream.emit_event(CapturedExchange {
            id: Ulid::generate(),
            timestamp_ms,
            is_connect_tunnel: false,
            method: method_str,
            url: target_url,
            request_headers: cleaned_headers,
            request_body_preview,
            status: status_code,
            response_headers,
            response_body_preview,
            duration_ms: started.elapsed().as_millis() as u64,
            draft,
            draft_body_omitted,
            request_body_bytes,
        });
    });

    let body = BodyExt::boxed(StreamBody::new(ChannelBodyStream { rx: chunk_rx }));
    resp_builder
        .body(body)
        .unwrap_or_else(|_| Response::new(empty_body()))
}

fn resolve_target_url(req: &Request<Incoming>) -> Option<String> {
    let uri = req.uri();
    if uri.scheme().is_some() && uri.authority().is_some() {
        return Some(uri.to_string());
    }
    let host = req.headers().get(http::header::HOST)?.to_str().ok()?.trim();
    if host.is_empty() {
        return None;
    }
    let path_and_query = uri.path_and_query().map(|pq| pq.as_str()).unwrap_or("/");
    Some(format!("http://{host}{path_and_query}"))
}

/// Strips RFC 9110 hop-by-hop headers (including all `Proxy-*` headers and headers nominated by
/// `Connection`) and returns the surviving headers as `(name, value)` pairs.
pub fn collect_clean_headers(headers: &http::HeaderMap, keep_host: bool) -> Vec<(String, String)> {
    let mut nominated: HashSet<String> = HashSet::new();
    for val in headers.get_all(http::header::CONNECTION) {
        if let Ok(s) = val.to_str() {
            for token in s.split(',').map(str::trim).filter(|t| !t.is_empty()) {
                nominated.insert(token.to_ascii_lowercase());
            }
        }
    }

    let mut out = Vec::with_capacity(headers.len());
    for (name, value) in headers {
        let lower = name.as_str().to_ascii_lowercase();
        if is_hop_by_hop_header(&lower) || nominated.contains(&lower) {
            continue;
        }
        if !keep_host && lower == "host" {
            continue;
        }
        if let Ok(val_str) = value.to_str() {
            out.push((name.as_str().to_string(), val_str.to_string()));
        }
    }
    out
}

fn is_hop_by_hop_header(lower_name: &str) -> bool {
    lower_name.starts_with("proxy-")
        || matches!(
            lower_name,
            "connection" | "keep-alive" | "te" | "trailers" | "transfer-encoding" | "upgrade"
        )
}

/// Builds a [`RequestDraft`] when the captured body fits within `max_draft_body_bytes` and is
/// valid text/form data; otherwise omits the draft (`(None, true)`) so callers retain a flagged
/// summary without risking truncated or binary-corrupted replay.
fn build_captured_draft(
    method_str: &str,
    target_url: &str,
    cleaned_headers: &[(String, String)],
    body_bytes: &[u8],
    max_draft_body_bytes: usize,
) -> (Option<RequestDraft>, bool) {
    if !body_bytes.is_empty()
        && (body_bytes.len() > max_draft_body_bytes || is_binary_body(body_bytes, cleaned_headers))
    {
        return (None, true);
    }
    (
        Some(build_request_draft(
            method_str,
            target_url,
            cleaned_headers,
            body_bytes,
        )),
        false,
    )
}

fn is_binary_body(body_bytes: &[u8], headers: &[(String, String)]) -> bool {
    let mime = headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("content-type"))
        .map(|(_, v)| {
            v.split(';')
                .next()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase()
        })
        .unwrap_or_default();
    if mime.starts_with("image/")
        || mime.starts_with("audio/")
        || mime.starts_with("video/")
        || matches!(
            mime.as_str(),
            "application/octet-stream"
                | "application/pdf"
                | "application/zip"
                | "application/gzip"
                | "application/protobuf"
                | "application/grpc"
                | "multipart/form-data"
        )
    {
        return true;
    }
    body_bytes.contains(&0) || std::str::from_utf8(body_bytes).is_err()
}

/// Builds a ready-to-save [`RequestDraft`] from a captured HTTP proxy request, splitting query
/// parameters into `params` and stripping hop-by-hop / framing headers.
pub fn build_request_draft(
    method_str: &str,
    target_url: &str,
    cleaned_headers: &[(String, String)],
    body_bytes: &[u8],
) -> RequestDraft {
    let method = Method::parse(method_str).unwrap_or(Method::Get);

    let (base_url, params) = match Url::parse(target_url) {
        Ok(mut parsed) => {
            let params: Vec<KeyValue> = parsed
                .query_pairs()
                .map(|(k, v)| KeyValue::new(k.into_owned(), v.into_owned()))
                .collect();
            parsed.set_query(None);
            (parsed.to_string(), params)
        }
        Err(_) => (target_url.to_string(), Vec::new()),
    };

    let headers: Vec<KeyValue> = cleaned_headers
        .iter()
        .filter(|(k, _)| {
            let lower = k.trim().to_ascii_lowercase();
            !lower.is_empty()
                && !lower.starts_with(':')
                && lower != "host"
                && lower != "content-length"
                && !is_hop_by_hop_header(&lower)
        })
        .map(|(k, v)| KeyValue::new(k, v))
        .collect();

    let body = build_draft_body(body_bytes, &headers);

    RequestDraft {
        method,
        url: base_url,
        params,
        headers,
        auth: AuthConfig::Inherit,
        body,
        ..RequestDraft::default()
    }
}

fn build_draft_body(body_bytes: &[u8], headers: &[KeyValue]) -> BodyKind {
    if body_bytes.is_empty() {
        return BodyKind::None;
    }

    let mime = headers
        .iter()
        .find(|h| h.key.eq_ignore_ascii_case("content-type"))
        .map(|h| {
            h.value
                .split(';')
                .next()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase()
        })
        .unwrap_or_default();

    if mime == "application/x-www-form-urlencoded" {
        let fields = url::form_urlencoded::parse(body_bytes)
            .map(|(k, v)| KeyValue::new(k.into_owned(), v.into_owned()))
            .collect();
        return BodyKind::FormUrlEncoded { fields };
    }

    let text = String::from_utf8_lossy(body_bytes).into_owned();
    let format = if mime == "application/json" || mime.ends_with("+json") {
        RawFormat::Json
    } else if mime == "application/xml" || mime == "text/xml" || mime.ends_with("+xml") {
        RawFormat::Xml
    } else {
        RawFormat::Text
    };

    BodyKind::Raw { format, text }
}

fn format_preview(bytes: &[u8], max_bytes: usize) -> String {
    if bytes.is_empty() || max_bytes == 0 {
        return String::new();
    }
    let mut end = bytes.len().min(max_bytes);
    if end < bytes.len() {
        // Avoid splitting a multi-byte UTF-8 sequence when truncating text previews.
        let mut back = 0;
        while end > 0 && back < 4 && (bytes[end] & 0xC0) == 0x80 {
            end -= 1;
            back += 1;
        }
    }
    String::from_utf8_lossy(&bytes[..end]).into_owned()
}
