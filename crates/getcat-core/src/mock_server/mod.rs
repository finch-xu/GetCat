//! Local pure-Rust HTTP/1.1 mock server driven by saved GetCat requests and response examples.

pub mod router;
#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::convert::Infallible;
use std::future::Future;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bytes::Bytes;
use http::header::{
    ACCESS_CONTROL_ALLOW_HEADERS, ACCESS_CONTROL_ALLOW_METHODS, ACCESS_CONTROL_ALLOW_ORIGIN,
    ACCESS_CONTROL_MAX_AGE, HeaderName, HeaderValue,
};
use http::{Method as HttpMethod, Request, Response, StatusCode};
use http_body_util::{BodyExt, Full, Limited};
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use serde::{Deserialize, Serialize};
use tokio::net::TcpListener;
use tokio::sync::{Notify, mpsc, watch};
use tokio::task::{AbortHandle, JoinHandle};

use crate::model::{Ulid, now_ms};

pub use router::{MockRoute, MockRouter, PathSegment, RenderedMockResponse, RequestOverlay};

/// Default local port for the mock server.
pub const DEFAULT_MOCK_PORT: u16 = 8787;
/// Default maximum inbound request body size drained by the mock server.
pub const DEFAULT_MAX_REQUEST_BODY_BYTES: usize = 16 * 1024 * 1024;
/// Default capacity of the bounded hit-log observer channel.
pub const DEFAULT_EVENT_CHANNEL_CAPACITY: usize = 256;
/// Default grace window given to active mock connections during shutdown before aborting.
pub const DEFAULT_SHUTDOWN_GRACE: Duration = Duration::from_secs(2);

/// Errors raised while binding or running the local mock server.
#[derive(Debug, thiserror::Error)]
pub enum MockServerError {
    #[error("failed to bind mock server on {addr}: {source}")]
    Bind {
        addr: SocketAddr,
        #[source]
        source: std::io::Error,
    },
    #[error("failed to read local bound address: {0}")]
    LocalAddr(#[source] std::io::Error),
}

/// Configuration for [`MockServer`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MockServerConfig {
    /// Local port to bind on `127.0.0.1` (`0` requests an OS-assigned ephemeral port).
    pub port: u16,
    /// When `true` (default), adds permissive CORS headers and answers `OPTIONS` preflights with
    /// `204 No Content`.
    pub cors: bool,
    /// Optional fixed response latency in milliseconds.
    pub delay_ms: u64,
    /// Maximum inbound request body bytes drained per request.
    pub max_request_body_bytes: usize,
    /// Bounded capacity of the observer hit-log channel.
    pub event_channel_capacity: usize,
    /// Grace window for active connections during shutdown before aborting.
    pub shutdown_grace: Duration,
}

impl Default for MockServerConfig {
    fn default() -> Self {
        Self {
            port: DEFAULT_MOCK_PORT,
            cors: true,
            delay_ms: 0,
            max_request_body_bytes: DEFAULT_MAX_REQUEST_BODY_BYTES,
            event_channel_capacity: DEFAULT_EVENT_CHANNEL_CAPACITY,
            shutdown_grace: DEFAULT_SHUTDOWN_GRACE,
        }
    }
}

/// Telemetry event emitted for every HTTP request served by [`MockServer`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MockHitEvent {
    pub id: Ulid,
    pub timestamp_ms: i64,
    pub method: String,
    pub path: String,
    pub status: u16,
    pub matched_request_name: Option<String>,
    pub duration_ms: u64,
}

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

/// Handle to a running [`MockServer`]. Dropping the handle signals graceful shutdown.
pub struct MockServerHandle {
    pub addr: SocketAddr,
    shutdown: watch::Sender<bool>,
    join: Option<JoinHandle<()>>,
    tasks: Arc<TaskRegistry>,
    dropped_events: Arc<AtomicU64>,
    shutdown_grace: Duration,
    reaper_scheduled: bool,
}

