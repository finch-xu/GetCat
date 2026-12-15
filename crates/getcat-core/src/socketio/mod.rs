//! Socket.IO client supporting Engine.IO v3 and v4 over WebSocket-only or
//! HTTP Polling -> WebSocket Upgrade, reusing `reqwest` and `tokio-tungstenite`.

pub mod protocol;

#[cfg(test)]
mod tests;

use std::time::{Duration, Instant};

use futures::{SinkExt, StreamExt};
use serde_json::Value;
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::{HeaderName, HeaderValue};

use crate::model::{RequestDraft, SocketIoTransport, SocketIoVersion};

use self::protocol::{
    EngineOpen, EnginePacket, SocketIoPacket, decode_polling_payload, normalize_namespace,
};

const CHANNEL_CAP: usize = 256;

#[derive(Debug, thiserror::Error)]
pub enum SocketIoError {
    #[error("invalid Socket.IO URL: {0}")]
    InvalidUrl(String),
    #[error("invalid auth JSON: {0}")]
    InvalidAuth(String),
    #[error("invalid header: {0}")]
    InvalidHeader(String),
    #[error("connection timed out")]
    Timeout,
    #[error("handshake failed: {0}")]
    Handshake(String),
    #[error("connection error: {0}")]
    Connect(String),
}

/// Parameters required to establish a Socket.IO connection.
#[derive(Debug, Clone)]
pub struct SocketIoRequest {
    pub url: String,
    pub path: String,
    pub namespace: String,
    pub version: SocketIoVersion,
    pub transport: SocketIoTransport,
    pub auth_json: String,
    pub headers: Vec<(String, String)>,
    pub verify_tls: bool,
    pub timeout: Duration,
}

/// Outgoing commands sent from the UI to the active Socket.IO task.
#[derive(Debug, Clone)]
pub enum SocketIoCmd {
    Emit {
        event: String,
        args_json: String,
        expect_ack: bool,
    },
    Disconnect,
}

/// Events emitted by the active Socket.IO session to the UI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SocketIoEvent {
    Connected {
        sid: String,
        namespace: String,
        transport: String,
    },
    Sent {
        namespace: String,
        event: String,
        args_json: String,
        ack_id: Option<u64>,
        at_ms: u64,
    },
    Received {
        namespace: String,
        event: String,
        args_json: String,
        ack_id: Option<u64>,
        at_ms: u64,
    },
    Ack {
        id: u64,
        args_json: String,
        at_ms: u64,
    },
    System {
        text: String,
        at_ms: u64,
    },
    Disconnected {
        reason: String,
    },
    Error(String),
}

/// Bidirectional handle to an active Socket.IO connection.
#[derive(Debug)]
pub struct SocketIoSession {
    pub outgoing: mpsc::Sender<SocketIoCmd>,
    pub events: mpsc::Receiver<SocketIoEvent>,
}

/// Builds a [`SocketIoRequest`] from a resolved `RequestDraft` (reusing query params & auth).
pub fn request_from_draft(
    draft: &RequestDraft,
    verify_tls: bool,
    timeout: Duration,
) -> Result<SocketIoRequest, SocketIoError> {
    let mut http_draft = draft.clone();
    http_draft.method = crate::model::Method::Get;
    http_draft.body = crate::model::BodyKind::None;
    let trimmed = http_draft.url.trim_start();
    if let Some(rest) = strip_prefix_ci(trimmed, "wss://") {
        http_draft.url = format!("https://{rest}");
    } else if let Some(rest) = strip_prefix_ci(trimmed, "ws://") {
        http_draft.url = format!("http://{rest}");
    }
    let prepared =
        crate::http::prepare(&http_draft).map_err(|e| SocketIoError::InvalidUrl(e.to_string()))?;

    Ok(SocketIoRequest {
        url: prepared.url.to_string(),
        path: if draft.socketio.path.trim().is_empty() {
            "/socket.io".to_string()
        } else {
            draft.socketio.path.clone()
        },
        namespace: normalize_namespace(&draft.socketio.namespace),
        version: draft.socketio.version,
        transport: draft.socketio.transport,
        auth_json: draft.socketio.auth_json.clone(),
        headers: prepared.headers,
        verify_tls,
        timeout,
    })
}

