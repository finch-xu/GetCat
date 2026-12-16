//! Legacy HTTP+SSE (2024-11-05) dual-channel MCP transport:
//! `GET` long-lived SSE stream receives `event: endpoint` and async JSON-RPC responses,
//! while `POST` sends JSON-RPC requests and notifications.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures::StreamExt;
use serde_json::{Value, json};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

use super::{
    ACCEPT, LEGACY_SSE_VERSION, McpCallError, McpError, McpOutcome, build_request_body,
    client_info, extract_result, http_error, is_matching_response, is_notification, rpc_error,
};

const ENDPOINT_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_BUFFERED_NOTIFICATIONS: usize = 500;

type PendingTx = oneshot::Sender<Result<(Value, Vec<Value>), McpError>>;

#[derive(Default)]
struct LegacyRouterState {
    pending: HashMap<u64, PendingTx>,
    notifications: Vec<Value>,
    closed_error: Option<String>,
}

struct LegacySseSession {
    post_endpoint: String,
    protocol_version: String,
    router: Arc<Mutex<LegacyRouterState>>,
    reader_task: JoinHandle<()>,
}

impl Drop for LegacySseSession {
    fn drop(&mut self) {
        self.reader_task.abort();
    }
}

struct PendingGuard {
    id: u64,
    router: Arc<Mutex<LegacyRouterState>>,
    armed: bool,
}

impl PendingGuard {
    fn disarm(mut self) {
        self.armed = false;
    }
}

impl Drop for PendingGuard {
    fn drop(&mut self) {
        if self.armed
            && let Ok(mut st) = self.router.lock()
        {
            st.pending.remove(&self.id);
        }
    }
}

pub struct LegacySseTransport {
    http: reqwest::Client,
    sse_url: String,
    headers: Vec<(String, String)>,
    session: Option<LegacySseSession>,
}

impl LegacySseTransport {
    pub fn new(
        http: reqwest::Client,
        sse_url: impl Into<String>,
        headers: Vec<(String, String)>,
    ) -> Self {
        Self {
            http,
            sse_url: sse_url.into(),
            headers,
            session: None,
        }
    }

    pub fn negotiated_protocol(&self) -> Option<&str> {
        self.session.as_ref().map(|s| s.protocol_version.as_str())
    }

    pub async fn initialize(
        &mut self,
        init_id: u64,
    ) -> Result<(Option<Value>, Option<String>), McpError> {
        self.close().await;

        let base_url = url::Url::parse(self.sse_url.trim())
            .map_err(|e| McpError::InvalidUrl(format!("{}: {e}", self.sse_url)))?;

        let mut req = self.http.get(base_url.as_str());
        for (k, v) in &self.headers {
            if k.eq_ignore_ascii_case("accept") || k.eq_ignore_ascii_case("content-type") {
                continue;
            }
            req = req.header(k.as_str(), v.as_str());
        }
        req = req.header("Accept", "text/event-stream");

        let resp = req
            .send()
            .await
            .map_err(|e| McpError::Transport(e.to_string()))?;
        let status = resp.status().as_u16();
        let is_sse = crate::sse::is_sse(
            resp.headers()
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok()),
        );
        if !(200..300).contains(&status) {
            let bytes = resp
                .bytes()
                .await
                .map_err(|e| McpError::Transport(e.to_string()))?;
            return Err(http_error(status, &bytes));
        }
        if !is_sse {
            return Err(McpError::InvalidResponse(
                "Legacy SSE endpoint did not return text/event-stream".into(),
            ));
        }

        let (endpoint_tx, endpoint_rx) = oneshot::channel::<Result<String, McpError>>();
        let router = Arc::new(Mutex::new(LegacyRouterState::default()));
        let reader_task = tokio::spawn(run_sse_reader(
            resp,
            base_url,
            Some(endpoint_tx),
            router.clone(),
        ));

        let post_endpoint = match tokio::time::timeout(ENDPOINT_TIMEOUT, endpoint_rx).await {
            Ok(Ok(Ok(ep))) => ep,
            Ok(Ok(Err(e))) => {
                reader_task.abort();
                return Err(e);
            }
            Ok(Err(_)) => {
                reader_task.abort();
                return Err(McpError::InvalidResponse(
                    "SSE stream closed before emitting endpoint event".into(),
                ));
            }
            Err(_) => {
                reader_task.abort();
                return Err(McpError::InvalidResponse(
                    "timed out waiting for SSE endpoint event".into(),
                ));
            }
        };

