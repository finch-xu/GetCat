//! HTTP/3（QUIC）发送：请求选项里选了 HTTP/3 的请求走这里，其余仍走 reqwest。
//!
//! reqwest 的 h3 支持还要 `--cfg reqwest_unstable` 才能编译，这里直接用它底下同一套
//! quinn + h3（rustls / aws-lc-rs 也与 reqwest 共用）。请求仍由 reqwest 的 builder 组装
//! （头、multipart、文件流），只是最后一步换成在 QUIC 连接上发出；响应转成与 reqwest
//! 路径同一种 [`Incoming`]，之后的接收、落盘、进度完全共用。
//!
//! reqwest 在 client 里替我们做的几件事，这里自己补上：默认请求头、Cookie 罐、跳转、
//! 总超时、响应解压。限制：只支持 https（QUIC 必须加密），不走代理（HTTP 代理转发不了
//! UDP；直连会绕开用户以为在走的代理，所以宁可报错）。
//!
//! 时间轴：DNS 照常；QUIC 把传输握手与 TLS 握手合在一次往返里，所以「TCP」一段几乎为零，
//! 整个握手都计在「TLS」里。握手跑在 quinn 自己的驱动任务里，协商参数经
//! [`QUIC_SINK`] 转交，握手因此串行（同一时刻只握一个，连接建好后可以并发复用）。

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::sync::Notify;

use bytes::{Buf, Bytes};
use futures::stream::{BoxStream, StreamExt};
use http_body_util::BodyExt;
use reqwest::header::{
    CONTENT_ENCODING, CONTENT_LENGTH, COOKIE, HeaderMap, HeaderValue, LOCATION, SET_COOKIE,
};
use reqwest::{Method, StatusCode};
use url::Url;

use super::tls_config::QUIC_SINK;
use super::{CONNECT_TIMEOUT, Incoming, RequestError, goes_direct, trace};
use crate::cookies::SharedJar;
use crate::model::ProxySettings;

/// 从 reqwest client 的配置里搬过来的、reqwest 原本替我们处理的那些行为。
#[derive(Debug, Clone)]
pub(crate) struct H3Settings {
    pub timeout: Option<Duration>,
    pub follow_redirects: bool,
    pub max_redirects: u32,
    /// 自动解压 gzip / br / zstd（关掉 Accept-Encoding 默认头时一并关闭，与 reqwest 路径一致）
    pub decompress: bool,
    /// 默认请求头（vacant-entry 合并：请求自己写了同名头就不加）
    pub defaults: HeaderMap,
    pub proxy: ProxySettings,
    /// 不复用连接
    pub fresh_connection: bool,
    /// Host DNS resolve overrides.
    pub resolve_overrides: std::sync::Arc<super::connect::ResolveOverrides>,
}

type SendRequest = h3::client::SendRequest<h3_quinn::OpenStreams, Bytes>;
type RecvStream = h3::client::RequestStream<h3_quinn::BidiStream<Bytes>, Bytes>;

/// Maximum number of reusable HTTP/3 connections cached per [`H3Client`].
const MAX_H3_CONNS: usize = 128;
/// Idle expiration window for cached HTTP/3 connections.
const H3_CONN_IDLE_TTL: Duration = Duration::from_secs(10 * 60);

/// 一条建好的 HTTP/3 连接。克隆共享同一连接。
#[derive(Clone)]
struct Conn {
    send: SendRequest,
    quic: quinn::Connection,
}

struct CachedH3Conn {
    conn: Conn,
    last_used: Instant,
}

pub(crate) struct H3Client {
    /// TLS 配置失败（如 HTTP/3 + 只用 TLS 1.2）时在发送时报错
    config: Result<quinn::ClientConfig, String>,
    settings: H3Settings,
    jar: Option<SharedJar>,
    /// IPv4 / IPv6 各一个 UDP 端点，第一次用到时建
    endpoints: tokio::sync::Mutex<HashMap<bool, quinn::Endpoint>>,
    /// scheme://host:port → 可复用的连接（带容量与过期淘汰，关闭时按 stable_id 精准清理）
    conns: Arc<tokio::sync::Mutex<HashMap<String, CachedH3Conn>>>,
    /// Per-authority single-flight waiters so concurrent first requests coalesce connection setup.
    inflight_connects: Mutex<HashMap<String, Arc<Notify>>>,
}

/// The dialing future can be dropped at any await, including while waiting for the QUIC lock.
/// Keep registration synchronous so cancellation releases the slot and wakes all followers.
struct DialGuard<'a> {
    client: &'a H3Client,
    key: &'a str,
}

