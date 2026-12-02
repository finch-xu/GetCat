//! WebSocket 连接（会话内，不落盘）。

use std::time::Duration;

use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;

/// 一次连接的参数；`headers` 已是合成好的握手头（含鉴权注入的头）。
#[derive(Debug, Clone)]
pub struct WsRequest {
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub verify_tls: bool,
    pub timeout: Duration,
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
pub struct WsMessage {
    pub dir: WsDir,
    pub kind: WsKind,
    pub data: Vec<u8>,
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
    let head: String = url.trim_start().chars().take(6).collect();
    let lower = head.to_ascii_lowercase();
    lower.starts_with("ws://") || lower.starts_with("wss://")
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
    })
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
    let connector = tls_connector(req.verify_tls)?;
    let started = std::time::Instant::now();
    let fut = tokio_tungstenite::connect_async_tls_with_config(
        request,
        None,
        true,
        Some(tokio_tungstenite::Connector::Rustls(connector)),
    );
    let (stream, response) = match tokio::time::timeout(req.timeout, fut).await {
        Err(_) => return Err(WsError::Timeout),
        Ok(Err(e)) => return Err(map_error(e)),
        Ok(Ok(v)) => v,
    };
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
            _ = tokio::time::sleep_until(close_deadline.unwrap_or_else(tokio::time::Instant::now)), if closing => {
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

/// 与 reqwest 同一套 rustls（aws-lc-rs）；校验开启时用平台根证书（与 reqwest 行为一致）
fn tls_connector(verify: bool) -> Result<std::sync::Arc<rustls::ClientConfig>, WsError> {
    use rustls_platform_verifier::BuilderVerifierExt;
    let provider = std::sync::Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let builder = rustls::ClientConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()
        .map_err(|e| WsError::Connect(e.to_string()))?;
    let config = if verify {
        builder
            .with_platform_verifier()
            .map_err(|e| WsError::Connect(e.to_string()))?
            .with_no_client_auth()
    } else {
        builder
            .dangerous()
            .with_custom_certificate_verifier(std::sync::Arc::new(NoVerify(provider)))
            .with_no_client_auth()
    };
    Ok(std::sync::Arc::new(config))
}

/// 设置里关闭了证书校验（本地自签服务）：接受任何证书，但签名仍按算法校验格式
#[derive(Debug)]
struct NoVerify(std::sync::Arc<rustls::crypto::CryptoProvider>);

impl rustls::client::danger::ServerCertVerifier for NoVerify {
    fn verify_server_cert(
        &self,
        _end_entity: &rustls::pki_types::CertificateDer<'_>,
        _intermediates: &[rustls::pki_types::CertificateDer<'_>],
        _server_name: &rustls::pki_types::ServerName<'_>,
        _ocsp_response: &[u8],
        _now: rustls::pki_types::UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        Ok(rustls::client::danger::ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &rustls::pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.0.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &rustls::pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.0.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

#[cfg(test)]
mod tests;