        self.session = Some(LegacySseSession {
            post_endpoint,
            protocol_version: LEGACY_SSE_VERSION.to_string(),
            router,
            reader_task,
        });

        let outcome = self
            .request_traced(
                init_id,
                "initialize",
                json!({
                    "protocolVersion": LEGACY_SSE_VERSION,
                    "capabilities": {},
                    "clientInfo": client_info(),
                }),
            )
            .await
            .map_err(|e| e.error)?;

        let negotiated = outcome.result["protocolVersion"]
            .as_str()
            .unwrap_or(LEGACY_SSE_VERSION)
            .to_string();
        if let Some(session) = &mut self.session {
            session.protocol_version = negotiated.clone();
        }

        let note = json!({"jsonrpc": "2.0", "method": "notifications/initialized"});
        self.post_notification(&note).await?;

        Ok((outcome.result.get("serverInfo").cloned(), Some(negotiated)))
    }

    pub async fn request_traced(
        &mut self,
        id: u64,
        method: &str,
        params: Value,
    ) -> Result<McpOutcome, Box<McpCallError>> {
        let Some(session) = &self.session else {
            return Err(Box::new(McpCallError {
                error: McpError::NotInitialized,
                request: None,
                response: None,
            }));
        };
        let post_endpoint = session.post_endpoint.clone();
        let router = session.router.clone();

        let started = Instant::now();
        let body = build_request_body(id, method, params, false).map_err(|error| {
            Box::new(McpCallError {
                error,
                request: None,
                response: None,
            })
        })?;

        let (tx, rx) = oneshot::channel();
        {
            let mut st = router.lock().map_err(|_| {
                Box::new(McpCallError {
                    error: McpError::Transport("SSE router poisoned".into()),
                    request: Some(body.clone()),
                    response: None,
                })
            })?;
            if let Some(err) = &st.closed_error {
                return Err(Box::new(McpCallError {
                    error: McpError::Transport(err.clone()),
                    request: Some(body.clone()),
                    response: None,
                }));
            }
            st.pending.insert(id, tx);
        }
        let guard = PendingGuard {
            id,
            router: router.clone(),
            armed: true,
        };

        let mut req = self.http.post(&post_endpoint);
        for (k, v) in &self.headers {
            if k.eq_ignore_ascii_case("content-type") || k.eq_ignore_ascii_case("accept") {
                continue;
            }
            req = req.header(k.as_str(), v.as_str());
        }
        let resp = req
            .header("Content-Type", "application/json")
            .header("Accept", ACCEPT)
            .body(body.to_string())
            .send()
            .await
            .map_err(|e| {
                Box::new(McpCallError {
                    error: McpError::Transport(e.to_string()),
                    request: Some(body.clone()),
                    response: None,
                })
            })?;

        let status = resp.status().as_u16();
        let bytes = resp.bytes().await.map_err(|e| {
            Box::new(McpCallError {
                error: McpError::Transport(e.to_string()),
                request: Some(body.clone()),
                response: None,
            })
        })?;

        if !(200..300).contains(&status) {
            if let Ok(val) = serde_json::from_slice::<Value>(&bytes)
                && val.get("error").is_some()
            {
                return Err(Box::new(McpCallError {
                    error: rpc_error(&val["error"]),
                    request: Some(body),
                    response: Some(val),
                }));
            }
            return Err(Box::new(McpCallError {
                error: http_error(status, &bytes),
                request: Some(body),
                response: None,
            }));
        }

        // Some hybrid servers answer directly in the 200 POST body instead of over SSE.
        if !bytes.is_empty()
            && let Ok(val) = serde_json::from_slice::<Value>(&bytes)
            && is_matching_response(&val, id)
        {
            drop(guard);
            let notifications = router
                .lock()
                .map(|mut st| std::mem::take(&mut st.notifications))
                .unwrap_or_default();
            let response = val.clone();
            let result = extract_result(vec![val], id).map_err(|error| {
                Box::new(McpCallError {
                    error,
                    request: Some(body.clone()),
                    response: Some(response.clone()),
                })
            })?;
            return Ok(McpOutcome {
                result,
                notifications,
                duration_ms: started.elapsed().as_millis() as u64,
                request: body,
                response,
            });
        }

        let awaited = rx.await.map_err(|_| {
            Box::new(McpCallError {
                error: McpError::Transport("SSE stream closed before response arrived".into()),
                request: Some(body.clone()),
                response: None,
            })
        })?;
        guard.disarm();

        let (msg, notifications) = awaited.map_err(|error| {
            Box::new(McpCallError {
                error,
                request: Some(body.clone()),
                response: None,
            })
        })?;
        let response = msg.clone();
        let result = extract_result(vec![msg], id).map_err(|error| {
            Box::new(McpCallError {
                error,
                request: Some(body.clone()),
                response: Some(response.clone()),
            })
        })?;
        Ok(McpOutcome {
            result,
            notifications,
            duration_ms: started.elapsed().as_millis() as u64,
            request: body,
            response,
        })
    }

    async fn post_notification(&self, body: &Value) -> Result<(), McpError> {
        let Some(session) = &self.session else {
            return Err(McpError::NotInitialized);
        };
        let mut req = self.http.post(&session.post_endpoint);
        for (k, v) in &self.headers {
            if k.eq_ignore_ascii_case("content-type") || k.eq_ignore_ascii_case("accept") {
                continue;
            }
            req = req.header(k.as_str(), v.as_str());
        }
        let resp = req
            .header("Content-Type", "application/json")
            .header("Accept", ACCEPT)
            .body(body.to_string())
            .send()
            .await
            .map_err(|e| McpError::Transport(e.to_string()))?;
        let status = resp.status().as_u16();
        if !(200..300).contains(&status) {
            let bytes = resp.bytes().await.unwrap_or_default();
            return Err(http_error(status, &bytes));
        }
        Ok(())
    }

    pub async fn close(&mut self) {
        self.session = None;
    }
}