impl Drop for DialGuard<'_> {
    fn drop(&mut self) {
        let notify = self
            .client
            .inflight_connects
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(self.key);
        if let Some(notify) = notify {
            notify.notify_waiters();
        }
    }
}

impl std::fmt::Debug for H3Client {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("H3Client")
            .field("settings", &self.settings)
            .finish_non_exhaustive()
    }
}

/// HTTP/2、HTTP/3 禁止的逐跳头：原样转发会被对端当成协议错误。
const HOP_BY_HOP: &[&str] = &[
    "connection",
    "keep-alive",
    "proxy-connection",
    "transfer-encoding",
    "upgrade",
    "host",
];

impl H3Client {
    pub(crate) fn new(
        tls: Result<rustls::ClientConfig, String>,
        settings: H3Settings,
        jar: Option<SharedJar>,
    ) -> H3Client {
        let config = tls.and_then(|tls| {
            let quic = quinn::crypto::rustls::QuicClientConfig::try_from(tls)
                .map_err(|e| e.to_string())?;
            Ok(quinn::ClientConfig::new(std::sync::Arc::new(quic)))
        });
        H3Client {
            config,
            settings,
            jar,
            endpoints: Default::default(),
            conns: Default::default(),
            inflight_connects: Default::default(),
        }
    }

    /// 发出 `req`（已由 reqwest builder 组装好），跟随跳转，返回最后一跳的响应。
    pub(crate) async fn send(&self, mut req: reqwest::Request) -> Result<Incoming, RequestError> {
        if req.url().scheme() != "https" {
            return Err(RequestError::Unsupported(
                "HTTP/3 only works with https URLs".to_string(),
            ));
        }
        if !goes_direct(req.url(), &self.settings.proxy) {
            return Err(RequestError::Unsupported(
                "HTTP/3 can't go through a proxy; turn the proxy off for this host or pick another protocol"
                    .to_string(),
            ));
        }
        let deadline = self
            .settings
            .timeout
            .map(|t| tokio::time::Instant::now() + t);
        let mut body = req.body_mut().take();
        // 内存里的请求体可以在 307 / 308 时重发；流式的（文件、multipart）不行
        let replay = body
            .as_ref()
            .and_then(|b| b.as_bytes())
            .map(Bytes::copy_from_slice);
        let streamed = body.is_some() && replay.is_none();
        let mut method = req.method().clone();
        let mut url = req.url().clone();
        let mut headers = req.headers().clone();
        if let Some(bytes) = &replay
            && !headers.contains_key(CONTENT_LENGTH)
        {
            headers.insert(CONTENT_LENGTH, HeaderValue::from(bytes.len()));
        }
        let mut redirects = 0u32;
        loop {
            let (resp, stream, conn) = under(
                deadline,
                self.send_one(&method, &url, &headers, body.take()),
            )
            .await?;
            let status = resp.status();
            if let Some(jar) = &self.jar {
                let mut cookies = resp.headers().get_all(SET_COOKIE).iter();
                reqwest::cookie::CookieStore::set_cookies(jar, &mut cookies, &url);
            }
            let next = self
                .settings
                .follow_redirects
                .then(|| redirect_target(status, resp.headers(), &url))
                .flatten();
            if let Some(next) = next {
                let rewrite_to_get = status == StatusCode::SEE_OTHER
                    || (matches!(status, StatusCode::MOVED_PERMANENTLY | StatusCode::FOUND)
                        && method == Method::POST);
                // 307 / 308 要原样重发请求体：流式请求体重发不了，就把这次的跳转响应交给用户
                let can_follow = rewrite_to_get || !streamed;
                if can_follow {
                    if redirects >= self.settings.max_redirects {
                        return Err(RequestError::Other(
                            "error following redirect: too many redirects".to_string(),
                        ));
                    }
                    redirects += 1;
                    trace::redirect(status.as_u16(), next.as_str());
                    if rewrite_to_get {
                        method = Method::GET;
                        for name in ["content-type", "content-length", "content-encoding"] {
                            headers.remove(name);
                        }
                    } else {
                        body = replay.clone().map(reqwest::Body::from);
                    }
                    // 跨主机跳转不带凭据（与 reqwest 的处理一致）
                    if next.host_str() != url.host_str()
                        || next.port_or_known_default() != url.port_or_known_default()
                    {
                        for name in [
                            "authorization",
                            "cookie",
                            "proxy-authorization",
                            "www-authenticate",
                        ] {
                            headers.remove(name);
                        }
                    }
                    drop(stream);
                    url = next;
                    continue;
                }
            }
            return Ok(self.incoming(resp, stream, conn, url, deadline));
        }
    }

