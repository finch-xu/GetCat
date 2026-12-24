//! GraphQL Subscriptions client over WebSocket (`graphql-transport-ws` and legacy `graphql-ws`).

use std::path::PathBuf;
use std::time::{Duration, Instant};

use futures::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::{HeaderName, HeaderValue};

use crate::model::{ClientCert, ProxySettings};

/// GraphQL-over-WebSocket subprotocol dialect.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum GqlSubProtocol {
    #[default]
    GraphqlTransportWs,
    GraphqlWsLegacy,
}

impl GqlSubProtocol {
    pub fn header_value(self) -> &'static str {
        match self {
            GqlSubProtocol::GraphqlTransportWs => "graphql-transport-ws",
            GqlSubProtocol::GraphqlWsLegacy => "graphql-ws",
        }
    }
}

/// Parameters required to establish a GraphQL subscription stream.
#[derive(Debug, Clone)]
pub struct GqlSubRequest {
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub query: String,
    pub variables: Option<Value>,
    pub operation_name: Option<String>,
    pub connection_init_payload: Option<Value>,
    pub protocol: GqlSubProtocol,
    pub verify_tls: bool,
    pub timeout: Duration,
    pub proxy: ProxySettings,
    pub custom_ca_certs: Vec<PathBuf>,
    pub client_certs: Vec<ClientCert>,
}

/// Events emitted from a live GraphQL subscription session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GqlSubEvent {
    Connected,
    Next { data_json: String, at_ms: u64 },
    Error { message: String, at_ms: u64 },
    Complete { at_ms: u64 },
    Closed { reason: String },
}

#[derive(Debug, thiserror::Error)]
pub enum GqlSubError {
    #[error("invalid subscription URL: {0}")]
    InvalidUrl(String),
    #[error("invalid header: {0}")]
    InvalidHeader(String),
    #[error("connection timed out")]
    Timeout,
    #[error("connection failed: {0}")]
    Connect(String),
    #[error("subscription handshake rejected: {0}")]
    Handshake(String),
}

/// Handle to a running GraphQL subscription; drop `stop_tx` or send `()` to unsubscribe cleanly.
#[derive(Debug)]
pub struct GqlSubSession {
    pub stop_tx: mpsc::Sender<()>,
    pub events: mpsc::Receiver<GqlSubEvent>,
}

/// Converts an `http://` or `https://` GraphQL endpoint URL to `ws://` / `wss://` (or preserves
/// an existing `ws://` / `wss://` URL).
pub fn to_ws_url(url: &str) -> Result<String, GqlSubError> {
    let trimmed = url.trim();
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("ws://") || lower.starts_with("wss://") {
        Ok(trimmed.to_string())
    } else if lower.starts_with("https://") {
        Ok(format!("wss://{}", &trimmed["https://".len()..]))
    } else if lower.starts_with("http://") {
        Ok(format!("ws://{}", &trimmed["http://".len()..]))
    } else {
        Err(GqlSubError::InvalidUrl(trimmed.to_string()))
    }
}

const CHANNEL_CAP: usize = 256;
const OP_ID: &str = "1";