impl MockServerHandle {
    /// Local socket address the server is bound to.
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// Base HTTP URL (`http://127.0.0.1:<port>`).
    pub fn url(&self) -> String {
        format!("http://{}", self.addr)
    }

    /// Number of hit events dropped because the bounded observer channel was full.
    pub fn dropped_events(&self) -> u64 {
        self.dropped_events.load(Ordering::Relaxed)
    }

    /// Shared counter of dropped observer events.
    pub fn dropped_events_counter(&self) -> Arc<AtomicU64> {
        Arc::clone(&self.dropped_events)
    }

    /// Number of currently live mock server connection tasks.
    pub fn active_tasks(&self) -> usize {
        self.tasks.active_count()
    }

    /// Signals shutdown to the accept loop and all connection tasks without blocking.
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

    /// Signals shutdown, awaits accept loop termination, allows active requests up to
    /// `shutdown_grace` to complete, then aborts remaining connections and waits for drain.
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

impl Drop for MockServerHandle {
    fn drop(&mut self) {
        self.trigger_shutdown();
    }
}

/// Entry point for starting a local HTTP/1.1 mock server.
pub struct MockServer;

impl MockServer {
    /// Binds `127.0.0.1:<config.port>` and begins serving mock routes immediately.
    pub async fn start(
        config: MockServerConfig,
        router: MockRouter,
    ) -> Result<(MockServerHandle, mpsc::Receiver<MockHitEvent>), MockServerError> {
        let bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), config.port);
        let listener =
            TcpListener::bind(bind_addr)
                .await
                .map_err(|source| MockServerError::Bind {
                    addr: bind_addr,
                    source,
                })?;
        let addr = listener.local_addr().map_err(MockServerError::LocalAddr)?;

        let channel_cap = config.event_channel_capacity.max(1);
        let shutdown_grace = config.shutdown_grace;
        let (event_tx, event_rx) = mpsc::channel(channel_cap);
        let (shutdown_tx, mut shutdown_rx) = watch::channel(false);
        let tasks = Arc::new(TaskRegistry::default());
        let dropped_events = Arc::new(AtomicU64::new(0));
        let state = Arc::new(ServerState {
            router,
            config,
            event_tx,
            dropped_events: Arc::clone(&dropped_events),
        });