    /// 在（可能复用的）连接上发一个请求，等到响应头。
    async fn send_one(
        &self,
        method: &Method,
        url: &Url,
        headers: &HeaderMap,
        body: Option<reqwest::Body>,
    ) -> Result<(http::Response<()>, RecvStream, Conn), RequestError> {
        let conn = self.connection(url).await?;
        let mut request = http::Request::builder()
            .method(method.clone())
            .uri(url.as_str())
            .version(http::Version::HTTP_3)
            .body(())
            .map_err(|e| RequestError::InvalidUrl(e.to_string()))?;
        let out = request.headers_mut();
        for (name, value) in headers {
            if !HOP_BY_HOP.contains(&name.as_str()) {
                out.append(name.clone(), value.clone());
            }
        }
        for (name, value) in &self.settings.defaults {
            if !HOP_BY_HOP.contains(&name.as_str()) && !out.contains_key(name) {
                out.insert(name.clone(), value.clone());
            }
        }
        if !out.contains_key(COOKIE)
            && let Some(cookie) = self
                .jar
                .as_ref()
                .and_then(|jar| reqwest::cookie::CookieStore::cookies(jar, url))
        {
            out.insert(COOKIE, cookie);
        }

        let mut send = conn.send.clone();
        let mut stream = send.send_request(request).await.map_err(h3_err)?;
        if let Some(mut body) = body {
            while let Some(frame) = body.frame().await {
                let frame = frame.map_err(|e| RequestError::FileBody(e.to_string()))?;
                if let Ok(data) = frame.into_data()
                    && !data.is_empty()
                {
                    stream.send_data(data).await.map_err(h3_err)?;
                }
            }
        }
        stream.finish().await.map_err(h3_err)?;
        let resp = stream.recv_response().await.map_err(h3_err)?;
        Ok((resp, stream, conn))
    }

    /// 取（或新建）到 `url` 主机的连接。新建时记下 DNS / 握手阶段与协商参数。
    async fn connection(&self, url: &Url) -> Result<Conn, RequestError> {
        let key = super::authority(url);
        if self.settings.fresh_connection {
            return self.dial_connection(url, &key).await;
        }
        loop {
            if let Some(conn) = self.take_live_cached_conn(&key).await {
                return Ok(conn);
            }
            let waiter = {
                let mut inflight = self
                    .inflight_connects
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                // Subscribe before releasing the lock so a fast dial cannot race the waiter.
                if let Some(existing) = inflight.get(&key) {
                    Some(Arc::clone(existing).notified_owned())
                } else {
                    inflight.insert(key.clone(), Arc::new(Notify::new()));
                    None
                }
            };
            if let Some(waiter) = waiter {
                waiter.await;
                continue;
            }
            let _guard = DialGuard {
                client: self,
                key: &key,
            };
            // A previous leader may have populated the cache between lookup and registration.
            if let Some(conn) = self.take_live_cached_conn(&key).await {
                return Ok(conn);
            }
            return self.dial_connection(url, &key).await;
        }
    }

    async fn take_live_cached_conn(&self, key: &str) -> Option<Conn> {
        let now = Instant::now();
        let mut conns = self.conns.lock().await;
        conns.retain(|_, entry| {
            entry.conn.quic.close_reason().is_none()
                && now.saturating_duration_since(entry.last_used) < H3_CONN_IDLE_TTL
        });
        let entry = conns.get_mut(key)?;
        entry.last_used = now;
        Some(entry.conn.clone())
    }