fn strip_prefix_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    let bytes = s.as_bytes();
    let pbytes = prefix.as_bytes();
    if bytes.len() >= pbytes.len() && bytes[..pbytes.len()].eq_ignore_ascii_case(pbytes) {
        Some(&s[pbytes.len()..])
    } else {
        None
    }
}

fn build_eio_url(
    base_url: &str,
    path: &str,
    version: SocketIoVersion,
    transport_param: &str,
    sid: Option<&str>,
    as_ws: bool,
) -> Result<url::Url, SocketIoError> {
    let mut parsed =
        url::Url::parse(base_url.trim()).map_err(|e| SocketIoError::InvalidUrl(e.to_string()))?;
    if as_ws {
        match parsed.scheme() {
            "https" | "wss" => {
                let _ = parsed.set_scheme("wss");
            }
            "http" | "ws" => {
                let _ = parsed.set_scheme("ws");
            }
            other => {
                return Err(SocketIoError::InvalidUrl(format!(
                    "unsupported scheme '{other}'"
                )));
            }
        }
    } else {
        match parsed.scheme() {
            "wss" => {
                let _ = parsed.set_scheme("https");
            }
            "ws" => {
                let _ = parsed.set_scheme("http");
            }
            "http" | "https" => {}
            other => {
                return Err(SocketIoError::InvalidUrl(format!(
                    "unsupported scheme '{other}'"
                )));
            }
        }
    }

    let clean_path = format!("/{}/", path.trim().trim_matches('/'));
    let clean_path = if clean_path == "//" {
        "/socket.io/".to_string()
    } else {
        clean_path
    };
    parsed.set_path(&clean_path);

    let eio_ver = match version {
        SocketIoVersion::V4 => "4",
        SocketIoVersion::V3 => "3",
    };
    let existing: Vec<(String, String)> = parsed
        .query_pairs()
        .filter(|(k, _)| k != "EIO" && k != "transport" && k != "sid")
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    {
        let mut qp = parsed.query_pairs_mut();
        qp.clear();
        for (k, v) in existing {
            qp.append_pair(&k, &v);
        }
        qp.append_pair("EIO", eio_ver);
        qp.append_pair("transport", transport_param);
        if let Some(s) = sid {
            qp.append_pair("sid", s);
        }
    }
    Ok(parsed)
}

fn build_ws_request(
    ws_url: &url::Url,
    headers: &[(String, String)],
) -> Result<tokio_tungstenite::tungstenite::http::Request<()>, SocketIoError> {
    let mut request = ws_url
        .as_str()
        .into_client_request()
        .map_err(|e| SocketIoError::InvalidUrl(e.to_string()))?;
    for (k, v) in headers {
        let name = HeaderName::from_bytes(k.trim().as_bytes())
            .map_err(|_| SocketIoError::InvalidHeader(k.clone()))?;
        let val = HeaderValue::from_str(v).map_err(|_| SocketIoError::InvalidHeader(k.clone()))?;
        request.headers_mut().append(name, val);
    }
    Ok(request)
}

