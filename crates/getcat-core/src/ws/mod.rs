//! WebSocket 连接（会话内，不落盘）。

use std::path::PathBuf;
use std::time::Duration;

use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::handshake::client::Response as WsResponse;

use crate::http::connect::{TransportStream, connect_stream_via_proxy};
use crate::http::tls_config;
use crate::model::{ClientCert, ProxySettings, RequestSettings};

/// 一次连接的参数；`headers` 已是合成好的握手头（含鉴权注入的头）。
#[derive(Debug, Clone)]
pub struct WsRequest {
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub verify_tls: bool,
    pub timeout: Duration,
    pub proxy: ProxySettings,
    pub custom_ca_certs: Vec<PathBuf>,
    pub client_certs: Vec<ClientCert>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WsDir {
    Sent,
    Received,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WsKind {
    Text,
    Binary,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WsMessage<B = Vec<u8>> {
    pub dir: WsDir,
    pub kind: WsKind,
    pub data: B,
    /// 距连接建立的毫秒数
    pub at_ms: u64,
}

#[derive(Debug, Clone)]
pub enum WsOutgoing {
    Text(String),
    Binary(Vec<u8>),
    Close,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WsEvent {
    Opened {
        status: u16,
        headers: Vec<(String, String)>,
    },
    Message(WsMessage),
    Closed {
        code: Option<u16>,
        reason: String,
    },
    Error(String),
}

#[derive(Debug, thiserror::Error)]
pub enum WsError {
    #[error("invalid WebSocket URL: {0}")]
    InvalidUrl(String),
    #[error("invalid header: {0}")]
    InvalidHeader(String),
    #[error("connection timed out")]
    Timeout,
    #[error("handshake rejected with HTTP {status}")]
    Http { status: u16 },
    #[error("{0}")]
    Connect(String),
}

#[derive(Debug)]
pub struct WsSession {
    pub outgoing: mpsc::Sender<WsOutgoing>,
    pub events: mpsc::Receiver<WsEvent>,
}

/// URL 是否 WebSocket 地址（按原文判断，不展开变量）。
pub fn is_websocket_url(url: &str) -> bool {
    let bytes = url.trim_start().as_bytes();
    (bytes.len() >= 5 && bytes[..5].eq_ignore_ascii_case(b"ws://"))
        || (bytes.len() >= 6 && bytes[..6].eq_ignore_ascii_case(b"wss://"))
}

/// 从（已合成并展开变量的）草稿得到握手参数：URL、查询参数、请求头与鉴权头沿用 HTTP 的规则，
/// 请求体忽略。需要往返请求的鉴权（Digest / SigV4 / OAuth 2.0）在握手里不生效。
pub fn request_from_draft(
    draft: &crate::model::RequestDraft,
    verify_tls: bool,
    timeout: Duration,
) -> Result<WsRequest, crate::http::RequestError> {
    let mut draft = draft.clone();
    draft.method = crate::model::Method::Get;
    draft.body = crate::model::BodyKind::None;
    // HTTP 的 URL 构建只认 http(s)：借用对应的 scheme 走完参数 / 鉴权规则，再换回来
    let trimmed = draft.url.trim_start();
    let (secure, rest) = match trimmed.find("://") {
        Some(i) if trimmed[..i].eq_ignore_ascii_case("wss") => (true, &trimmed[i + 3..]),
        Some(i) if trimmed[..i].eq_ignore_ascii_case("ws") => (false, &trimmed[i + 3..]),
        _ => return Err(crate::http::RequestError::InvalidUrl(draft.url.clone())),
    };
    draft.url = format!("{}://{rest}", if secure { "https" } else { "http" });
    let prepared = crate::http::prepare(&draft)?;
    let mut url = prepared.url;
    url.set_scheme(if secure { "wss" } else { "ws" })
        .map_err(|_| crate::http::RequestError::InvalidUrl(draft.url.clone()))?;
    Ok(WsRequest {
        url: url.to_string(),
        headers: prepared.headers,
        verify_tls,
        timeout,
        proxy: ProxySettings::default(),
        custom_ca_certs: Vec::new(),
        client_certs: Vec::new(),
    })
}

/// Builds a [`WsRequest`] from a resolved draft and workspace [`RequestSettings`], carrying proxy,
/// custom Root CA PEMs, and host-matched mTLS client certificates.
pub fn request_from_draft_with_settings(
    draft: &crate::model::RequestDraft,
    settings: &RequestSettings,
    timeout: Duration,
) -> Result<WsRequest, crate::http::RequestError> {
    let verify_tls = draft.options.verify_tls.unwrap_or(settings.verify_tls);
    let mut req = request_from_draft(draft, verify_tls, timeout)?;
    req.proxy = settings.proxy.clone();
    req.custom_ca_certs = settings.custom_ca_certs.clone();
    req.client_certs = settings.client_certs.clone();
    Ok(req)
}

/// 发出 Close 后等对端回应的宽限期；对端不回就直接断开 TCP
const CLOSE_GRACE: Duration = Duration::from_secs(3);

/// 发出 / 收到的事件通道容量：UI 每帧取空，满了说明 UI 卡住，此时让收包背压而不是无限占内存
const CHANNEL_CAP: usize = 256;

/// 建立连接；握手成功后后台任务负责收发，首个事件总是 `Opened`。
/// 丢弃 `outgoing`（或发 `Close`）会正常关闭连接；丢弃 `events` 会让后台任务尽快退出。
pub async fn connect(req: WsRequest) -> Result<WsSession, WsError> {
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;
    use tokio_tungstenite::tungstenite::http::{HeaderName, HeaderValue};

    let url = req.url.trim();
    let lower = url.to_ascii_lowercase();
    if !(lower.starts_with("ws://") || lower.starts_with("wss://")) {
        return Err(WsError::InvalidUrl(url.to_string()));
    }
    let mut request = url
        .into_client_request()
        .map_err(|e| WsError::InvalidUrl(e.to_string()))?;
    for (k, v) in &req.headers {
        let name = HeaderName::from_bytes(k.trim().as_bytes())
            .map_err(|_| WsError::InvalidHeader(k.clone()))?;
        let value = HeaderValue::from_str(v).map_err(|_| WsError::InvalidHeader(k.clone()))?;
        // 用户头追加而非覆盖：握手必需的 Sec-WebSocket-* 由 tungstenite 生成，用户不该改它们
        request.headers_mut().append(name, value);
    }
    let started = std::time::Instant::now();
    let (stream, response) = connect_raw_ws(
        request,
        req.verify_tls,
        &req.proxy,
        &req.custom_ca_certs,
        &req.client_certs,
        req.timeout,
    )
    .await?;
    let headers = response
        .headers()
        .iter()
        .map(|(k, v)| {
            (
                k.to_string(),
                String::from_utf8_lossy(v.as_bytes()).into_owned(),
            )
        })
        .collect();
    let (out_tx, out_rx) = mpsc::channel(CHANNEL_CAP);
    let (ev_tx, ev_rx) = mpsc::channel(CHANNEL_CAP);
    // 通道刚建、容量足够，try_send 不会失败
    let _ = ev_tx.try_send(WsEvent::Opened {
        status: response.status().as_u16(),
        headers,
    });
    tokio::spawn(pump(stream, out_rx, ev_tx, started));
    Ok(WsSession {
        outgoing: out_tx,
        events: ev_rx,
    })
}

fn map_error(e: tokio_tungstenite::tungstenite::Error) -> WsError {
    use tokio_tungstenite::tungstenite::Error as E;
    match e {
        E::Http(resp) => WsError::Http {
            status: resp.status().as_u16(),
        },
        E::Url(u) => WsError::InvalidUrl(u.to_string()),
        E::HttpFormat(h) => WsError::InvalidHeader(h.to_string()),
        other => WsError::Connect(other.to_string()),
    }
}

async fn pump<S>(
    mut stream: tokio_tungstenite::WebSocketStream<S>,
    mut outgoing: mpsc::Receiver<WsOutgoing>,
    events: mpsc::Sender<WsEvent>,
    started: std::time::Instant,
) where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    use futures::{SinkExt, StreamExt};

    let at = || started.elapsed().as_millis() as u64;
    let mut close_deadline: Option<tokio::time::Instant> = None;
    loop {
        let closing = close_deadline.is_some();
        tokio::select! {
            // UI 丢弃了接收端（关 Tab / 改 URL）：没人看了，收尾退出
            _ = events.closed() => break,
            _ = async {
                if let Some(deadline) = close_deadline {
                    tokio::time::sleep_until(deadline).await;
                }
            }, if closing => {
                let _ = events.send(WsEvent::Closed { code: None, reason: String::new() }).await;
                return;
            }
            out = outgoing.recv(), if !closing => {
                let (msg, echo) = match out {
                    Some(WsOutgoing::Text(t)) => {
                        let data = t.as_bytes().to_vec();
                        (Message::text(t), Some((WsKind::Text, data)))
                    }
                    Some(WsOutgoing::Binary(b)) => {
                        (Message::binary(b.clone()), Some((WsKind::Binary, b)))
                    }
                    // 主动关闭或发送端被丢弃（关 Tab / 改 URL）：发 Close 后继续读，等对端回 Close
                    Some(WsOutgoing::Close) | None => {
                        close_deadline = Some(tokio::time::Instant::now() + CLOSE_GRACE);
                        let frame = tokio_tungstenite::tungstenite::protocol::CloseFrame {
                            code: tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode::Normal,
                            reason: "".into(),
                        };
                        (Message::Close(Some(frame)), None)
                    }
                };
                if let Err(e) = stream.send(msg).await {
                    let _ = events.send(WsEvent::Error(e.to_string())).await;
                    return;
                }
                if let Some((kind, data)) = echo {
                    let ev = WsEvent::Message(WsMessage { dir: WsDir::Sent, kind, data, at_ms: at() });
                    if events.send(ev).await.is_err() {
                        break;
                    }
                }
            }
            incoming = stream.next() => {
                let ev = match incoming {
                    Some(Ok(Message::Text(t))) => WsEvent::Message(WsMessage {
                        dir: WsDir::Received,
                        kind: WsKind::Text,
                        data: t.as_bytes().to_vec(),
                        at_ms: at(),
                    }),
                    Some(Ok(Message::Binary(b))) => WsEvent::Message(WsMessage {
                        dir: WsDir::Received,
                        kind: WsKind::Binary,
                        data: b.to_vec(),
                        at_ms: at(),
                    }),
                    Some(Ok(Message::Close(frame))) => {
                        let (code, reason) = match frame {
                            Some(f) => (Some(u16::from(f.code)), f.reason.to_string()),
                            None => (None, String::new()),
                        };
                        // tungstenite 已自动回 Close；把剩余的关闭握手走完再报告
                        let _ = tokio::time::timeout(CLOSE_GRACE, stream.close(None)).await;
                        let _ = events.send(WsEvent::Closed { code, reason }).await;
                        return;
                    }
                    // Ping / Pong / 原始帧：协议层自动处理，不进时间线
                    Some(Ok(_)) => continue,
                    Some(Err(e)) => {
                        let _ = events.send(WsEvent::Error(e.to_string())).await;
                        return;
                    }
                    None => {
                        let _ = events.send(WsEvent::Closed { code: None, reason: String::new() }).await;
                        return;
                    }
                };
                if events.send(ev).await.is_err() {
                    break;
                }
            }
        }
    }
    // 事件接收端已丢弃：尽力发 Close 后退出（drop 即断开 TCP）
    let _ = tokio::time::timeout(CLOSE_GRACE, stream.close(None)).await;
}

/// Shared proxy-aware, custom-CA, and mTLS WebSocket connector used by both raw WebSocket
/// sessions and GraphQL subscriptions.
pub(crate) async fn connect_raw_ws(
    request: tokio_tungstenite::tungstenite::handshake::client::Request,
    verify_tls: bool,
    proxy: &ProxySettings,
    custom_ca_certs: &[PathBuf],
    client_certs: &[ClientCert],
    timeout: Duration,
) -> Result<
    (
        tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<TransportStream>>,
        WsResponse,
    ),
    WsError,
> {
    let uri = request.uri();
    let is_tls = match uri.scheme_str() {
        Some(s) if s.eq_ignore_ascii_case("wss") => true,
        Some(s) if s.eq_ignore_ascii_case("ws") => false,
        _ => return Err(WsError::InvalidUrl(uri.to_string())),
    };
    let host = uri
        .host()
        .map(|h| h.trim_start_matches('[').trim_end_matches(']').to_string())
        .filter(|h| !h.is_empty())
        .ok_or_else(|| WsError::InvalidUrl(uri.to_string()))?;
    let port = uri.port_u16().unwrap_or(if is_tls { 443 } else { 80 });

    let connector = if is_tls {
        let identity =
            tls_config::select_client_identity(&host, client_certs).map_err(WsError::Connect)?;
        let cfg = tls_config::plain_rustls_config_with(
            verify_tls,
            &[],
            custom_ca_certs,
            identity.as_deref(),
        )
        .map_err(WsError::Connect)?;
        tokio_tungstenite::Connector::Rustls(cfg)
    } else {
        tokio_tungstenite::Connector::Plain
    };

    let handshake = async {
        let stream =
            connect_stream_via_proxy(&host, port, is_tls, proxy, verify_tls, custom_ca_certs)
                .await
                .map_err(WsError::Connect)?;
        tokio_tungstenite::client_async_tls_with_config(request, stream, None, Some(connector))
            .await
            .map_err(map_error)
    };
    match tokio::time::timeout(timeout, handshake).await {
        Err(_) => Err(WsError::Timeout),
        Ok(res) => res,
    }
}

#[cfg(test)]
mod tests;