    async fn dial_connection(&self, url: &Url, key: &str) -> Result<Conn, RequestError> {
        let host = url
            .host_str()
            .ok_or_else(|| RequestError::InvalidUrl(url.to_string()))?
            .trim_start_matches('[')
            .trim_end_matches(']')
            .to_string();
        let port = url.port_or_known_default().unwrap_or(443);

        trace::dns_start();
        let addr =
            if let Some(overridden) = self.settings.resolve_overrides.lookup(&host, Some(port)) {
                trace::dns_end();
                overridden
                    .into_iter()
                    .min_by_key(|a| a.is_ipv6())
                    .ok_or_else(|| RequestError::Dns(format!("no address for {host}")))?
            } else {
                let resolved = tokio::net::lookup_host((host.as_str(), port)).await;
                trace::dns_end();
                // IPv4 优先：TCP 有 happy eyeballs 兜底，QUIC 这里只试一个地址，
                // 客户端 IPv6 不通时（很常见）会一直等到超时
                resolved
                    .map_err(|e| RequestError::Dns(e.to_string()))?
                    .min_by_key(|a| a.is_ipv6())
                    .ok_or_else(|| RequestError::Dns(format!("no address for {host}")))?
            };
        let endpoint = self.endpoint(addr).await?;
        let config = self.config.clone().map_err(RequestError::Tls)?;

        // 握手串行：QUIC_SINK 一次只装得下一次握手的参数
        let guard = QUIC_SINK.handshake.lock().await;
        QUIC_SINK.reset();
        trace::connect_start();
        // QUIC 的第一个包就带着 ClientHello：握手从这里开始
        trace::tls_start();
        let connecting = endpoint
            .connect_with(config, addr, &host)
            .map_err(|e| RequestError::Other(format!("QUIC: {e}")))?;
        let result = tokio::time::timeout(CONNECT_TIMEOUT, connecting).await;
        let (group, suite) = QUIC_SINK.take();
        drop(guard);
        let quic = match result {
            Ok(Ok(quic)) => quic,
            Ok(Err(e)) => {
                trace::connect_end(false);
                return Err(connection_err(e));
            }
            Err(_) => {
                trace::connect_end(false);
                return Err(RequestError::Timeout);
            }
        };
        // 记进本任务的追踪：之后与 reqwest 路径一样由 connection_info 取用并按主机缓存
        if let Some(group) = group {
            trace::key_exchange(group);
        }
        if let Some(suite) = suite {
            trace::cipher_suite(suite, true);
        }
        trace::connect_end(true);

        let (mut driver, send) = h3::client::new(h3_quinn::Connection::new(quic.clone()))
            .await
            .map_err(|e| RequestError::Other(format!("HTTP/3: {e}")))?;
        let stable_id = quic.stable_id();
        let conns_for_close = Arc::downgrade(&self.conns);
        let key_for_close = key.to_string();
        let reusable = !self.settings.fresh_connection;
        // 连接级的控制流要有人一直驱动；连接关闭时按连接身份精准清理缓存项，避免旧回调误删新连接
        tokio::spawn(async move {
            let _ = std::future::poll_fn(|cx| driver.poll_close(cx)).await;
            if reusable && let Some(conns) = conns_for_close.upgrade() {
                let mut map = conns.lock().await;
                if map
                    .get(&key_for_close)
                    .is_some_and(|c| c.conn.quic.stable_id() == stable_id)
                {
                    map.remove(&key_for_close);
                }
            }
        });
        let conn = Conn { send, quic };
        if reusable {
            let now = Instant::now();
            let mut conns = self.conns.lock().await;
            conns.retain(|_, entry| {
                entry.conn.quic.close_reason().is_none()
                    && now.saturating_duration_since(entry.last_used) < H3_CONN_IDLE_TTL
            });
            if !conns.contains_key(key)
                && conns.len() >= MAX_H3_CONNS
                && let Some(lru_key) = conns
                    .iter()
                    .min_by_key(|(_, entry)| entry.last_used)
                    .map(|(k, _)| k.clone())
            {
                conns.remove(&lru_key);
            }
            conns.insert(
                key.to_string(),
                CachedH3Conn {
                    conn: conn.clone(),
                    last_used: now,
                },
            );
        }
        Ok(conn)
    }

    async fn endpoint(&self, addr: SocketAddr) -> Result<quinn::Endpoint, RequestError> {
        let v6 = addr.is_ipv6();
        let mut endpoints = self.endpoints.lock().await;
        if let Some(endpoint) = endpoints.get(&v6) {
            return Ok(endpoint.clone());
        }
        let bind: SocketAddr = if v6 {
            (std::net::Ipv6Addr::UNSPECIFIED, 0).into()
        } else {
            (std::net::Ipv4Addr::UNSPECIFIED, 0).into()
        };
        let endpoint = quinn::Endpoint::client(bind)
            .map_err(|e| RequestError::Other(format!("QUIC: can't open a UDP socket: {e}")))?;
        endpoints.insert(v6, endpoint.clone());
        Ok(endpoint)
    }