/// Connects to a Socket.IO server and drives the Engine.IO / Socket.IO session loop.
pub async fn connect(req: SocketIoRequest) -> Result<SocketIoSession, SocketIoError> {
    let auth_val = if req.auth_json.trim().is_empty() {
        None
    } else {
        let stripped = crate::body::jsonc::strip_json_comments(&req.auth_json);
        let val: Value = serde_json::from_str(&stripped)
            .map_err(|e| SocketIoError::InvalidAuth(e.to_string()))?;
        Some(val)
    };
    let namespace = normalize_namespace(&req.namespace);
    let tls = crate::http::tls_config::plain_rustls_config(req.verify_tls, &[])
        .map_err(SocketIoError::Connect)?;
    let started = Instant::now();

    let (open_info, ws_url, transport_label) = match req.transport {
        SocketIoTransport::WebSocketOnly => {
            let ws_url = build_eio_url(&req.url, &req.path, req.version, "websocket", None, true)?;
            (None, ws_url, "websocket".to_string())
        }
        SocketIoTransport::PollingThenUpgrade => {
            let poll_url = build_eio_url(&req.url, &req.path, req.version, "polling", None, false)?;
            let mut client_builder = reqwest::Client::builder()
                .timeout(req.timeout)
                .use_preconfigured_tls((*tls).clone());
            if !req.verify_tls {
                client_builder = client_builder.danger_accept_invalid_certs(true);
            }
            let http_client = client_builder
                .build()
                .map_err(|e| SocketIoError::Connect(e.to_string()))?;
            let mut http_req = http_client.get(poll_url);
            for (k, v) in &req.headers {
                http_req = http_req.header(k, v);
            }
            let resp = http_req
                .send()
                .await
                .map_err(|e| SocketIoError::Handshake(e.to_string()))?;
            if !resp.status().is_success() {
                return Err(SocketIoError::Handshake(format!(
                    "polling handshake returned HTTP {}",
                    resp.status()
                )));
            }
            let body = resp
                .text()
                .await
                .map_err(|e| SocketIoError::Handshake(e.to_string()))?;
            let packets =
                decode_polling_payload(&body, req.version).map_err(SocketIoError::Handshake)?;
            let Some(EnginePacket::Open(open)) = packets.into_iter().next() else {
                return Err(SocketIoError::Handshake(
                    "missing Engine.IO OPEN packet in polling response".to_string(),
                ));
            };
            let ws_url = build_eio_url(
                &req.url,
                &req.path,
                req.version,
                "websocket",
                Some(&open.sid),
                true,
            )?;
            (Some(open), ws_url, "polling → websocket".to_string())
        }
    };

    let ws_req = build_ws_request(&ws_url, &req.headers)?;
    let fut = tokio_tungstenite::connect_async_tls_with_config(
        ws_req,
        None,
        true,
        Some(tokio_tungstenite::Connector::Rustls(tls)),
    );
    let (mut ws, _) = match tokio::time::timeout(req.timeout, fut).await {
        Err(_) => return Err(SocketIoError::Timeout),
        Ok(Err(e)) => return Err(SocketIoError::Connect(e.to_string())),
        Ok(Ok(pair)) => pair,
    };

    let open: EngineOpen = if let Some(open) = open_info {
        // Complete Engine.IO upgrade probe: send "2probe", expect "3probe", send "5" (UPGRADE).
        ws.send(Message::Text("2probe".into()))
            .await
            .map_err(|e| SocketIoError::Handshake(e.to_string()))?;
        let probe_reply = tokio::time::timeout(req.timeout, ws.next())
            .await
            .map_err(|_| SocketIoError::Timeout)?
            .ok_or_else(|| SocketIoError::Handshake("closed during probe".to_string()))?
            .map_err(|e| SocketIoError::Handshake(e.to_string()))?;
        if probe_reply.to_text().ok() != Some("3probe") {
            return Err(SocketIoError::Handshake(
                "unexpected Engine.IO upgrade probe response".to_string(),
            ));
        }
        ws.send(Message::Text(EnginePacket::Upgrade.encode().into()))
            .await
            .map_err(|e| SocketIoError::Handshake(e.to_string()))?;
        open
    } else {
        // WebSocket-only: server sends `0{...}` OPEN packet immediately after WS upgrade.
        let first = tokio::time::timeout(req.timeout, ws.next())
            .await
            .map_err(|_| SocketIoError::Timeout)?
            .ok_or_else(|| SocketIoError::Handshake("closed before Engine.IO OPEN".to_string()))?
            .map_err(|e| SocketIoError::Handshake(e.to_string()))?;
        let txt = first
            .to_text()
            .map_err(|_| SocketIoError::Handshake("expected text Engine.IO OPEN".to_string()))?;
        match EnginePacket::decode(txt).map_err(SocketIoError::Handshake)? {
            EnginePacket::Open(open) => open,
            other => {
                return Err(SocketIoError::Handshake(format!(
                    "expected Engine.IO OPEN, got {other:?}"
                )));
            }
        }
    };

    // Send Socket.IO CONNECT packet (`40...`).
    let connect_pkt = SocketIoPacket::Connect {
        namespace: namespace.clone(),
        auth: auth_val,
    };
    ws.send(Message::Text(
        EnginePacket::Message(connect_pkt.encode()).encode().into(),
    ))
    .await
    .map_err(|e| SocketIoError::Handshake(e.to_string()))?;

    // Wait for Socket.IO CONNECT ack (`40...`) or CONNECT_ERROR (`44...`), handling pings.
    let deadline = tokio::time::sleep(req.timeout);
    tokio::pin!(deadline);
    let mut connected_sid = open.sid.clone();
    loop {
        tokio::select! {
            _ = &mut deadline => {
                let _ = ws.close(None).await;
                return Err(SocketIoError::Timeout);
            }
            next = ws.next() => {
                match next {
                    Some(Ok(Message::Text(txt))) => {
                        match EnginePacket::decode(&txt) {
                            Ok(EnginePacket::Ping(data)) => {
                                let _ = ws.send(Message::Text(EnginePacket::Pong(data).encode().into())).await;
                            }
                            Ok(EnginePacket::Message(sio_raw)) => {
                                match SocketIoPacket::decode(&sio_raw) {
                                    Ok(SocketIoPacket::Connect { auth, .. }) => {
                                        if let Some(sid) = auth.as_ref().and_then(|v| v.get("sid")).and_then(Value::as_str) {
                                            connected_sid = sid.to_string();
                                        }
                                        break;
                                    }
                                    Ok(SocketIoPacket::ConnectError { data, .. }) => {
                                        return Err(SocketIoError::Handshake(format!("namespace rejected: {data}")));
                                    }
                                    _ => {}
                                }
                            }
                            Ok(EnginePacket::Close) => {
                                return Err(SocketIoError::Handshake("Engine.IO closed".to_string()));
                            }
                            _ => {}
                        }
                    }
                    Some(Ok(Message::Close(_))) | None => {
                        return Err(SocketIoError::Handshake("WebSocket closed during Socket.IO connect".to_string()));
                    }
                    Some(Ok(_)) => {}
                    Some(Err(e)) => return Err(SocketIoError::Handshake(e.to_string())),
                }
            }
        }
    }

    let (cmd_tx, mut cmd_rx) = mpsc::channel::<SocketIoCmd>(CHANNEL_CAP);
    let (events_tx, events_rx) = mpsc::channel::<SocketIoEvent>(CHANNEL_CAP);
    let _ = events_tx
        .send(SocketIoEvent::Connected {
            sid: connected_sid,
            namespace: namespace.clone(),
            transport: transport_label,
        })
        .await;

    let version = req.version;
    let ping_interval = Duration::from_millis(open.ping_interval.max(1000));

    tokio::spawn(async move {
        let at = || started.elapsed().as_millis() as u64;
        let mut next_ack_id: u64 = 1;
        let mut pending_binary: Option<PendingBinary> = None;
        let mut ping_ticker = tokio::time::interval(ping_interval);
        ping_ticker.tick().await;

        loop {
            tokio::select! {
                _ = ping_ticker.tick(), if version == SocketIoVersion::V3 => {
                    // Engine.IO v3 requires client-initiated PING (`2`).
                    if ws.send(Message::Text(EnginePacket::Ping(String::new()).encode().into())).await.is_err() {
                        let _ = events_tx.send(SocketIoEvent::Disconnected { reason: "Ping send failed".into() }).await;
                        return;
                    }
                }
                cmd = cmd_rx.recv() => {
                    match cmd {
                        Some(SocketIoCmd::Emit { event, args_json, expect_ack }) => {
                            let args = match parse_emit_args(&args_json) {
                                Ok(a) => a,
                                Err(e) => {
                                    let _ = events_tx.send(SocketIoEvent::Error(e)).await;
                                    continue;
                                }
                            };
                            let ack_id = if expect_ack {
                                let id = next_ack_id;
                                next_ack_id += 1;
                                Some(id)
                            } else {
                                None
                            };
                            let pkt = SocketIoPacket::Event {
                                namespace: namespace.clone(),
                                ack_id,
                                event: event.clone(),
                                args: args.clone(),
                            };
                            let wire = EnginePacket::Message(pkt.encode()).encode();
                            if let Err(e) = ws.send(Message::Text(wire.into())).await {
                                let _ = events_tx.send(SocketIoEvent::Error(e.to_string())).await;
                                return;
                            }
                            let pretty_args = serde_json::to_string_pretty(&Value::Array(args))
                                .unwrap_or_else(|_| args_json.clone());
                            let _ = events_tx.send(SocketIoEvent::Sent {
                                namespace: namespace.clone(),
                                event,
                                args_json: pretty_args,
                                ack_id,
                                at_ms: at(),
                            }).await;
                        }
                        Some(SocketIoCmd::Disconnect) | None => {
                            let disc = EnginePacket::Message(
                                SocketIoPacket::Disconnect { namespace: namespace.clone() }.encode()
                            ).encode();
                            let _ = ws.send(Message::Text(disc.into())).await;
                            let _ = ws.send(Message::Text(EnginePacket::Close.encode().into())).await;
                            let _ = ws.close(None).await;
                            let _ = events_tx.send(SocketIoEvent::Disconnected { reason: "Client disconnected".into() }).await;
                            return;
                        }
                    }
                }
                next = ws.next() => {
                    match next {
                        Some(Ok(Message::Text(txt))) => {
                            match EnginePacket::decode(&txt) {
                                Ok(EnginePacket::Ping(data)) => {
                                    let _ = ws.send(Message::Text(EnginePacket::Pong(data).encode().into())).await;
                                }
                                Ok(EnginePacket::Pong(_)) | Ok(EnginePacket::Noop) => {}
                                Ok(EnginePacket::Close) => {
                                    let _ = events_tx.send(SocketIoEvent::Disconnected { reason: "Server closed Engine.IO".into() }).await;
                                    return;
                                }
                                Ok(EnginePacket::Message(sio_raw)) => {
                                    if !handle_incoming_sio(&sio_raw, &mut pending_binary, &events_tx, at()).await {
                                        return;
                                    }
                                }
                                Ok(_) => {}
                                Err(e) => {
                                    let _ = events_tx.send(SocketIoEvent::System { text: e, at_ms: at() }).await;
                                }
                            }
                        }
                        Some(Ok(Message::Binary(bin))) => {
                            if let Some(mut pb) = pending_binary.take() {
                                pb.buffers.push(bin.to_vec());
                                if pb.buffers.len() >= pb.expected {
                                    let _ = emit_completed_binary(pb, &events_tx, at()).await;
                                } else {
                                    pending_binary = Some(pb);
                                }
                            }
                        }
                        Some(Ok(Message::Close(frame))) => {
                            let reason = frame.map(|f| f.reason.to_string()).unwrap_or_default();
                            let _ = events_tx.send(SocketIoEvent::Disconnected { reason }).await;
                            return;
                        }
                        Some(Ok(_)) => {}
                        Some(Err(e)) => {
                            let _ = events_tx.send(SocketIoEvent::Error(e.to_string())).await;
                            return;
                        }
                        None => {
                            let _ = events_tx.send(SocketIoEvent::Disconnected { reason: String::new() }).await;
                            return;
                        }
                    }
                }
            }
        }
    });

    Ok(SocketIoSession {
        outgoing: cmd_tx,
        events: events_rx,
    })
}