        let tasks_for_accept = Arc::clone(&tasks);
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
                                let mut conn_shutdown = shutdown_rx.clone();
                                tasks_for_accept.spawn(async move {
                                    let io = TokioIo::new(stream);
                                    let service = service_fn(move |req| {
                                        let state = Arc::clone(&state);
                                        async move { Ok::<_, Infallible>(serve_request(state, req).await) }
                                    });
                                    let conn = http1::Builder::new().serve_connection(io, service);
                                    tokio::pin!(conn);
                                    let res = tokio::select! {
                                        res = &mut conn => res,
                                        _ = wait_shutdown(&mut conn_shutdown) => {
                                            conn.as_mut().graceful_shutdown();
                                            conn.await
                                        }
                                    };
                                    if let Err(err) = res {
                                        tracing::debug!("mock server connection closed: {err}");
                                    }
                                });
                            }
                            Err(err) => {
                                tracing::warn!("mock server accept error: {err}");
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

        let handle = MockServerHandle {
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

struct ServerState {
    router: MockRouter,
    config: MockServerConfig,
    event_tx: mpsc::Sender<MockHitEvent>,
    dropped_events: Arc<AtomicU64>,
}

impl ServerState {
    fn emit_hit(&self, hit: MockHitEvent) {
        if let Err(mpsc::error::TrySendError::Full(_)) = self.event_tx.try_send(hit) {
            self.dropped_events.fetch_add(1, Ordering::Relaxed);
        }
    }
}

async fn serve_request(state: Arc<ServerState>, req: Request<Incoming>) -> Response<Full<Bytes>> {
    let started = Instant::now();
    let timestamp_ms = now_ms();
    let method_str = req.method().as_str().to_string();
    let path = req.uri().path().to_string();
    let query = req.uri().query().map(str::to_string);
    let req_headers: Vec<(String, String)> = req
        .headers()
        .iter()
        .filter_map(|(k, v)| {
            v.to_str()
                .ok()
                .map(|val| (k.as_str().to_string(), val.to_string()))
        })
        .collect();

    let is_cors_preflight = state.config.cors
        && *req.method() == HttpMethod::OPTIONS
        && (req.headers().contains_key("access-control-request-method")
            || state.router.match_route(&method_str, &path).is_none());

    // Drain incoming request body up to `max_request_body_bytes` so HTTP/1.1 keep-alive
    // connections stay synchronized without allowing unbounded memory growth.
    if Limited::new(req.into_body(), state.config.max_request_body_bytes)
        .collect()
        .await
        .is_err()
    {
        state.emit_hit(MockHitEvent {
            id: Ulid::generate(),
            timestamp_ms,
            method: method_str,
            path,
            status: StatusCode::PAYLOAD_TOO_LARGE.as_u16(),
            matched_request_name: None,
            duration_ms: started.elapsed().as_millis() as u64,
        });
        return Response::builder()
            .status(StatusCode::PAYLOAD_TOO_LARGE)
            .body(Full::new(Bytes::from_static(b"request body too large")))
            .unwrap_or_else(|_| Response::new(Full::new(Bytes::new())));
    }

    if state.config.delay_ms > 0 {
        tokio::time::sleep(Duration::from_millis(state.config.delay_ms)).await;
    }

    if is_cors_preflight {
        let requested_headers = req_headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("access-control-request-headers"))
            .map(|(_, v)| v.as_str())
            .filter(|v| !v.trim().is_empty())
            .unwrap_or("*");

        let mut builder = Response::builder().status(StatusCode::NO_CONTENT);
        builder = builder
            .header(ACCESS_CONTROL_ALLOW_ORIGIN, "*")
            .header(
                ACCESS_CONTROL_ALLOW_METHODS,
                "GET, POST, PUT, PATCH, DELETE, HEAD, OPTIONS",
            )
            .header(ACCESS_CONTROL_ALLOW_HEADERS, requested_headers)
            .header(ACCESS_CONTROL_MAX_AGE, "86400");

        let response = builder
            .body(Full::new(Bytes::new()))
            .unwrap_or_else(|_| Response::new(Full::new(Bytes::new())));

        state.emit_hit(MockHitEvent {
            id: Ulid::generate(),
            timestamp_ms,
            method: method_str,
            path,
            status: StatusCode::NO_CONTENT.as_u16(),
            matched_request_name: None,
            duration_ms: started.elapsed().as_millis() as u64,
        });
        return response;
    }

    let rendered = state
        .router
        .handle_request(&method_str, &path, query.as_deref(), &req_headers);

    let status = StatusCode::from_u16(rendered.status).unwrap_or(StatusCode::OK);
    let mut builder = Response::builder().status(status);
    let mut has_allow_origin = false;

    for (name, value) in &rendered.headers {
        if let (Ok(header_name), Ok(header_val)) = (
            HeaderName::from_bytes(name.as_bytes()),
            HeaderValue::from_str(value),
        ) {
            if header_name == ACCESS_CONTROL_ALLOW_ORIGIN {
                has_allow_origin = true;
            }
            builder = builder.header(header_name, header_val);
        }
    }

    if state.config.cors && !has_allow_origin {
        builder = builder.header(ACCESS_CONTROL_ALLOW_ORIGIN, "*");
    }

    let body_bytes = if method_str.eq_ignore_ascii_case("HEAD") {
        Bytes::new()
    } else {
        Bytes::from(rendered.body)
    };

    let response = builder
        .body(Full::new(body_bytes))
        .unwrap_or_else(|_| Response::new(Full::new(Bytes::new())));

    state.emit_hit(MockHitEvent {
        id: Ulid::generate(),
        timestamp_ms,
        method: method_str,
        path,
        status: status.as_u16(),
        matched_request_name: rendered.matched_request_name,
        duration_ms: started.elapsed().as_millis() as u64,
    });

    response
}