    /// 响应头 + 流式 body → [`Incoming`]。body 流持有连接的一个 `SendRequest`：
    /// h3 在最后一个 `SendRequest` 被 drop 时关闭连接，不复用连接时得撑到正文收完。
    fn incoming(
        &self,
        resp: http::Response<()>,
        stream: RecvStream,
        conn: Conn,
        url: Url,
        deadline: Option<tokio::time::Instant>,
    ) -> Incoming {
        let (parts, ()) = resp.into_parts();
        let mut headers = parts.headers;
        let peer_cert = conn
            .quic
            .peer_identity()
            .and_then(|id| {
                id.downcast::<Vec<rustls::pki_types::CertificateDer<'static>>>()
                    .ok()
            })
            .and_then(|chain| chain.first().map(|c| c.to_vec()));
        let remote_addr = Some(conn.quic.remote_address());

        let raw = body_stream(stream, conn.send, deadline);
        let encoding = headers
            .get(CONTENT_ENCODING)
            .and_then(|v| v.to_str().ok())
            .map(|v| v.trim().to_ascii_lowercase());
        let (body, content_length) = match encoding.as_deref() {
            Some(enc @ ("gzip" | "br" | "zstd")) if self.settings.decompress => {
                // 解压后的正文：原来的编码与长度都不再成立（与 reqwest 的处理一致）
                headers.remove(CONTENT_ENCODING);
                headers.remove(CONTENT_LENGTH);
                (decode(raw, enc), None)
            }
            _ => {
                let len = headers
                    .get(CONTENT_LENGTH)
                    .and_then(|v| v.to_str().ok())
                    .and_then(|v| v.parse().ok());
                (raw, len)
            }
        };
        Incoming {
            status: parts.status,
            headers,
            version: reqwest::Version::HTTP_3,
            url,
            remote_addr,
            peer_cert,
            content_length,
            body,
        }
    }
}

/// 跳转目标：3xx + 能解析的 Location。
fn redirect_target(status: StatusCode, headers: &HeaderMap, base: &Url) -> Option<Url> {
    if !matches!(
        status,
        StatusCode::MOVED_PERMANENTLY
            | StatusCode::FOUND
            | StatusCode::SEE_OTHER
            | StatusCode::TEMPORARY_REDIRECT
            | StatusCode::PERMANENT_REDIRECT
    ) {
        return None;
    }
    let location = headers.get(LOCATION)?.to_str().ok()?;
    base.join(location).ok()
}

async fn under<T>(
    deadline: Option<tokio::time::Instant>,
    fut: impl Future<Output = Result<T, RequestError>>,
) -> Result<T, RequestError> {
    match deadline {
        Some(deadline) => tokio::time::timeout_at(deadline, fut)
            .await
            .map_err(|_| RequestError::Timeout)?,
        None => fut.await,
    }
}

type ByteStream = BoxStream<'static, Result<Bytes, RequestError>>;

fn body_stream(
    stream: RecvStream,
    keep_alive: SendRequest,
    deadline: Option<tokio::time::Instant>,
) -> ByteStream {
    // 出错后不再读：状态里的流换成 None
    futures::stream::unfold(Some((stream, keep_alive)), move |state| async move {
        let (mut stream, keep_alive) = state?;
        let next = under(deadline, async { stream.recv_data().await.map_err(h3_err) }).await;
        match next {
            Ok(Some(mut buf)) => {
                let bytes = buf.copy_to_bytes(buf.remaining());
                Some((Ok(bytes), Some((stream, keep_alive))))
            }
            Ok(None) => None,
            Err(e) => Some((Err(e), None)),
        }
    })
    .boxed()
}

/// 按 Content-Encoding 流式解压。
fn decode(raw: ByteStream, encoding: &str) -> ByteStream {
    use async_compression::tokio::bufread::{BrotliDecoder, GzipDecoder, ZstdDecoder};
    use tokio_util::io::{ReaderStream, StreamReader};

    let reader = StreamReader::new(raw.map(|r| r.map_err(std::io::Error::other)));
    let map = |r: std::io::Result<Bytes>| {
        r.map_err(|e| RequestError::Other(format!("error decoding response body: {e}")))
    };
    match encoding {
        "gzip" => ReaderStream::new(GzipDecoder::new(reader)).map(map).boxed(),
        "br" => ReaderStream::new(BrotliDecoder::new(reader))
            .map(map)
            .boxed(),
        _ => ReaderStream::new(ZstdDecoder::new(reader)).map(map).boxed(),
    }
}

fn h3_err(e: impl std::fmt::Display) -> RequestError {
    RequestError::Other(format!("HTTP/3: {e}"))
}

fn connection_err(e: quinn::ConnectionError) -> RequestError {
    if matches!(e, quinn::ConnectionError::TimedOut) {
        return RequestError::Timeout;
    }
    let text = e.to_string();
    let lower = text.to_ascii_lowercase();
    // QUIC 把 TLS 告警编码成 0x1xx 的 CRYPTO_ERROR，文案里带 "crypto" / 告警名
    if lower.contains("crypto")
        || lower.contains("tls")
        || lower.contains("certificate")
        || lower.contains("alert")
        || lower.contains("handshake")
    {
        RequestError::Tls(format!("QUIC: {text}"))
    } else {
        RequestError::Other(format!("QUIC: {text}"))
    }
}