struct PendingBinary {
    is_ack: bool,
    namespace: String,
    ack_id: Option<u64>,
    event: String,
    args: Vec<Value>,
    expected: usize,
    buffers: Vec<Vec<u8>>,
}

async fn emit_completed_binary(
    pb: PendingBinary,
    events_tx: &mpsc::Sender<SocketIoEvent>,
    at_ms: u64,
) -> bool {
    let summary = serde_json::json!({
        "args": pb.args,
        "binaryAttachments": pb.buffers.iter().map(|b| b.len()).collect::<Vec<_>>()
    });
    let args_json = serde_json::to_string_pretty(&summary).unwrap_or_default();
    if pb.is_ack {
        events_tx
            .send(SocketIoEvent::Ack {
                id: pb.ack_id.unwrap_or(0),
                args_json,
                at_ms,
            })
            .await
            .is_ok()
    } else {
        events_tx
            .send(SocketIoEvent::Received {
                namespace: pb.namespace,
                event: pb.event,
                args_json,
                ack_id: pb.ack_id,
                at_ms,
            })
            .await
            .is_ok()
    }
}

async fn handle_incoming_sio(
    raw: &str,
    pending_binary: &mut Option<PendingBinary>,
    events_tx: &mpsc::Sender<SocketIoEvent>,
    at_ms: u64,
) -> bool {
    match SocketIoPacket::decode(raw) {
        Ok(SocketIoPacket::Event {
            namespace,
            ack_id,
            event,
            args,
        }) => {
            let args_json = serde_json::to_string_pretty(&Value::Array(args)).unwrap_or_default();
            events_tx
                .send(SocketIoEvent::Received {
                    namespace,
                    event,
                    args_json,
                    ack_id,
                    at_ms,
                })
                .await
                .is_ok()
        }
        Ok(SocketIoPacket::Ack { ack_id, args, .. }) => {
            let args_json = serde_json::to_string_pretty(&Value::Array(args)).unwrap_or_default();
            events_tx
                .send(SocketIoEvent::Ack {
                    id: ack_id,
                    args_json,
                    at_ms,
                })
                .await
                .is_ok()
        }
        Ok(SocketIoPacket::BinaryEvent {
            namespace,
            attachments,
            ack_id,
            event,
            args,
        }) => {
            let pb = PendingBinary {
                is_ack: false,
                namespace,
                ack_id,
                event,
                args,
                expected: attachments,
                buffers: Vec::new(),
            };
            if attachments == 0 {
                emit_completed_binary(pb, events_tx, at_ms).await
            } else {
                *pending_binary = Some(pb);
                true
            }
        }
        Ok(SocketIoPacket::BinaryAck {
            namespace,
            attachments,
            ack_id,
            args,
        }) => {
            let pb = PendingBinary {
                is_ack: true,
                namespace,
                ack_id: Some(ack_id),
                event: String::new(),
                args,
                expected: attachments,
                buffers: Vec::new(),
            };
            if attachments == 0 {
                emit_completed_binary(pb, events_tx, at_ms).await
            } else {
                *pending_binary = Some(pb);
                true
            }
        }
        Ok(SocketIoPacket::Disconnect { namespace }) => {
            events_tx
                .send(SocketIoEvent::Disconnected {
                    reason: format!("Server disconnected namespace {namespace}"),
                })
                .await
                .is_ok()
                && false
        }
        Ok(SocketIoPacket::ConnectError { data, .. }) => events_tx
            .send(SocketIoEvent::Error(format!("Connect error: {data}")))
            .await
            .is_ok(),
        Ok(SocketIoPacket::Connect { .. }) => true,
        Err(e) => events_tx
            .send(SocketIoEvent::System { text: e, at_ms })
            .await
            .is_ok(),
    }
}

fn parse_emit_args(raw: &str) -> Result<Vec<Value>, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }
    let stripped = crate::body::jsonc::strip_json_comments(trimmed);
    match serde_json::from_str::<Value>(&stripped) {
        Ok(Value::Array(arr)) => Ok(arr),
        Ok(other) => Ok(vec![other]),
        Err(_) => Ok(vec![Value::String(trimmed.to_string())]),
    }
}