/// Connects to a GraphQL WebSocket endpoint, performs `connection_init` -> `connection_ack`,
/// sends the subscription operation, and streams events until completion or cancellation.
pub async fn subscribe(req: GqlSubRequest) -> Result<GqlSubSession, GqlSubError> {
    let ws_url = to_ws_url(&req.url)?;
    let mut http_req = ws_url
        .as_str()
        .into_client_request()
        .map_err(|e| GqlSubError::InvalidUrl(e.to_string()))?;
    for (k, v) in &req.headers {
        let name = HeaderName::from_bytes(k.trim().as_bytes())
            .map_err(|_| GqlSubError::InvalidHeader(k.clone()))?;
        let val = HeaderValue::from_str(v).map_err(|_| GqlSubError::InvalidHeader(k.clone()))?;
        http_req.headers_mut().append(name, val);
    }
    let proto_val = HeaderValue::from_static(req.protocol.header_value());
    http_req
        .headers_mut()
        .insert(HeaderName::from_static("sec-websocket-protocol"), proto_val);

    let started = Instant::now();
    let (mut stream, _) = crate::ws::connect_raw_ws(
        http_req,
        req.verify_tls,
        &req.proxy,
        &req.custom_ca_certs,
        &req.client_certs,
        req.timeout,
    )
    .await
    .map_err(|e| match e {
        crate::ws::WsError::Timeout => GqlSubError::Timeout,
        crate::ws::WsError::InvalidUrl(u) => GqlSubError::InvalidUrl(u),
        crate::ws::WsError::InvalidHeader(h) => GqlSubError::InvalidHeader(h),
        other => GqlSubError::Connect(other.to_string()),
    })?;

    let init_msg = match &req.connection_init_payload {
        Some(payload) => json!({ "type": "connection_init", "payload": payload }),
        None => json!({ "type": "connection_init" }),
    };
    stream
        .send(Message::Text(init_msg.to_string().into()))
        .await
        .map_err(|e| GqlSubError::Handshake(e.to_string()))?;

    // Wait for connection_ack while replying to any server ping frames/messages.
    let ack_deadline = tokio::time::sleep(req.timeout);
    tokio::pin!(ack_deadline);
    loop {
        tokio::select! {
            _ = &mut ack_deadline => {
                let _ = stream.close(None).await;
                return Err(GqlSubError::Timeout);
            }
            next = stream.next() => {
                match next {
                    Some(Ok(Message::Text(txt))) => {
                        let parsed: Value = serde_json::from_str(&txt)
                            .map_err(|e| GqlSubError::Handshake(e.to_string()))?;
                        match parsed.get("type").and_then(Value::as_str) {
                            Some("connection_ack") => break,
                            Some("ping") => {
                                let pong = json!({ "type": "pong" });
                                let _ = stream.send(Message::Text(pong.to_string().into())).await;
                            }
                            Some("connection_error") => {
                                let msg = parsed
                                    .get("payload")
                                    .map(|v| v.to_string())
                                    .unwrap_or_else(|| "connection_error".to_string());
                                return Err(GqlSubError::Handshake(msg));
                            }
                            _ => {}
                        }
                    }
                    Some(Ok(Message::Close(frame))) => {
                        let reason = frame.map(|f| f.reason.to_string()).unwrap_or_default();
                        return Err(GqlSubError::Handshake(if reason.is_empty() {
                            "closed before connection_ack".to_string()
                        } else {
                            reason
                        }));
                    }
                    Some(Ok(_)) => {}
                    Some(Err(e)) => return Err(GqlSubError::Handshake(e.to_string())),
                    None => {
                        return Err(GqlSubError::Handshake(
                            "closed before connection_ack".to_string(),
                        ));
                    }
                }
            }
        }
    }

    let mut payload = serde_json::Map::new();
    payload.insert("query".into(), Value::String(req.query));
    if let Some(vars) = req.variables {
        payload.insert("variables".into(), vars);
    }
    if let Some(op) = req.operation_name.filter(|s| !s.trim().is_empty()) {
        payload.insert("operationName".into(), Value::String(op));
    }
    let sub_type = match req.protocol {
        GqlSubProtocol::GraphqlTransportWs => "subscribe",
        GqlSubProtocol::GraphqlWsLegacy => "start",
    };
    let sub_msg = json!({
        "id": OP_ID,
        "type": sub_type,
        "payload": Value::Object(payload),
    });
    stream
        .send(Message::Text(sub_msg.to_string().into()))
        .await
        .map_err(|e| GqlSubError::Connect(e.to_string()))?;

    let (stop_tx, mut stop_rx) = mpsc::channel::<()>(4);
    let (events_tx, events_rx) = mpsc::channel::<GqlSubEvent>(CHANNEL_CAP);
    let _ = events_tx.send(GqlSubEvent::Connected).await;

    let protocol = req.protocol;
    tokio::spawn(async move {
        let at = || started.elapsed().as_millis() as u64;
        loop {
            tokio::select! {
                _ = stop_rx.recv() => {
                    let stop_type = match protocol {
                        GqlSubProtocol::GraphqlTransportWs => "complete",
                        GqlSubProtocol::GraphqlWsLegacy => "stop",
                    };
                    let msg = json!({ "id": OP_ID, "type": stop_type });
                    let _ = stream.send(Message::Text(msg.to_string().into())).await;
                    let _ = stream.close(None).await;
                    let _ = events_tx.send(GqlSubEvent::Closed { reason: "Stopped".into() }).await;
                    return;
                }
                next = stream.next() => {
                    match next {
                        Some(Ok(Message::Text(txt))) => {
                            let Ok(parsed) = serde_json::from_str::<Value>(&txt) else {
                                continue;
                            };
                            match parsed.get("type").and_then(Value::as_str) {
                                Some("next") | Some("data") => {
                                    let data = parsed.get("payload").unwrap_or(&Value::Null);
                                    let data_json = serde_json::to_string_pretty(data)
                                        .unwrap_or_else(|_| data.to_string());
                                    if events_tx
                                        .send(GqlSubEvent::Next { data_json, at_ms: at() })
                                        .await
                                        .is_err()
                                    {
                                        break;
                                    }
                                }
                                Some("error") => {
                                    let message = parsed
                                        .get("payload")
                                        .map(|v| serde_json::to_string_pretty(v).unwrap_or_else(|_| v.to_string()))
                                        .unwrap_or_else(|| "subscription error".to_string());
                                    let _ = events_tx.send(GqlSubEvent::Error { message, at_ms: at() }).await;
                                }
                                Some("complete") => {
                                    let _ = events_tx.send(GqlSubEvent::Complete { at_ms: at() }).await;
                                    let _ = stream.close(None).await;
                                    return;
                                }
                                Some("ping") => {
                                    let pong = json!({ "type": "pong" });
                                    let _ = stream.send(Message::Text(pong.to_string().into())).await;
                                }
                                _ => {}
                            }
                        }
                        Some(Ok(Message::Close(frame))) => {
                            let reason = frame.map(|f| f.reason.to_string()).unwrap_or_default();
                            let _ = events_tx.send(GqlSubEvent::Closed { reason }).await;
                            return;
                        }
                        Some(Ok(_)) => {}
                        Some(Err(e)) => {
                            let _ = events_tx.send(GqlSubEvent::Error {
                                message: e.to_string(),
                                at_ms: at(),
                            }).await;
                            return;
                        }
                        None => {
                            let _ = events_tx.send(GqlSubEvent::Closed { reason: String::new() }).await;
                            return;
                        }
                    }
                }
            }
        }
    });

    Ok(GqlSubSession {
        stop_tx,
        events: events_rx,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;
    use tokio_tungstenite::accept_hdr_async;
    use tokio_tungstenite::tungstenite::handshake::server::{Request, Response};

    #[test]
    fn converts_http_urls_to_ws_urls() {
        assert_eq!(
            to_ws_url("https://api.example.com/graphql").unwrap(),
            "wss://api.example.com/graphql"
        );
        assert_eq!(
            to_ws_url("http://127.0.0.1:4000/sub").unwrap(),
            "ws://127.0.0.1:4000/sub"
        );
        assert_eq!(to_ws_url("wss://x/y").unwrap(), "wss://x/y");
        assert!(to_ws_url("ftp://x/y").is_err());
    }

    #[tokio::test]
    async fn graphql_transport_ws_subscription_streams_events_and_completes() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let server = tokio::spawn(async move {
            let (sock, _) = listener.accept().await.unwrap();
            let mut ws = accept_hdr_async(sock, |req: &Request, mut resp: Response| {
                if let Some(p) = req.headers().get("sec-websocket-protocol") {
                    resp.headers_mut()
                        .insert("sec-websocket-protocol", p.clone());
                }
                Ok(resp)
            })
            .await
            .unwrap();

            // Expect connection_init -> send connection_ack
            let init = ws.next().await.unwrap().unwrap();
            let init_val: Value = serde_json::from_str(init.to_text().unwrap()).unwrap();
            assert_eq!(init_val["type"], "connection_init");
            ws.send(Message::Text(r#"{"type":"connection_ack"}"#.into()))
                .await
                .unwrap();

            // Expect subscribe -> send 2 next events + complete
            let sub = ws.next().await.unwrap().unwrap();
            let sub_val: Value = serde_json::from_str(sub.to_text().unwrap()).unwrap();
            assert_eq!(sub_val["type"], "subscribe");
            assert_eq!(sub_val["payload"]["operationName"], "OnTick");
            let id = sub_val["id"].as_str().unwrap();

            for n in [1, 2] {
                let msg = json!({
                    "id": id,
                    "type": "next",
                    "payload": { "data": { "tick": n } }
                });
                ws.send(Message::Text(msg.to_string().into()))
                    .await
                    .unwrap();
            }
            let done = json!({ "id": id, "type": "complete" });
            ws.send(Message::Text(done.to_string().into()))
                .await
                .unwrap();
        });

        let mut session = subscribe(GqlSubRequest {
            url: format!("http://{addr}/graphql"),
            headers: Vec::new(),
            query: "subscription OnTick { tick }".into(),
            variables: None,
            operation_name: Some("OnTick".into()),
            connection_init_payload: None,
            protocol: GqlSubProtocol::GraphqlTransportWs,
            verify_tls: false,
            timeout: Duration::from_secs(5),
            proxy: ProxySettings::default(),
            custom_ca_certs: Vec::new(),
            client_certs: Vec::new(),
        })
        .await
        .unwrap();

        let mut events = Vec::new();
        while let Some(ev) = session.events.recv().await {
            let done = matches!(ev, GqlSubEvent::Complete { .. });
            events.push(ev);
            if done {
                break;
            }
        }
        server.await.unwrap();

        assert!(matches!(events[0], GqlSubEvent::Connected));
        assert!(
            matches!(&events[1], GqlSubEvent::Next { data_json, .. } if data_json.contains("\"tick\": 1"))
        );
        assert!(
            matches!(&events[2], GqlSubEvent::Next { data_json, .. } if data_json.contains("\"tick\": 2"))
        );
        assert!(matches!(events[3], GqlSubEvent::Complete { .. }));
    }
}
