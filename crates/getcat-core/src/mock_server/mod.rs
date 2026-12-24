//! Local pure-Rust HTTP/1.1 mock server driven by saved GetCat requests and response examples.

pub mod router;
#[cfg(test)]
mod tests;

use std::convert::Infallible;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};

use bytes::Bytes;
use http::header::{
    ACCESS_CONTROL_ALLOW_HEADERS, ACCESS_CONTROL_ALLOW_METHODS, ACCESS_CONTROL_ALLOW_ORIGIN,
    ACCESS_CONTROL_MAX_AGE, HeaderName, HeaderValue,
};
use http::{Method as HttpMethod, Request, Response, StatusCode};
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use serde::{Deserialize, Serialize};
use tokio::net::TcpListener;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;

use crate::model::{Ulid, now_ms};

pub use router::{MockRoute, MockRouter, PathSegment, RenderedMockResponse, RequestOverlay};

/// Default local port for the mock server.
pub const DEFAULT_MOCK_PORT: u16 = 8787;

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
}

impl Default for MockServerConfig {
    fn default() -> Self {
        Self {
            port: DEFAULT_MOCK_PORT,
            cors: true,
            delay_ms: 0,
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

/// Handle to a running [`MockServer`]. Dropping the handle signals graceful shutdown.
pub struct MockServerHandle {
    pub addr: SocketAddr,
    shutdown: Option<oneshot::Sender<()>>,
    join: Option<JoinHandle<()>>,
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

    /// Signals the accept loop to stop without waiting for task completion.
    pub fn trigger_shutdown(&mut self) {
        if let Some(tx) = self.shutdown.take() {
            let _ = tx.send(());
        }
    }

    /// Signals the accept loop to stop and awaits its termination.
    pub async fn shutdown(mut self) {
        self.trigger_shutdown();
        if let Some(join) = self.join.take() {
            let _ = join.await;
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
    ) -> Result<(MockServerHandle, mpsc::UnboundedReceiver<MockHitEvent>), MockServerError> {
        let bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), config.port);
        let listener =
            TcpListener::bind(bind_addr)
                .await
                .map_err(|source| MockServerError::Bind {
                    addr: bind_addr,
                    source,
                })?;
        let addr = listener.local_addr().map_err(MockServerError::LocalAddr)?;

        let (event_tx, event_rx) = mpsc::unbounded_channel();
        let (shutdown_tx, mut shutdown_rx) = oneshot::channel();
        let state = Arc::new(ServerState {
            router,
            config,
            event_tx,
        });

        let join = tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = &mut shutdown_rx => {
                        break;
                    }
                    accepted = listener.accept() => {
                        match accepted {
                            Ok((stream, _peer)) => {
                                let state = Arc::clone(&state);
                                tokio::spawn(async move {
                                    let io = TokioIo::new(stream);
                                    let service = service_fn(move |req| {
                                        let state = Arc::clone(&state);
                                        async move { Ok::<_, Infallible>(serve_request(state, req).await) }
                                    });
                                    if let Err(err) = http1::Builder::new()
                                        .serve_connection(io, service)
                                        .await
                                    {
                                        tracing::debug!("mock server connection closed: {err}");
                                    }
                                });
                            }
                            Err(err) => {
                                tracing::warn!("mock server accept error: {err}");
                                tokio::time::sleep(Duration::from_millis(25)).await;
                            }
                        }
                    }
                }
            }
        });

        let handle = MockServerHandle {
            addr,
            shutdown: Some(shutdown_tx),
            join: Some(join),
        };
        Ok((handle, event_rx))
    }
}

struct ServerState {
    router: MockRouter,
    config: MockServerConfig,
    event_tx: mpsc::UnboundedSender<MockHitEvent>,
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

    // Drain incoming request body cleanly so HTTP/1.1 keep-alive connections stay synchronized.
    let _ = req.into_body().collect().await;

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

        let _ = state.event_tx.send(MockHitEvent {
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

    let _ = state.event_tx.send(MockHitEvent {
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