async fn run_sse_reader(
    resp: reqwest::Response,
    base_url: url::Url,
    mut endpoint_tx: Option<oneshot::Sender<Result<String, McpError>>>,
    router: Arc<Mutex<LegacyRouterState>>,
) {
    let mut stream = resp.bytes_stream();
    let mut parser = crate::sse::SseParser::new();

    let close_reason = loop {
        match stream.next().await {
            Some(Ok(chunk)) => {
                for ev in parser.push(&chunk) {
                    handle_sse_event(&ev, &base_url, &mut endpoint_tx, &router);
                }
            }
            Some(Err(e)) => break format!("SSE stream error: {e}"),
            None => {
                if let Some(ev) = parser.finish() {
                    handle_sse_event(&ev, &base_url, &mut endpoint_tx, &router);
                }
                break "SSE stream closed".to_string();
            }
        }
    };

    if let Some(tx) = endpoint_tx.take() {
        let _ = tx.send(Err(McpError::Transport(close_reason.clone())));
    }
    if let Ok(mut st) = router.lock() {
        st.closed_error = Some(close_reason.clone());
        for (_, tx) in st.pending.drain() {
            let _ = tx.send(Err(McpError::Transport(close_reason.clone())));
        }
    }
}

fn handle_sse_event(
    ev: &crate::sse::SseEvent,
    base_url: &url::Url,
    endpoint_tx: &mut Option<oneshot::Sender<Result<String, McpError>>>,
    router: &Arc<Mutex<LegacyRouterState>>,
) {
    let kind = ev.event.as_deref().unwrap_or("message");
    if kind == "endpoint" {
        if let Some(tx) = endpoint_tx.take() {
            let raw = ev.data.trim();
            let resolved = base_url.join(raw).map_err(|e| {
                McpError::InvalidResponse(format!("invalid endpoint URL '{raw}': {e}"))
            });
            let validated = resolved.and_then(|u| {
                if matches!(u.scheme(), "http" | "https") {
                    Ok(u.to_string())
                } else {
                    Err(McpError::InvalidResponse(format!(
                        "unsupported endpoint scheme: {u}"
                    )))
                }
            });
            let _ = tx.send(validated);
        }
        return;
    }

    if let Ok(val) = serde_json::from_str::<Value>(&ev.data) {
        if let Some(id) = val.get("id").and_then(Value::as_u64)
            && (val.get("result").is_some() || val.get("error").is_some())
        {
            if let Ok(mut st) = router.lock() {
                let notes = std::mem::take(&mut st.notifications);
                if let Some(tx) = st.pending.remove(&id) {
                    let _ = tx.send(Ok((val, notes)));
                }
            }
        } else if is_notification(&val)
            && let Ok(mut st) = router.lock()
        {
            if st.notifications.len() >= MAX_BUFFERED_NOTIFICATIONS {
                st.notifications.remove(0);
            }
            st.notifications.push(val);
        }
    }
}
