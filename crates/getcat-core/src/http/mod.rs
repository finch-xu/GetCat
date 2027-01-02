//! HTTP 引擎：把 RequestDraft 变成 reqwest 请求，流式接收响应并上报进度。

pub(crate) mod connect;
mod diagnostics;
#[cfg(test)]
mod diagnostics_tests;
mod error;
mod http3;
#[cfg(test)]
mod http3_tests;
mod probe;
pub(crate) mod tls_config;
mod trace;
#[cfg(test)]
mod trace_tests;

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use bytes::Bytes;
use futures::StreamExt;
use reqwest::header::{
    ACCEPT_ENCODING, CONTENT_LENGTH, CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue,
};
use tokio::io::AsyncWriteExt;
use tokio::sync::mpsc;
use url::Url;

pub use diagnostics::{HstsInfo, HstsStatus, ResponseDiagnostics};
pub use error::RequestError;
pub use probe::{ProbeError, ProbeOutcome, ProbeReport, goes_direct, probe as probe_tls};
pub(crate) use probe::{ProbeVariant, probe_tls_variant};
pub(crate) use tls_config::NoVerify;
pub use tls_config::{TlsOptions, client_config, traced_provider};
pub use trace::{ConnTrace, Hop, Phase, PhaseKind, Timeline, TlsDetails, is_post_quantum_group};

use connect::{ResolveOverrides, TracingLayer, TracingResolver};

use crate::auth::digest;
use crate::auth::jwt::{self, JwtConfig};
use crate::auth::oauth2::{self, OAuth2Config, TokenStore};
use crate::auth::sigv4::{self, SigV4Config};
use crate::body::spill::{HEAD_BYTES, SpillFile};
use crate::client_cert::{self, ClientSet};
use crate::cookies::SharedJar;
use crate::dns::{DnsDetails, DnsSource, GetCatDnsResolver};
use crate::model::{
    ApiKeyLocation, AuthConfig, BodyKind, ClientKey, ConnectionInfo, FormValue, HttpVersionPref,
    Method, ProxyMode, ProxySettings, RawFormat, RequestDraft, RequestOptions, RequestSettings,
    ResponseMeta, TlsVersionPref,
};
use crate::tls;
use crate::url::build_url;

pub const USER_AGENT_VALUE: &str = concat!("GetCat/", env!("CARGO_PKG_VERSION"));

/// 每次请求自动带上的默认请求头，作为 reqwest 的 client 级 default headers 下发。
/// 值固定不可编辑，用户只能整条开关（见 [`RequestSettings::disabled_default_headers`]）。
/// 数组顺序即界面上的展示顺序。
///
/// 合并语义由 reqwest 负责：发请求时以 vacant-entry 方式合入，所以请求自己填的
/// 同名 header 天然优先，这里不需要任何合并代码。
///
/// 几条值得记下的取舍：
/// - `Accept-Encoding` 的取值必须与本 crate 开启的解压 feature 一致（gzip / brotli /
///   zstd，**没有** deflate）。多报一个 deflate，服务端真回 `Content-Encoding: deflate`
///   时解压中间件会走 identity 分支，响应体直接变成一堆压缩字节。
/// - `Connection` 对 HTTP/1.1 而言是协议默认、对 HTTP/2 会被 hyper 静默剔除，
///   两边都不产生实际效果；留着只是为了让这份「默认发了什么」的清单是完整的。
pub const DEFAULT_HEADERS: &[(&str, &str)] = &[
    ("Accept", "*/*"),
    ("Accept-Encoding", "gzip, br, zstd"),
    ("User-Agent", USER_AGENT_VALUE),
    ("Connection", "keep-alive"),
];

/// `DEFAULT_HEADERS` 里那条 `Accept-Encoding` 的 key，`build_client_tuned` 要单独认它。
const ACCEPT_ENCODING_KEY: &str = "accept-encoding";

/// 某条默认头是否启用。`disabled` 存的是小写 key。
pub fn default_header_enabled(disabled: &[String], key: &str) -> bool {
    !disabled.iter().any(|d| d.eq_ignore_ascii_case(key))
}
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
pub const PROGRESS_INTERVAL: Duration = Duration::from_millis(100);
pub const PROGRESS_INTERVAL_QUALITY: Duration = Duration::from_millis(16);
/// 响应体驻留内存的阈值；超过即落盘为 `BodyStore::Spilled`，没有总上限。
pub const MAX_BODY_BYTES: u64 = 64 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OutboundBody {
    Empty,
    Bytes {
        content_type: String,
        data: Vec<u8>,
    },
    /// multipart/form-data：文本 part 直接带值；文件 part 发送时打开、定长流式，内容不进内存。
    Multipart {
        parts: Vec<OutboundPart>,
    },
    /// 整文件流式上传（binary）：发送时打开、按块读取，内容不进内存。
    File {
        path: PathBuf,
        content_type: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OutboundPart {
    Text {
        name: String,
        value: String,
    },
    File {
        name: String,
        path: PathBuf,
        /// None 表示按扩展名猜。
        content_type: Option<String>,
    },
}

#[derive(Debug, Clone)]
pub struct HttpRequest {
    pub method: Method,
    pub url: Url,
    pub headers: Vec<(String, String)>,
    pub body: OutboundBody,
    /// Digest 凭据：发送时遇到 401 challenge 才用得上（见 [`execute`]）。
    pub digest: Option<Credentials>,
    /// AWS SigV4：发送前对最终请求签名。
    pub sigv4: Option<SigV4Config>,
    /// OAuth 2.0：发送前取令牌（见 [`oauth2::ensure_token`]）。
    pub oauth2: Option<OAuth2Config>,
    /// Dynamic JWT Bearer: signed at send time (see [`jwt::sign_jwt`]).
    pub jwt: Option<JwtConfig>,
    /// 令牌缓存；app 在发送前挂上全局的那份，None 时用一次性的空缓存（每次都重新获取）。
    pub tokens: Option<TokenStore>,
    /// Per-request execution overrides (timeout, redirects, URL encoding, etc.).
    pub options: RequestOptions,
}

/// 用户名 + 密码。`Debug` 不打印密码，免得进日志。
#[derive(Clone, PartialEq, Eq)]
pub struct Credentials {
    pub username: String,
    pub password: String,
}

impl std::fmt::Debug for Credentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Credentials")
            .field("username", &self.username)
            .field("password", &"***")
            .finish()
    }
}

/// 响应体存储。
#[derive(Debug, Clone)]
pub enum BodyStore {
    /// ≤ MAX_BODY_BYTES：全部在内存。`Bytes` 由接收缓冲 `freeze()` 而来，不再整体拷贝一次。
    Memory(Bytes),
    /// > MAX_BODY_BYTES：内容在临时文件，内存只保留前 HEAD_BYTES
    Spilled {
        file: Arc<SpillFile>,
        len: u64,
        head: Arc<[u8]>,
    },
}

impl BodyStore {
    /// 驻留内存的响应体；`Vec<u8>` / `&'static [u8]` 零拷贝接管（测试用，免去调用方导入 `bytes`）。
    pub fn in_memory(bytes: impl Into<Bytes>) -> BodyStore {
        BodyStore::Memory(bytes.into())
    }

    pub fn len(&self) -> u64 {
        match self {
            BodyStore::Memory(b) => b.len() as u64,
            BodyStore::Spilled { len, .. } => *len,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn is_spilled(&self) -> bool {
        matches!(self, BodyStore::Spilled { .. })
    }

    /// 全部字节；仅 Memory 有。
    pub fn memory(&self) -> Option<&[u8]> {
        match self {
            BodyStore::Memory(b) => Some(&b[..]),
            BodyStore::Spilled { .. } => None,
        }
    }

    /// Cheap reference-counted handle to the in-memory bytes; `None` when spilled to disk.
    pub fn memory_bytes(&self) -> Option<Bytes> {
        match self {
            BodyStore::Memory(b) => Some(b.clone()),
            BodyStore::Spilled { .. } => None,
        }
    }

    /// 前 `n` 字节：Memory 取切片；Spilled 取 head 的切片（最多 HEAD_BYTES）。
    pub fn head(&self, n: usize) -> &[u8] {
        let bytes: &[u8] = match self {
            BodyStore::Memory(b) => b,
            BodyStore::Spilled { head, .. } => head,
        };
        &bytes[..bytes.len().min(n)]
    }

    /// 落盘文件路径；仅 Spilled 有。
    pub fn path(&self) -> Option<&Path> {
        match self {
            BodyStore::Memory(_) => None,
            BodyStore::Spilled { file, .. } => Some(file.path()),
        }
    }
}

/// Buffer size for spilled response writes to amortize tokio `spawn_blocking` dispatches.
const SPILL_WRITE_BUF_BYTES: usize = 256 * 1024;
/// Above this in-memory buffer capacity, chunked/unknown-length responses grow in fixed
/// [`SINK_GROWTH_STEP`] increments instead of 2× doubling.
const SINK_CHUNKED_THRESHOLD: usize = 16 * 1024 * 1024;
const SINK_GROWTH_STEP: usize = 8 * 1024 * 1024;
/// Shrink trailing unused capacity before freezing into `Bytes` if excess exceeds this threshold.
const SINK_SHRINK_EXCESS: usize = 4 * 1024 * 1024;

/// 接收端：先进内存，超过阈值时把已收内容写入临时文件并继续追加。
enum Sink {
    Memory(Vec<u8>),
    Disk {
        file: tokio::io::BufWriter<tokio::fs::File>,
        guard: SpillFile,
        head: Vec<u8>,
        len: u64,
    },
}

fn spill_err(e: std::io::Error) -> RequestError {
    RequestError::Spill(e.to_string())
}

impl Sink {
    fn with_capacity(expected: Option<u64>, threshold: u64) -> Sink {
        Sink::Memory(Vec::with_capacity(
            expected.unwrap_or(0).min(threshold) as usize
        ))
    }

    fn len(&self) -> u64 {
        match self {
            Sink::Memory(buf) => buf.len() as u64,
            Sink::Disk { len, .. } => *len,
        }
    }

    async fn push(&mut self, chunk: &[u8], threshold: u64) -> Result<(), RequestError> {
        let must_spill = matches!(
            self,
            Sink::Memory(buf) if (buf.len() + chunk.len()) as u64 > threshold
        );
        if must_spill {
            let Sink::Memory(buf) = std::mem::replace(self, Sink::Memory(Vec::new())) else {
                unreachable!("checked above");
            };
            let (guard, file) = SpillFile::create().map_err(spill_err)?;
            let mut file = tokio::io::BufWriter::with_capacity(
                SPILL_WRITE_BUF_BYTES,
                tokio::fs::File::from_std(file),
            );
            file.write_all(&buf).await.map_err(spill_err)?;
            let head = buf[..buf.len().min(HEAD_BYTES)].to_vec();
            *self = Sink::Disk {
                file,
                guard,
                head,
                len: buf.len() as u64,
            };
        }
        match self {
            Sink::Memory(buf) => {
                let needed = buf.len().saturating_add(chunk.len());
                if needed > buf.capacity() && buf.capacity() >= SINK_CHUNKED_THRESHOLD {
                    let cap_limit = usize::try_from(threshold).unwrap_or(usize::MAX);
                    let target = needed
                        .max(buf.capacity().saturating_add(SINK_GROWTH_STEP))
                        .min(cap_limit);
                    buf.reserve_exact(target.saturating_sub(buf.len()));
                }
                buf.extend_from_slice(chunk);
            }
            Sink::Disk {
                file, head, len, ..
            } => {
                file.write_all(chunk).await.map_err(spill_err)?;
                if head.len() < HEAD_BYTES {
                    let take = chunk.len().min(HEAD_BYTES - head.len());
                    head.extend_from_slice(&chunk[..take]);
                }
                *len += chunk.len() as u64;
            }
        }
        Ok(())
    }

    async fn finish(self) -> Result<BodyStore, RequestError> {
        match self {
            Sink::Memory(mut buf) => {
                if buf.capacity() - buf.len() > SINK_SHRINK_EXCESS {
                    buf.shrink_to_fit();
                }
                Ok(BodyStore::Memory(Bytes::from(buf)))
            }
            Sink::Disk {
                mut file,
                guard,
                head,
                len,
            } => {
                file.flush().await.map_err(spill_err)?;
                drop(file);
                Ok(BodyStore::Spilled {
                    file: Arc::new(guard),
                    len,
                    head: head.into(),
                })
            }
        }
    }
}

#[derive(Debug, Clone)]
pub struct HttpResponse {
    pub meta: ResponseMeta,
    pub body: BodyStore,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Progress {
    pub received: u64,
    pub total: Option<u64>,
    pub elapsed: Duration,
}

/// 发送期间回流给 UI 的事件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StreamEvent {
    /// 响应头已到达。UI 据 `content_type` 决定是否进入流式展示（SSE）。
    Head {
        status: u16,
        content_type: Option<String>,
    },
    /// 字节进度：节流到 ≤ 30 Hz、`try_send` 可丢。
    Progress(Progress),
    /// SSE 响应的 body 分片：逐块转发、不节流不丢弃（丢块会破坏事件解析）。
    /// 非 SSE 响应不发送此事件——大响应逐块过通道只是白拷贝。
    Chunk(bytes::Bytes),
    /// 时间轴快照：每完成一个阶段推一次（可丢，只取最新），失败时也会推最终一份。
    Timeline(Box<Timeline>),
}

/// Maximum number of hosts retained in [`Client::handshakes`].
const MAX_CACHED_HANDSHAKES: usize = 256;
/// Expiry window for cached TLS handshake summaries.
const HANDSHAKE_CACHE_TTL: Duration = Duration::from_secs(30 * 60);

#[derive(Clone, Debug)]
struct CachedHandshake {
    details: TlsDetails,
    recorded_at: Instant,
    last_used: Instant,
}

#[derive(Clone, Debug)]
struct CachedDns {
    details: DnsDetails,
    recorded_at: Instant,
    last_used: Instant,
}

/// 发请求用的 client：reqwest client + 这个 client 上最近的握手记录。
///
/// 握手记录用于连接复用的请求：复用时不握手、追踪里拿不到 TLS 参数，就用同一 client、
/// 同一主机最近一次握手的结果（标注「来自之前的握手」）。`Deref` 到 reqwest client，
/// 需要裸 reqwest client 的地方（OAuth 取令牌等）照常传 `&client`。
#[derive(Clone, Debug)]
pub struct Client {
    inner: reqwest::Client,
    verify_tls: bool,
    follow_redirects: bool,
    max_redirects: u32,
    timeout_secs: u64,
    proxy: ProxySettings,
    unix_socket: String,
    dns_resolver: Arc<GetCatDnsResolver>,
    handshakes: Arc<Mutex<HashMap<String, CachedHandshake>>>,
    dns_lookups: Arc<Mutex<HashMap<String, CachedDns>>>,
    /// 选了 HTTP/3 的 client：请求改由 quinn + h3 发出（reqwest client 仍留给取令牌等旁路请求）
    h3: Option<Arc<http3::H3Client>>,
    /// Deferred configuration error (e.g. unreadable custom CA PEM or Unix socket on non-Unix).
    init_error: Option<RequestError>,
}

impl Client {
    #[allow(clippy::too_many_arguments)]
    fn new(
        inner: reqwest::Client,
        verify_tls: bool,
        follow_redirects: bool,
        max_redirects: u32,
        timeout_secs: u64,
        proxy: ProxySettings,
        unix_socket: String,
        dns_resolver: Arc<GetCatDnsResolver>,
        init_error: Option<RequestError>,
    ) -> Client {
        Client {
            inner,
            verify_tls,
            follow_redirects,
            max_redirects,
            timeout_secs,
            proxy,
            unix_socket,
            dns_resolver,
            handshakes: Arc::default(),
            dns_lookups: Arc::default(),
            h3: None,
            init_error,
        }
    }

    /// Clears this client's in-memory custom DNS cache.
    pub fn clear_dns_cache(&self) {
        self.dns_resolver.clear_cache();
    }

    fn remember_dns(&self, authority: String, details: DnsDetails) {
        let now = Instant::now();
        let mut map = self.dns_lookups.lock().unwrap_or_else(|e| e.into_inner());
        map.retain(|_, entry| {
            now.saturating_duration_since(entry.recorded_at) < HANDSHAKE_CACHE_TTL
        });
        if !map.contains_key(&authority)
            && map.len() >= MAX_CACHED_HANDSHAKES
            && let Some(lru_key) = map
                .iter()
                .min_by_key(|(_, entry)| entry.last_used)
                .map(|(k, _)| k.clone())
        {
            map.remove(&lru_key);
        }
        map.insert(
            authority,
            CachedDns {
                details,
                recorded_at: now,
                last_used: now,
            },
        );
    }

    fn earlier_dns(&self, authority: &str) -> Option<DnsDetails> {
        let now = Instant::now();
        let mut map = self.dns_lookups.lock().unwrap_or_else(|e| e.into_inner());
        let expired = map.get(authority).is_some_and(|entry| {
            now.saturating_duration_since(entry.recorded_at) >= HANDSHAKE_CACHE_TTL
        });
        if expired {
            map.remove(authority);
            return None;
        }
        let entry = map.get_mut(authority)?;
        entry.last_used = now;
        let mut d = entry.details.clone();
        d.from_earlier_connection = true;
        Some(d)
    }

    fn remember_handshake(&self, authority: String, details: TlsDetails) {
        self.remember_handshake_with_limit(
            authority,
            details,
            MAX_CACHED_HANDSHAKES,
            HANDSHAKE_CACHE_TTL,
        );
    }

    fn remember_handshake_with_limit(
        &self,
        authority: String,
        details: TlsDetails,
        max_entries: usize,
        ttl: Duration,
    ) {
        let now = Instant::now();
        let mut map = self.handshakes.lock().unwrap_or_else(|e| e.into_inner());
        map.retain(|_, entry| now.saturating_duration_since(entry.recorded_at) < ttl);
        if !map.contains_key(&authority)
            && map.len() >= max_entries.max(1)
            && let Some(lru_key) = map
                .iter()
                .min_by_key(|(_, entry)| entry.last_used)
                .map(|(k, _)| k.clone())
        {
            map.remove(&lru_key);
        }
        map.insert(
            authority,
            CachedHandshake {
                details,
                recorded_at: now,
                last_used: now,
            },
        );
    }

    fn earlier_handshake(&self, authority: &str) -> Option<TlsDetails> {
        self.earlier_handshake_with_ttl(authority, HANDSHAKE_CACHE_TTL)
    }

    fn earlier_handshake_with_ttl(&self, authority: &str, ttl: Duration) -> Option<TlsDetails> {
        let now = Instant::now();
        let mut map = self.handshakes.lock().unwrap_or_else(|e| e.into_inner());
        let expired = map
            .get(authority)
            .is_some_and(|entry| now.saturating_duration_since(entry.recorded_at) >= ttl);
        if expired {
            map.remove(authority);
            return None;
        }
        let entry = map.get_mut(authority)?;
        entry.last_used = now;
        let mut d = entry.details.clone();
        d.from_earlier_handshake = true;
        Some(d)
    }
}

impl std::ops::Deref for Client {
    type Target = reqwest::Client;

    fn deref(&self) -> &reqwest::Client {
        &self.inner
    }
}

/// 默认设置的 client（测试与启动兜底）。
pub fn build_client() -> Client {
    build_client_with(&RequestSettings::default())
}

/// 按设置构建 client。设置改动后整个 client 要重建：超时、跳转策略与 TLS 校验
/// 都是 builder 级别的选项。`timeout_secs == 0` 表示不设总超时（连接超时仍然固定 10 s）。
pub fn build_client_with(settings: &RequestSettings) -> Client {
    build_one(settings, None, None, ClientKey::default())
}

/// 构建一个 client：`jar` 是共享 cookie 罐（None 表示不处理 cookie），`identity` 是客户端证书 PEM，
/// `key` 是请求选项里只能在 client 级定死的那几项（HTTP 版本、TLS 版本、后量子、连接复用）。
fn build_one(
    settings: &RequestSettings,
    jar: Option<&SharedJar>,
    identity: Option<&[u8]>,
    key: ClientKey,
) -> Client {
    let effective_http = if key.http_version == HttpVersionPref::Auto {
        settings.http_version
    } else {
        key.http_version
    };
    let effective_tls_version = if key.tls_version == TlsVersionPref::Auto {
        settings.tls_version
    } else {
        key.tls_version
    };
    let effective_post_quantum = key.post_quantum.unwrap_or(!settings.disable_post_quantum);
    let effective_verify_tls = key.verify_tls.unwrap_or(settings.verify_tls);
    let effective_proxy = key.proxy.as_ref().unwrap_or(&settings.proxy);
    let effective_resolve_list = match &key.resolve_overrides {
        Some((mode, list)) => {
            crate::model::merge_resolve_overrides(&settings.resolve_overrides, *mode, list)
        }
        None => settings.resolve_overrides.clone(),
    };
    // Redirects and total timeouts are enforced per request inside `execute_inner` so each
    // request can override follow_redirects, max_redirects, timeout_secs, method/auth/referer
    // behavior without exploding the cached client matrix.
    let redirect = reqwest::redirect::Policy::none();
    let disabled = &settings.disabled_default_headers;
    let mut defaults = HeaderMap::new();
    for (key, value) in DEFAULT_HEADERS {
        if !default_header_enabled(disabled, key) {
            continue;
        }
        // 常量表里的键值都是合法的，解析不出来只可能是改常量时写错了
        let name = HeaderName::from_bytes(key.as_bytes()).expect("default header name");
        let value = HeaderValue::from_static(value);
        defaults.insert(name, value);
    }
    // 关掉 Accept-Encoding 光是「不发这个头」没有用：解压中间件会在请求缺该头时
    // 自动补上。要真的拿到原始压缩字节，得连自动解压一起关。
    let decompress = default_header_enabled(disabled, ACCEPT_ENCODING_KEY);

    let resolve_overrides = Arc::new(ResolveOverrides::from_settings(&effective_resolve_list));
    let effective_dns = key.dns.resolve_against(&settings.dns);
    let dns_resolver = Arc::new(GetCatDnsResolver::new(
        effective_dns,
        resolve_overrides,
        settings.custom_ca_certs.clone(),
    ));
    let mut init_error: Option<RequestError> = None;

    let mut builder = reqwest::Client::builder()
        .connect_timeout(CONNECT_TIMEOUT)
        .default_headers(defaults.clone())
        .gzip(decompress)
        .brotli(decompress)
        .zstd(decompress)
        .redirect(redirect)
        .dns_resolver(TracingResolver::new(
            dns_resolver.clone(),
            key.fresh_connection,
        ))
        .connector_layer(TracingLayer)
        // 把对端证书塞进响应的 extensions；不开的话 TlsInfo 根本不会被记录，
        // 「证书」页签也就无从谈起
        .tls_info(true);
    // HTTP/3 的请求不走 reqwest；这个 reqwest client 只发旁路请求（取 OAuth 令牌等），按自动协商配
    let reqwest_http = match effective_http {
        HttpVersionPref::Http3 => HttpVersionPref::Auto,
        other => other,
    };
    let tls = TlsOptions {
        verify: effective_verify_tls,
        versions: effective_tls_version,
        post_quantum: effective_post_quantum,
        http: reqwest_http,
        custom_ca_certs: settings.custom_ca_certs.clone(),
    };
    match tls_config::client_config(&tls, identity) {
        Ok(config) => builder = builder.tls_backend_preconfigured(config),
        Err(err) => {
            // Fail closed when custom CA roots or disabled TLS verification were requested
            // (`build_verifier(false, ..)` does not touch OS roots anyway, so in practice this
            // fallback is only reachable when `effective_verify_tls` is true and the platform
            // verifier fails to initialize). Falling back to reqwest defaults keeps certificate
            // verification enabled.
            if !settings.custom_ca_certs.is_empty() || !effective_verify_tls {
                init_error = Some(RequestError::Tls(err));
            } else {
                tracing::warn!(%err, "custom TLS config unavailable; falling back to reqwest defaults");
                if let Some(identity) =
                    identity.and_then(|pem| reqwest::Identity::from_pem(pem).ok())
                {
                    builder = builder.identity(identity);
                }
            }
        }
    }
    builder = match reqwest_http {
        HttpVersionPref::Auto | HttpVersionPref::Http3 => builder,
        HttpVersionPref::Http1 => builder.http1_only(),
        // 对 https 是「ALPN 只提供 h2」，对明文 http 则是 h2c prior knowledge——
        // 后者多数服务端不支持，属于用户显式选 HTTP/2 的代价
        HttpVersionPref::Http2 => builder.http2_prior_knowledge(),
    };
    if key.fresh_connection {
        // 用完即关：每次请求都新建连接，时间轴能看到完整的 DNS / TCP / TLS
        builder = builder.pool_max_idle_per_host(0);
    }
    let unix_socket = key.unix_socket.trim();
    if !unix_socket.is_empty() {
        if effective_http == HttpVersionPref::Http3 {
            init_error.get_or_insert_with(|| {
                RequestError::Unsupported(
                    "HTTP/3 is not supported over Unix domain sockets".to_string(),
                )
            });
            builder = apply_proxy(builder, effective_proxy);
        } else {
            #[cfg(unix)]
            {
                builder = builder.unix_socket(unix_socket).no_proxy();
            }
            #[cfg(not(unix))]
            {
                init_error.get_or_insert_with(|| {
                    RequestError::Unsupported(
                        "Unix domain sockets are not supported on this platform".to_string(),
                    )
                });
                builder = apply_proxy(builder, effective_proxy);
            }
        }
    } else {
        builder = apply_proxy(builder, effective_proxy);
    }
    let effective_jar = match key.cookies_enabled {
        Some(false) => None,
        Some(true) => jar.map(|j| j.with_enabled_override(true)),
        None => {
            if let Some(j) = jar {
                j.set_enabled(settings.cookies_enabled);
            }
            jar.cloned()
        }
    };
    if let Some(ref jar) = effective_jar {
        builder = builder.cookie_provider(Arc::new(jar.clone()));
    }
    let mut client = Client::new(
        builder.build().expect("reqwest client"),
        effective_verify_tls,
        settings.follow_redirects,
        settings.max_redirects,
        settings.timeout_secs,
        effective_proxy.clone(),
        unix_socket.to_string(),
        dns_resolver.clone(),
        init_error,
    );
    if effective_http == HttpVersionPref::Http3 {
        let tls = TlsOptions {
            http: HttpVersionPref::Http3,
            ..tls
        };
        let h3 = http3::H3Settings {
            timeout: None,
            follow_redirects: false,
            max_redirects: 0,
            decompress,
            defaults: defaults.clone(),
            proxy: effective_proxy.clone(),
            fresh_connection: key.fresh_connection,
            dns_resolver,
        };
        client.h3 = Some(Arc::new(http3::H3Client::new(
            tls_config::client_config(&tls, identity),
            h3,
            effective_jar,
        )));
    }
    client
}

/// 按代理设置配置 builder。手动模式的地址在设置界面已校验；这里仍解析失败（比如变量展开后不合法）
/// 时**不**退回直连——用户以为在走代理，悄悄直连会泄露流量——而是指向一个必然连不上的代理，
/// 让请求明确失败。
fn apply_proxy(builder: reqwest::ClientBuilder, proxy: &ProxySettings) -> reqwest::ClientBuilder {
    match proxy.mode {
        ProxyMode::System => builder,
        ProxyMode::None => builder.no_proxy(),
        ProxyMode::Manual => {
            let no_proxy = reqwest::NoProxy::from_string(proxy.no_proxy.trim());
            let configured = proxy
                .validate()
                .ok()
                .and_then(|()| reqwest::Proxy::all(proxy.url.trim()).ok());
            let proxy = configured.unwrap_or_else(|| {
                tracing::warn!("invalid proxy URL; requests will fail instead of going direct");
                reqwest::Proxy::all(UNREACHABLE_PROXY).expect("static proxy URL")
            });
            builder.proxy(proxy.no_proxy(no_proxy))
        }
    }
}

/// 代理地址不合法时用的占位：保留地址的 0 端口，连接必然失败。
const UNREACHABLE_PROXY: &str = "http://127.0.0.1:0";

/// 一组按 [`ClientKey`] 懒构建的 client，共享设置、cookie 罐与客户端证书。
///
/// 走多 client 而不是 per-request 参数，是因为 HTTP 版本（ALPN）、TLS 版本、密钥交换组、
/// 连接池策略都只能在 builder 级定死。组合很多但实际用到的很少，所以第一次用到才构建；
/// `Client` 内部是 Arc、连接池按需建立，闲着的几乎不占资源。
#[derive(Clone)]
pub struct HttpClients {
    inner: Arc<ClientsInner>,
}

/// Maximum distinct [`ClientKey`] instances retained per [`HttpClients`] group.
const MAX_CACHED_CLIENTS: usize = 32;

struct ClientsInner {
    settings: RequestSettings,
    jar: Option<SharedJar>,
    identity: Option<Vec<u8>>,
    built: Mutex<HashMap<ClientKey, (Client, Instant)>>,
}

impl HttpClients {
    fn new(settings: &RequestSettings, jar: Option<&SharedJar>, identity: Option<Vec<u8>>) -> Self {
        // Defer building even the default client until first request so cold startup does not
        // synchronously load platform TLS trust stores or query OS proxy settings before first paint.
        HttpClients {
            inner: Arc::new(ClientsInner {
                settings: settings.clone(),
                jar: jar.cloned(),
                identity,
                built: Mutex::default(),
            }),
        }
    }

    pub fn get(&self, key: impl Into<ClientKey>) -> Client {
        let key = key.into();
        let now = Instant::now();
        let mut built = self.inner.built.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((client, last_used)) = built.get_mut(&key) {
            *last_used = now;
            return client.clone();
        }
        if built.len() >= MAX_CACHED_CLIENTS
            && let Some(lru_key) = built
                .iter()
                .min_by_key(|(_, (_, last_used))| *last_used)
                .map(|(k, _)| k.clone())
        {
            built.remove(&lru_key);
        }
        let client = build_one(
            &self.inner.settings,
            self.inner.jar.as_ref(),
            self.inner.identity.as_deref(),
            key.clone(),
        );
        built.insert(key, (client.clone(), now));
        client
    }

    /// Clears the in-memory custom DNS cache across every built client in this group.
    pub fn clear_dns_cache(&self) {
        let built = self.inner.built.lock().unwrap_or_else(|e| e.into_inner());
        for (client, _) in built.values() {
            client.clear_dns_cache();
        }
    }
}

/// 默认设置的一组 client（启动兜底）。
pub fn build_clients() -> HttpClients {
    build_clients_with(&RequestSettings::default())
}

pub fn build_clients_with(settings: &RequestSettings) -> HttpClients {
    build_clients_with_jar(settings, None)
}

/// 同一组里的 client 共用同一个 cookie 罐：换请求选项不该丢登录态。
pub fn build_clients_with_jar(settings: &RequestSettings, jar: Option<&SharedJar>) -> HttpClients {
    HttpClients::new(settings, jar, None)
}

/// 证书 + 私钥 PEM 能否被当作客户端身份（设置界面新增证书时的校验，与发送时同一道检查）。
pub fn check_identity_pem(pem: &[u8]) -> Result<(), String> {
    let opts = TlsOptions {
        verify: false,
        versions: TlsVersionPref::Auto,
        post_quantum: true,
        http: HttpVersionPref::Auto,
        custom_ca_certs: Vec::new(),
    };
    tls_config::client_config(&opts, Some(pem)).map(|_| ())
}

/// 默认 client 组 + 每条客户端证书一组带身份的 client。证书在这里读取；读不出来的记下错误，
/// 匹配到它的请求在发送时报 [`RequestError::ClientCert`]。
pub fn build_client_set(settings: &RequestSettings, jar: Option<&SharedJar>) -> ClientSet {
    let default = HttpClients::new(settings, jar, None);
    let certs = settings
        .client_certs
        .iter()
        .filter(|c| !c.host.trim().is_empty())
        .map(|cert| {
            let clients = client_cert::load_identity_pem(cert).and_then(|pem| {
                check_identity_pem(&pem)?;
                Ok(HttpClients::new(settings, jar, Some(pem)))
            });
            if let Err(err) = &clients {
                tracing::warn!(host = %cert.host, %err, "client certificate unavailable");
            }
            (cert.host.clone(), clients)
        })
        .collect();
    ClientSet::new(default, certs)
}

/// 协商到的版本的展示名。`{:?}` 会把 h2 印成 "HTTP/2.0"，这里统一成通用叫法。
fn version_label(version: reqwest::Version) -> String {
    match version {
        reqwest::Version::HTTP_09 => "HTTP/0.9".to_string(),
        reqwest::Version::HTTP_10 => "HTTP/1.0".to_string(),
        reqwest::Version::HTTP_11 => "HTTP/1.1".to_string(),
        reqwest::Version::HTTP_2 => "HTTP/2".to_string(),
        reqwest::Version::HTTP_3 => "HTTP/3".to_string(),
        other => format!("{other:?}"),
    }
}

pub fn prepare(draft: &RequestDraft) -> Result<HttpRequest, RequestError> {
    let mut url = build_url(draft).map_err(|e| match e {
        crate::url::UrlError::Empty => RequestError::EmptyUrl,
        crate::url::UrlError::Invalid(msg) => RequestError::InvalidUrl(msg),
    })?;

    let mut headers = Vec::new();
    for h in draft
        .headers
        .iter()
        .filter(|h| h.enabled && !h.key.trim().is_empty())
    {
        let key = h.key.trim();
        let value = h.value.trim();
        HeaderName::from_bytes(key.as_bytes())
            .map_err(|_| RequestError::InvalidHeader(key.to_string()))?;
        HeaderValue::from_str(value).map_err(|_| RequestError::InvalidHeader(key.to_string()))?;
        headers.push((key.to_string(), value.to_string()));
    }

    // 鉴权配置：按 vacant-entry 语义注入，用户在 Headers 里显式填写的同名头优先。
    let has_header = |headers: &[(String, String)], target: &str| {
        headers.iter().any(|(k, _)| k.eq_ignore_ascii_case(target))
    };
    let mut digest = None;
    let mut sigv4 = None;
    let mut oauth = None;
    let mut jwt = None;
    match &draft.auth {
        // 继承应在合成有效请求时解析掉；漏到这里就按无鉴权处理
        AuthConfig::Inherit | AuthConfig::None => {}
        AuthConfig::Bearer { token } => {
            let token = token.trim();
            if !token.is_empty() && !has_header(&headers, "authorization") {
                let value = format!("Bearer {token}");
                HeaderValue::from_str(&value)
                    .map_err(|_| RequestError::InvalidHeader("Authorization".to_string()))?;
                headers.push(("Authorization".to_string(), value));
            }
        }
        AuthConfig::Basic { username, password } => {
            if (!username.is_empty() || !password.is_empty())
                && !has_header(&headers, "authorization")
            {
                let raw = format!("{username}:{password}");
                let encoded = crate::import::curl::base64(raw.as_bytes());
                headers.push(("Authorization".to_string(), format!("Basic {encoded}")));
            }
        }
        AuthConfig::Digest { username, password } => {
            if (!username.is_empty() || !password.is_empty())
                && !has_header(&headers, "authorization")
            {
                digest = Some(Credentials {
                    username: username.clone(),
                    password: password.clone(),
                });
            }
        }
        AuthConfig::AwsSigV4 {
            access_key,
            secret_key,
            session_token,
            region,
            service,
        } => {
            if !access_key.trim().is_empty() && !has_header(&headers, "authorization") {
                sigv4 = Some(SigV4Config {
                    access_key: access_key.trim().to_string(),
                    secret_key: secret_key.trim().to_string(),
                    session_token: session_token.trim().to_string(),
                    region: region.trim().to_string(),
                    service: service.trim().to_string(),
                });
            }
        }
        AuthConfig::OAuth2 { .. } => {
            if !has_header(&headers, "authorization") {
                oauth = OAuth2Config::from_auth(&draft.auth);
            }
        }
        AuthConfig::JwtBearer {
            algorithm,
            secret,
            secret_base64,
            payload,
            header_prefix,
        } => {
            if !secret.trim().is_empty() && !has_header(&headers, "authorization") {
                jwt = Some(JwtConfig {
                    algorithm: *algorithm,
                    secret: secret.clone(),
                    secret_base64: *secret_base64,
                    payload: payload.clone(),
                    header_prefix: header_prefix.clone(),
                });
            }
        }
        AuthConfig::ApiKey {
            key,
            value,
            location,
        } => {
            let key = key.trim();
            if !key.is_empty() {
                match location {
                    ApiKeyLocation::Header => {
                        if !has_header(&headers, key) {
                            let value = value.trim();
                            HeaderName::from_bytes(key.as_bytes())
                                .map_err(|_| RequestError::InvalidHeader(key.to_string()))?;
                            HeaderValue::from_str(value)
                                .map_err(|_| RequestError::InvalidHeader(key.to_string()))?;
                            headers.push((key.to_string(), value.to_string()));
                        }
                    }
                    ApiKeyLocation::Query => {
                        url.query_pairs_mut().append_pair(key, value);
                    }
                    ApiKeyLocation::Cookie => {
                        let value = value.trim();
                        let pair = format!("{key}={value}");
                        HeaderValue::from_str(&pair)
                            .map_err(|_| RequestError::InvalidHeader("Cookie".to_string()))?;
                        if let Some((_, existing)) = headers
                            .iter_mut()
                            .find(|(k, _)| k.eq_ignore_ascii_case("cookie"))
                        {
                            let already_present = existing.split(';').any(|part| {
                                part.trim()
                                    .split_once('=')
                                    .is_some_and(|(name, _)| name.trim() == key)
                            });
                            if !already_present {
                                let trimmed = existing.trim_end_matches(';').trim_end();
                                let merged = if trimmed.is_empty() {
                                    pair
                                } else {
                                    format!("{trimmed}; {pair}")
                                };
                                HeaderValue::from_str(&merged).map_err(|_| {
                                    RequestError::InvalidHeader("Cookie".to_string())
                                })?;
                                *existing = merged;
                            }
                        } else {
                            headers.push(("Cookie".to_string(), pair));
                        }
                    }
                }
            }
        }
    }

    let body = match &draft.body {
        BodyKind::None => OutboundBody::Empty,
        BodyKind::Raw {
            format: RawFormat::Json,
            text,
        } => OutboundBody::Bytes {
            content_type: RawFormat::Json.content_type().to_string(),
            data: crate::body::jsonc::strip_json_comments(text)
                .as_bytes()
                .to_vec(),
        },
        BodyKind::Raw { format, text } => OutboundBody::Bytes {
            content_type: format.content_type().to_string(),
            data: text.as_bytes().to_vec(),
        },
        BodyKind::FormData { fields } => {
            let mut parts = Vec::new();
            for f in fields.iter().filter(|f| f.enabled && !f.key.is_empty()) {
                match &f.value {
                    FormValue::Text { value } => parts.push(OutboundPart::Text {
                        name: f.key.clone(),
                        value: value.clone(),
                    }),
                    FormValue::File { path, content_type } => {
                        if path.as_os_str().is_empty() {
                            return Err(RequestError::FileBody(format!(
                                "Field \"{}\" has no file selected",
                                f.key
                            )));
                        }
                        parts.push(OutboundPart::File {
                            name: f.key.clone(),
                            path: path.clone(),
                            content_type: content_type.clone(),
                        });
                    }
                }
            }
            OutboundBody::Multipart { parts }
        }
        BodyKind::FormUrlEncoded { fields } => {
            let mut ser = url::form_urlencoded::Serializer::new(String::new());
            for f in fields.iter().filter(|f| f.enabled && !f.key.is_empty()) {
                ser.append_pair(&f.key, &f.value);
            }
            OutboundBody::Bytes {
                content_type: "application/x-www-form-urlencoded".to_string(),
                data: ser.finish().into_bytes(),
            }
        }
        BodyKind::Binary { path, content_type } => {
            if path.as_os_str().is_empty() {
                return Err(RequestError::FileBody("No file selected".to_string()));
            }
            OutboundBody::File {
                path: path.clone(),
                content_type: content_type.clone(),
            }
        }
        BodyKind::GraphQl {
            query,
            variables,
            operation_name,
        } => OutboundBody::Bytes {
            content_type: "application/json".to_string(),
            data: graphql_payload_with_op(query, variables, operation_name)?,
        },
    };

    Ok(HttpRequest {
        method: draft.method,
        url,
        headers,
        body,
        digest,
        sigv4,
        oauth2: oauth,
        jwt,
        tokens: None,
        options: draft.options.clone(),
    })
}

/// 实际随请求发出的请求头（「高级信息 · 实际发送的请求」展示用）：用户与鉴权头、
/// 由请求体补上的 Content-Type、没被同名头覆盖的默认头。与 [`send_once`] 的处理一致：
/// Content-Length / Transfer-Encoding / Host 由 hyper 计算，不在这里；Cookie 由罐在发送时附加，
/// SigV4 / OAuth 2.0 的头在发送前才算出，也不在这里。
pub fn effective_headers(req: &HttpRequest, settings: &RequestSettings) -> Vec<(String, String)> {
    merge_effective_headers(req, &settings.disabled_default_headers, true)
}

/// Shared effective-header merging for request preview ([`effective_headers`]) and codegen
/// (`codegen::generate`). Drops hop-by-hop/computed headers (`Content-Length` / `Transfer-Encoding`
/// / `Host`, plus `Content-Type` for multipart), fills the body's `Content-Type` when absent, and
/// appends enabled [`DEFAULT_HEADERS`] with vacant-entry semantics.
pub(crate) fn merge_effective_headers(
    req: &HttpRequest,
    disabled_default_headers: &[String],
    multipart_placeholder: bool,
) -> Vec<(String, String)> {
    let skip = |k: &str| {
        k.eq_ignore_ascii_case("content-length")
            || k.eq_ignore_ascii_case("transfer-encoding")
            || k.eq_ignore_ascii_case("host")
    };
    let is_multipart = matches!(req.body, OutboundBody::Multipart { .. });
    let mut out: Vec<(String, String)> =
        Vec::with_capacity(req.headers.len() + DEFAULT_HEADERS.len());
    for (k, v) in &req.headers {
        if skip(k) || (is_multipart && k.eq_ignore_ascii_case("content-type")) {
            continue;
        }
        out.push((k.clone(), v.clone()));
    }
    let has =
        |out: &[(String, String)], key: &str| out.iter().any(|(k, _)| k.eq_ignore_ascii_case(key));
    let body_ct = match &req.body {
        OutboundBody::Bytes { content_type, .. } => Some(content_type.clone()),
        OutboundBody::File { content_type, .. } => content_type.clone(),
        OutboundBody::Multipart { .. } => {
            multipart_placeholder.then(|| "multipart/form-data; boundary=…".to_string())
        }
        OutboundBody::Empty => None,
    };
    if let Some(ct) = body_ct
        && !has(&out, "content-type")
    {
        out.push(("Content-Type".to_string(), ct));
    }
    for (key, value) in DEFAULT_HEADERS {
        if default_header_enabled(disabled_default_headers, key) && !has(&out, key) {
            out.push((key.to_string(), value.to_string()));
        }
    }
    out
}

/// GraphQL 请求体：`variables` 为空（或只有空白）时省略；否则必须是 JSON 对象（`null` 也接受，按省略处理）。
pub fn graphql_payload(query: &str, variables: &str) -> Result<Vec<u8>, RequestError> {
    graphql_payload_with_op(query, variables, "")
}

/// GraphQL request payload including optional `operationName`.
pub fn graphql_payload_with_op(
    query: &str,
    variables: &str,
    operation_name: &str,
) -> Result<Vec<u8>, RequestError> {
    let mut payload = serde_json::Map::new();
    payload.insert("query".into(), serde_json::Value::String(query.to_string()));
    let op = operation_name.trim();
    if !op.is_empty() {
        payload.insert(
            "operationName".into(),
            serde_json::Value::String(op.to_string()),
        );
    }
    if !variables.trim().is_empty() {
        let stripped = crate::body::jsonc::strip_json_comments(variables);
        let value: serde_json::Value = serde_json::from_str(&stripped)
            .map_err(|e| RequestError::InvalidGraphQlVariables(e.to_string()))?;
        match value {
            serde_json::Value::Object(_) => {
                payload.insert("variables".into(), value);
            }
            serde_json::Value::Null => {}
            other => {
                return Err(RequestError::InvalidGraphQlVariables(format!(
                    "got {}",
                    json_kind(&other)
                )));
            }
        }
    }
    // Map 只含字符串键，序列化不会失败
    Ok(serde_json::to_vec(&payload).unwrap_or_default())
}

fn json_kind(v: &serde_json::Value) -> &'static str {
    match v {
        serde_json::Value::Null => "null",
        serde_json::Value::Bool(_) => "a boolean",
        serde_json::Value::Number(_) => "a number",
        serde_json::Value::String(_) => "a string",
        serde_json::Value::Array(_) => "an array",
        serde_json::Value::Object(_) => "an object",
    }
}

/// 按扩展名猜测文件 Body 的 Content-Type；未知类型用 application/octet-stream。
pub fn guess_content_type(path: &Path) -> &'static str {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase());
    match ext.as_deref() {
        Some("json") => "application/json",
        Some("xml") => "application/xml",
        Some("txt" | "log" | "md") => "text/plain",
        Some("csv") => "text/csv",
        Some("html" | "htm") => "text/html",
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("pdf") => "application/pdf",
        Some("zip") => "application/zip",
        _ => "application/octet-stream",
    }
}

fn file_err(path: &Path, e: std::io::Error) -> RequestError {
    RequestError::FileBody(format!("{}：{e}", path.display()))
}

fn part_err(field: &str, path: &Path, e: std::io::Error) -> RequestError {
    RequestError::FileBody(format!("Field \"{field}\": {}: {e}", path.display()))
}

/// 打开待上传的文件，确认它是普通文件，返回句柄与字节数。
///
/// 先 stat 再 open：Windows 上 `File::open` 一个目录会直接失败（拒绝访问），
/// 拿不到后续 `is_file()` 的判断机会，同一个误操作在三个平台会给出不同的错误。
/// 「不是普通文件」包成 io::Error，交给 file_err / part_err 统一加路径与字段名前缀。
async fn open_upload_file(path: &Path) -> std::io::Result<(tokio::fs::File, u64)> {
    let meta = tokio::fs::metadata(path).await?;
    if !meta.is_file() {
        return Err(std::io::Error::other("Not a regular file"));
    }
    let file = tokio::fs::File::open(path).await?;
    // 长度取自已打开的句柄而非上面那次 stat：两次调用之间文件可能被改写，
    // Content-Length 与实际 body 不一致会让请求挂起或被服务端拒绝。
    let len = file.metadata().await?.len();
    Ok((file, len))
}

fn to_reqwest_method(m: Method) -> reqwest::Method {
    match m {
        Method::Get => reqwest::Method::GET,
        Method::Post => reqwest::Method::POST,
        Method::Put => reqwest::Method::PUT,
        Method::Patch => reqwest::Method::PATCH,
        Method::Delete => reqwest::Method::DELETE,
        Method::Head => reqwest::Method::HEAD,
        Method::Options => reqwest::Method::OPTIONS,
    }
}

pub async fn execute(
    client: &Client,
    req: HttpRequest,
    progress: Option<mpsc::Sender<StreamEvent>>,
) -> Result<HttpResponse, RequestError> {
    execute_with_threshold(client, req, progress, MAX_BODY_BYTES, Instant::now()).await
}

/// Executes an HTTP request and streams the response body strictly to count bytes without
/// buffering it in memory or spilling temp files. Used by runner/load-test requests that have
/// no body-dependent post-ops or post-scripts.
pub async fn execute_count_body(
    client: &Client,
    mut req: HttpRequest,
) -> Result<ResponseMeta, RequestError> {
    let started = Instant::now();
    let trace = ConnTrace::new(started, None);
    let timeout_secs = req.options.timeout_secs.unwrap_or(client.timeout_secs);
    let fut = Box::pin(async {
        authorize(client, &mut req).await?;
        Box::pin(trace.scope(async {
            let resp = send_with_redirects(client, req).await?;
            receive_count_only(resp, client, started, &trace).await
        }))
        .await
    });
    let result = if timeout_secs > 0 {
        match tokio::time::timeout(Duration::from_secs(timeout_secs), fut).await {
            Ok(res) => res,
            Err(_) => Err(RequestError::Timeout),
        }
    } else {
        fut.await
    };
    result.inspect_err(|_| {
        trace.finish(true);
    })
}

/// 同 [`execute`]，时间轴从 `origin` 起算：app 在执行前置操作、替换变量之前取的时刻，
/// 这样「准备」阶段把这些也算进去。
pub async fn execute_since(
    client: &Client,
    req: HttpRequest,
    progress: Option<mpsc::Sender<StreamEvent>>,
    origin: Instant,
) -> Result<HttpResponse, RequestError> {
    execute_since_with_interval(client, req, progress, origin, PROGRESS_INTERVAL).await
}

/// Same as [`execute_since`], allowing the caller to pick the progress reporting interval.
pub async fn execute_since_with_interval(
    client: &Client,
    req: HttpRequest,
    progress: Option<mpsc::Sender<StreamEvent>>,
    origin: Instant,
    progress_interval: Duration,
) -> Result<HttpResponse, RequestError> {
    execute_inner(
        client,
        req,
        progress,
        MAX_BODY_BYTES,
        origin,
        progress_interval,
    )
    .await
}

/// `execute` 的参数化版本：`spill_threshold` 为驻留内存的字节上限（测试用小值触发落盘）。
///
/// 整个发送与接收都挂在一个 [`ConnTrace`] 上：建连、握手、跳转的埋点记到这里，
/// 时间轴经 `progress` 实时推给 UI，结束时挂在响应上（失败时最后一份也推出去）。
pub(crate) async fn execute_with_threshold(
    client: &Client,
    req: HttpRequest,
    progress: Option<mpsc::Sender<StreamEvent>>,
    spill_threshold: u64,
    origin: Instant,
) -> Result<HttpResponse, RequestError> {
    execute_inner(
        client,
        req,
        progress,
        spill_threshold,
        origin,
        PROGRESS_INTERVAL,
    )
    .await
}

async fn execute_inner(
    client: &Client,
    mut req: HttpRequest,
    progress: Option<mpsc::Sender<StreamEvent>>,
    spill_threshold: u64,
    origin: Instant,
    progress_interval: Duration,
) -> Result<HttpResponse, RequestError> {
    // 总耗时与 TTFB 仍从真正开始发送算起（与历史、运行器报告口径一致）；时间轴从 origin 起算
    let started = Instant::now();
    let trace = ConnTrace::new(origin, progress.clone());
    let timeout_secs = req.options.timeout_secs.unwrap_or(client.timeout_secs);
    let fut = Box::pin(async {
        match authorize(client, &mut req).await {
            Ok(()) => {
                Box::pin(trace.scope(async {
                    let resp = send_with_redirects(client, req).await?;
                    receive(
                        resp,
                        client,
                        started,
                        progress,
                        spill_threshold,
                        &trace,
                        progress_interval,
                    )
                    .await
                }))
                .await
            }
            Err(err) => Err(err),
        }
    });
    let result = if timeout_secs > 0 {
        match tokio::time::timeout(Duration::from_secs(timeout_secs), fut).await {
            Ok(res) => res,
            Err(_) => Err(RequestError::Timeout),
        }
    } else {
        fut.await
    };
    result.inspect_err(|_| {
        trace.finish(true);
    })
}

fn is_same_origin(a: &Url, b: &Url) -> bool {
    a.scheme() == b.scheme()
        && a.host_str() == b.host_str()
        && a.port_or_known_default() == b.port_or_known_default()
}

/// Executes a request with manual redirect handling so per-request options (`follow_redirects`,
/// `max_redirects`, `follow_original_method`, `follow_auth_header`, `remove_referer_on_redirect`)
/// work identically across HTTP/1.1, HTTP/2, and HTTP/3.
async fn send_with_redirects(
    client: &Client,
    mut req: HttpRequest,
) -> Result<Incoming, RequestError> {
    let follow = req
        .options
        .follow_redirects
        .unwrap_or(client.follow_redirects);
    let max_redirects = req.options.max_redirects.unwrap_or(client.max_redirects) as usize;
    let mut hops = 0usize;
    loop {
        let next_template = follow.then(|| req.clone());
        let resp = send_with_digest(client, req).await?;
        let Some(mut next_req) = next_template else {
            return Ok(resp);
        };
        let status = resp.status.as_u16();
        let is_redirect = matches!(status, 301 | 302 | 303 | 307 | 308);
        let Some(location) = is_redirect
            .then(|| resp.headers.get(reqwest::header::LOCATION))
            .flatten()
            .and_then(|v| v.to_str().ok())
        else {
            return Ok(resp);
        };
        let Ok(next_url) = resp.url.join(location) else {
            return Ok(resp);
        };
        if hops >= max_redirects {
            return Err(RequestError::Other("too many redirects".to_string()));
        }
        hops += 1;
        // `send_once` records each hop via `trace::begin_hop` and `response_headers`.

        let preserve_method =
            matches!(status, 307 | 308) || next_req.options.follow_original_method;
        if !preserve_method {
            next_req.method = Method::Get;
            next_req.body = OutboundBody::Empty;
            next_req.headers.retain(|(k, _)| {
                !k.eq_ignore_ascii_case("content-type")
                    && !k.eq_ignore_ascii_case("content-length")
                    && !k.eq_ignore_ascii_case("content-encoding")
            });
        }
        if !is_same_origin(&resp.url, &next_url) && !next_req.options.follow_auth_header {
            next_req.headers.retain(|(k, _)| {
                !k.eq_ignore_ascii_case("authorization")
                    && !k.eq_ignore_ascii_case("proxy-authorization")
            });
        }
        if next_req.options.remove_referer_on_redirect {
            next_req
                .headers
                .retain(|(k, _)| !k.eq_ignore_ascii_case("referer"));
        }
        next_req.url = next_url;
        req = next_req;
    }
}

/// 收到响应头时的响应，与底层传输无关：reqwest（HTTP/1.1、HTTP/2）与 quinn + h3（HTTP/3）
/// 都转成它，之后的接收、落盘、进度、证书体检共用一条路径。
pub(crate) struct Incoming {
    status: reqwest::StatusCode,
    headers: HeaderMap,
    version: reqwest::Version,
    /// 跟随跳转后的最终 URL
    url: Url,
    remote_addr: Option<std::net::SocketAddr>,
    /// 对端叶子证书（DER）
    peer_cert: Option<Vec<u8>>,
    /// 正文长度（已知时；解压后的正文不知道）
    content_length: Option<u64>,
    body: futures::stream::BoxStream<'static, Result<Bytes, RequestError>>,
}

impl Incoming {
    fn from_reqwest(resp: reqwest::Response) -> Incoming {
        // extensions 必须在 bytes_stream() 消费掉 resp 之前读走
        let peer_cert = resp
            .extensions()
            .get::<reqwest::tls::TlsInfo>()
            .and_then(|info| info.peer_certificate())
            .map(<[u8]>::to_vec);
        Incoming {
            status: resp.status(),
            headers: resp.headers().clone(),
            version: resp.version(),
            url: resp.url().clone(),
            remote_addr: resp.remote_addr(),
            peer_cert,
            content_length: resp.content_length(),
            body: resp
                .bytes_stream()
                .map(|chunk| chunk.map_err(RequestError::from))
                .boxed(),
        }
    }
}

/// 发送前的鉴权准备：OAuth 2.0 取令牌、动态 JWT 签名、AWS SigV4 签名。
async fn authorize(client: &Client, req: &mut HttpRequest) -> Result<(), RequestError> {
    if let Some(config) = req.oauth2.take() {
        let store = req.tokens.take().unwrap_or_default();
        let token = oauth2::ensure_token(client, &config, &store).await?;
        req.headers.push((
            "Authorization".to_string(),
            oauth2::authorization_value_for(&token, config.use_id_token),
        ));
    }
    if let Some(config) = req.jwt.take() {
        let token = jwt::sign_jwt(&config).map_err(|e| RequestError::Other(e.to_string()))?;
        let value = jwt::authorization_header_value(&config.header_prefix, &token);
        HeaderValue::from_str(&value)
            .map_err(|_| RequestError::InvalidHeader("Authorization".to_string()))?;
        req.headers.push(("Authorization".to_string(), value));
    }
    if let Some(config) = req.sigv4.take() {
        sign_sigv4(req, &config).await?;
    }
    Ok(())
}

/// 发出请求；配置了 Digest 时处理一次 challenge-应答。
///
/// 只在「401 + 能用的 Digest challenge」时重发，且只重发一次——第二次还是 401 就原样
/// 交给用户（密码错了），不会循环。重发前从保留的 `HttpRequest` 重建请求：内存 body
/// 是克隆，文件 / multipart 文件重新打开，所以流式请求体也能重放。
async fn send_with_digest(client: &Client, req: HttpRequest) -> Result<Incoming, RequestError> {
    let Some(credentials) = req.digest.clone() else {
        return send_once(client, req).await;
    };
    let mut retry = req.clone();
    let resp = send_once(client, req).await?;
    if resp.status != reqwest::StatusCode::UNAUTHORIZED {
        return Ok(resp);
    }
    let challenges: Vec<String> = resp
        .headers
        .get_all(reqwest::header::WWW_AUTHENTICATE)
        .iter()
        .filter_map(|v| v.to_str().ok().map(str::to_string))
        .collect();
    let Some(challenge) = digest::pick_challenge(challenges.iter().map(String::as_str)) else {
        return Ok(resp);
    };
    let uri = match retry.url.query() {
        Some(q) => format!("{}?{q}", retry.url.path()),
        None => retry.url.path().to_string(),
    };
    let Some(header) = digest::authorization(
        &challenge,
        &credentials.username,
        &credentials.password,
        to_reqwest_method(retry.method).as_str(),
        &uri,
        &digest::new_cnonce(),
    ) else {
        return Ok(resp);
    };
    drop(resp);
    retry.headers.push(("Authorization".to_string(), header));
    retry.digest = None;
    send_once(client, retry).await
}

/// SigV4 签名：先把会由发送阶段补上的 Content-Type 显式写进请求头（这样它也被签上），
/// 再按最终的 URL、请求头与请求体哈希追加签名头。
async fn sign_sigv4(req: &mut HttpRequest, config: &SigV4Config) -> Result<(), RequestError> {
    let has_ct = req
        .headers
        .iter()
        .any(|(k, _)| k.eq_ignore_ascii_case("content-type"));
    let payload_hash = match &req.body {
        OutboundBody::Empty => sigv4::sha256_hex(b""),
        OutboundBody::Bytes { content_type, data } => {
            if !has_ct {
                req.headers
                    .push(("Content-Type".to_string(), content_type.clone()));
            }
            sigv4::sha256_hex(data)
        }
        OutboundBody::File { path, content_type } => {
            if !has_ct && let Some(ct) = content_type {
                req.headers.push(("Content-Type".to_string(), ct.clone()));
            }
            hash_file(path).await.map_err(|e| file_err(path, e))?
        }
        // boundary 到 reqwest 构建时才生成，签不了请求体
        OutboundBody::Multipart { .. } => sigv4::UNSIGNED_PAYLOAD.to_string(),
    };
    sigv4::normalize_query(&mut req.url);
    let method = to_reqwest_method(req.method);
    sigv4::sign_headers(
        config,
        method.as_str(),
        &req.url,
        &mut req.headers,
        &payload_hash,
        &sigv4::amz_date_now(),
    );
    Ok(())
}

/// 流式计算文件的 SHA-256（十六进制），不把整个文件读进内存。
async fn hash_file(path: &Path) -> std::io::Result<String> {
    use sha2::{Digest as _, Sha256};
    use tokio::io::AsyncReadExt;
    let mut file = tokio::fs::File::open(path).await?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(crate::encode_hex(&hasher.finalize()))
}

#[derive(serde::Deserialize)]
struct StreamFlag {
    #[serde(default)]
    stream: bool,
}

/// 请求是否预期 SSE 流式响应：
/// - 显式声明了 `Accept: ...text/event-stream...`（SSE 规范与 MCP Streamable HTTP）；
/// - 或请求体是 JSON 且顶层带 `"stream": true`（OpenAI / Anthropic / 兼容大模型流式接口）。
///
/// 命中且用户未显式指定 `Accept-Encoding` 时，发送 `Accept-Encoding: identity`：
/// 许多反向代理（Nginx / Cloudflare）与 Web 框架的压缩中间件看到 `Accept-Encoding: gzip, br, zstd`
/// 会对 `text/event-stream` 启用压缩并按块（常见 4–64 KB）缓冲，导致客户端在关流前收不到任何分片。
fn expects_sse(req: &HttpRequest) -> bool {
    let accepts_sse = req.headers.iter().any(|(k, v)| {
        k.eq_ignore_ascii_case("accept") && v.to_ascii_lowercase().contains("text/event-stream")
    });
    if accepts_sse {
        return true;
    }
    const MAX_SNIFF_BODY: usize = 1024 * 1024;
    if let OutboundBody::Bytes { data, .. } = &req.body
        && data.len() <= MAX_SNIFF_BODY
        && data.windows(8).any(|w| w == b"\"stream\"")
        && let Ok(flag) = serde_json::from_slice::<StreamFlag>(data)
    {
        return flag.stream;
    }
    false
}

/// 把 `HttpRequest` 变成 reqwest 请求并发出，只等到响应头。选了 HTTP/3 的 client
/// 同样用 reqwest 的 builder 组装请求（头、multipart、文件流），最后一步交给 quinn + h3。
async fn send_once(client: &Client, req: HttpRequest) -> Result<Incoming, RequestError> {
    if let Some(err) = &client.init_error {
        return Err(err.clone());
    }
    let target_port = req.url.port_or_known_default();
    let mut builder = client.request(to_reqwest_method(req.method), req.url.clone());

    // multipart 的 Content-Type 含 boundary，只能由 reqwest 生成；reqwest 的 header() 是 append 语义，
    // 不剔除用户自设的 Content-Type 会发出两个。
    let is_multipart = matches!(req.body, OutboundBody::Multipart { .. });
    let prefer_uncompressed = expects_sse(&req);
    let mut has_content_type = false;
    let mut has_accept_encoding = false;
    for (k, v) in &req.headers {
        if k.eq_ignore_ascii_case("content-type") {
            if is_multipart {
                continue;
            }
            has_content_type = true;
        }
        if k.eq_ignore_ascii_case("accept-encoding") {
            has_accept_encoding = true;
        }
        // Content-Length / Transfer-Encoding / Host 由 reqwest/hyper 根据实际 body 与连接
        // 自行计算和设置；透传用户在这些头上填的值会导致长度不匹配或被 hyper 拒绝，因此丢弃。
        if k.eq_ignore_ascii_case("content-length")
            || k.eq_ignore_ascii_case("transfer-encoding")
            || k.eq_ignore_ascii_case("host")
        {
            continue;
        }
        builder = builder.header(k.as_str(), v.as_str());
    }
    if prefer_uncompressed && !has_accept_encoding {
        builder = builder.header(ACCEPT_ENCODING, "identity");
    }
    match req.body {
        OutboundBody::Empty => {}
        OutboundBody::Bytes { content_type, data } => {
            if !has_content_type {
                builder = builder.header(CONTENT_TYPE, content_type);
            }
            builder = builder.body(data);
        }
        OutboundBody::Multipart { parts } => {
            // 字段名原样 UTF-8，与浏览器 / Postman 一致；默认 PathSegment 编码会变成 `name*=utf-8''…`，很多服务端不识别。
            let mut form = reqwest::multipart::Form::new().percent_encode_noop();
            for part in parts {
                form = match part {
                    OutboundPart::Text { name, value } => form.text(name, value),
                    OutboundPart::File {
                        name,
                        path,
                        content_type,
                    } => {
                        let (file, len) = open_upload_file(&path)
                            .await
                            .map_err(|e| part_err(&name, &path, e))?;
                        let file_name = path
                            .file_name()
                            .map(|n| n.to_string_lossy().into_owned())
                            .unwrap_or_else(|| "file".to_string());
                        let mime =
                            content_type.unwrap_or_else(|| guess_content_type(&path).to_string());
                        // 定长流式：每个 part 长度已知，Form 才能算出总长并带 Content-Length；
                        // 用 Part::stream 会退化为 chunked，很多上传入口直接拒绝。
                        let p = reqwest::multipart::Part::stream_with_length(
                            reqwest::Body::from(file),
                            len,
                        )
                        .file_name(file_name)
                        .mime_str(&mime)
                        .map_err(|e| {
                            RequestError::FileBody(format!(
                                "Field \"{name}\": invalid Content-Type: {e}"
                            ))
                        })?;
                        form.part(name, p)
                    }
                };
            }
            // multipart() 自行设置含 boundary 的 Content-Type 与 Content-Length
            builder = builder.multipart(form);
        }
        OutboundBody::File { path, content_type } => {
            let (file, len) = open_upload_file(&path)
                .await
                .map_err(|e| file_err(&path, e))?;
            if !has_content_type && let Some(ct) = content_type {
                builder = builder.header(CONTENT_TYPE, ct);
            }
            // 流式 Body 本身不知道长度：显式给出 Content-Length，hyper 会尊重用户设置的该头并按定长发送
            builder = builder
                .header(CONTENT_LENGTH, len)
                .body(reqwest::Body::from(file));
        }
    }

    let target_host = req.url.host_str().map(str::to_string);
    trace::begin_hop(req.url.as_str());
    let resp = match &client.h3 {
        Some(h3) => Box::pin(h3.send(builder.build()?)).await?,
        None => Incoming::from_reqwest(
            connect::scope_target_hint(target_host, target_port, builder.send()).await?,
        ),
    };
    trace::response_headers(resp.status.as_u16());
    Ok(resp)
}

async fn receive_count_only(
    resp: Incoming,
    client: &Client,
    started: Instant,
    trace: &ConnTrace,
) -> Result<ResponseMeta, RequestError> {
    let status = resp.status;
    let headers: Vec<(String, String)> = resp
        .headers
        .iter()
        .map(|(k, v)| {
            (
                k.to_string(),
                String::from_utf8_lossy(v.as_bytes()).into_owned(),
            )
        })
        .collect();
    let content_type = resp
        .headers
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let http_version = Some(version_label(resp.version));
    let mut stream = resp.body;
    let mut body_len: u64 = 0;
    let mut ttfb = None;
    while let Some(chunk) = stream.next().await {
        let chunk = chunk?;
        ttfb.get_or_insert_with(|| started.elapsed());
        body_len = body_len.saturating_add(chunk.len() as u64);
    }
    let duration = started.elapsed();
    let timeline = trace.finish(false);
    let diagnostics =
        ResponseDiagnostics::from_headers(&resp.url, &resp.headers, client.verify_tls);
    Ok(ResponseMeta {
        status: status.as_u16(),
        status_text: status.canonical_reason().unwrap_or("").to_string(),
        headers,
        duration,
        ttfb,
        body_len,
        content_type,
        http_version,
        certificate: None,
        timeline: Some(Box::new(timeline)),
        connection: None,
        diagnostics: Some(Box::new(diagnostics)),
    })
}

/// 读完响应：头、证书、按阈值落盘的 body、进度。
async fn receive(
    resp: Incoming,
    client: &Client,
    started: Instant,
    progress: Option<mpsc::Sender<StreamEvent>>,
    spill_threshold: u64,
    trace: &ConnTrace,
    progress_interval: Duration,
) -> Result<HttpResponse, RequestError> {
    let status = resp.status;
    let headers: Vec<(String, String)> = resp
        .headers
        .iter()
        .map(|(k, v)| {
            (
                k.to_string(),
                String::from_utf8_lossy(v.as_bytes()).into_owned(),
            )
        })
        .collect();
    let content_type = resp
        .headers
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let total = resp.content_length;
    let http_version = Some(version_label(resp.version));
    // 主机名取最终 URL（跟随跳转之后），证书是跟这个主机握的手
    let certificate = resp
        .peer_cert
        .as_deref()
        .and_then(|der| tls::inspect(der, resp.url.host_str().unwrap_or("")))
        .map(Box::new);
    let connection = connection_info(&resp, client, trace);

    if let Some(tx) = &progress {
        let _ = tx
            .send(StreamEvent::Head {
                status: status.as_u16(),
                content_type: content_type.clone(),
            })
            .await;
    }
    // SSE 逐块转发给 UI 边收边展示；用 send().await 而不是 try_send——事件流不能丢块，
    // 而 SSE 分片小且到达频率低，背压到通道上限（接收端在主线程上很快排空）可以接受。
    let forward_chunks = crate::sse::is_sse(content_type.as_deref());

    let mut sink = Sink::with_capacity(total, spill_threshold);
    let mut stream = resp.body;
    let mut last_report = Instant::now();
    let mut ttfb = None;
    while let Some(chunk) = stream.next().await {
        let chunk = chunk?;
        ttfb.get_or_insert_with(|| started.elapsed());
        sink.push(&chunk, spill_threshold).await?;
        if let Some(tx) = &progress {
            if forward_chunks {
                // 接收端被 drop（取消 / 重发）时发送失败：继续收完即可，错误不致命。
                // SSE chunks already carry byte counts; skip redundant Progress events that would
                // bypass the UI's SSE notify coalescing window.
                let _ = tx.send(StreamEvent::Chunk(chunk)).await;
            } else if last_report.elapsed() >= progress_interval {
                let _ = tx.try_send(StreamEvent::Progress(Progress {
                    received: sink.len(),
                    total,
                    elapsed: started.elapsed(),
                }));
                last_report = Instant::now();
            }
        }
    }
    let duration = started.elapsed();
    if !forward_chunks && let Some(tx) = &progress {
        let _ = tx.try_send(StreamEvent::Progress(Progress {
            received: sink.len(),
            total,
            elapsed: duration,
        }));
    }

    let body = sink.finish().await?;
    let timeline = trace.finish(false);
    // Keep diagnostic parsing outside the request's measured phases.
    let diagnostics =
        ResponseDiagnostics::from_headers(&resp.url, &resp.headers, client.verify_tls);
    Ok(HttpResponse {
        meta: ResponseMeta {
            status: status.as_u16(),
            status_text: status.canonical_reason().unwrap_or("").to_string(),
            headers,
            duration,
            ttfb,
            body_len: body.len(),
            content_type,
            http_version,
            certificate,
            timeline: Some(Box::new(timeline)),
            connection: Some(Box::new(connection)),
            diagnostics: Some(Box::new(diagnostics)),
        },
        body,
    })
}

/// 主机 + 端口：同一 client 上连接复用的粒度。
fn authority(url: &Url) -> String {
    format!(
        "{}://{}:{}",
        url.scheme(),
        url.host_str().unwrap_or_default(),
        url.port_or_known_default().unwrap_or_default()
    )
}

/// 远端地址、最终 URL、TLS 参数与 DNS 解析详情。新连接用这次建连追踪到的参数并记在 client 上；
/// 复用连接没有握手或 DNS 查询，取同一 client 同一主机最近一次建连的结果。
fn connection_info(resp: &Incoming, client: &Client, trace: &ConnTrace) -> ConnectionInfo {
    let url = &resp.url;
    let authority = authority(url);
    let tls = if url.scheme() == "https" {
        match trace.tls_details() {
            Some(details) => {
                client.remember_handshake(authority.clone(), details.clone());
                Some(details)
            }
            None => client.earlier_handshake(&authority),
        }
    } else {
        None
    };
    let dns = resolve_connection_dns(url, &authority, resp.remote_addr, client, trace);
    ConnectionInfo {
        remote_addr: resp.remote_addr.map(|a| a.to_string()),
        final_url: url.to_string(),
        tls,
        dns,
    }
}

fn resolve_connection_dns(
    url: &Url,
    authority: &str,
    remote_addr: Option<std::net::SocketAddr>,
    client: &Client,
    trace: &ConnTrace,
) -> Option<DnsDetails> {
    let host = url
        .host_str()
        .unwrap_or_default()
        .trim_start_matches('[')
        .trim_end_matches(']');
    if !client.unix_socket.is_empty() {
        return Some(DnsDetails {
            query_host: host.to_string(),
            source: DnsSource::UnixSocket,
            resolved_ips: Vec::new(),
            ttl_secs: None,
            duration: Duration::ZERO,
            from_cache: false,
            from_earlier_connection: false,
        });
    }
    if let Some(details) = trace.dns_details() {
        client.remember_dns(authority.to_string(), details.clone());
        return Some(details);
    }
    if let Ok(ip) = host.parse::<std::net::IpAddr>() {
        return Some(DnsDetails {
            query_host: host.to_string(),
            source: DnsSource::DirectIp,
            resolved_ips: vec![ip.to_string()],
            ttl_secs: None,
            duration: Duration::ZERO,
            from_cache: false,
            from_earlier_connection: false,
        });
    }
    let is_tls = url.scheme() == "https";
    let port = url
        .port_or_known_default()
        .unwrap_or(if is_tls { 443 } else { 80 });
    if let Ok(Some(proxy_url)) =
        connect::resolve_proxy_for_target(is_tls, host, port, &client.proxy)
        && matches!(proxy_url.scheme(), "http" | "https" | "socks5h")
    {
        let mut sanitized = proxy_url;
        let _ = sanitized.set_username("");
        let _ = sanitized.set_password(None);
        return Some(DnsDetails {
            query_host: host.to_string(),
            source: DnsSource::ProxyRemote {
                proxy: sanitized.to_string(),
            },
            resolved_ips: remote_addr
                .map(|a| vec![a.ip().to_string()])
                .unwrap_or_default(),
            ttl_secs: None,
            duration: Duration::ZERO,
            from_cache: false,
            from_earlier_connection: false,
        });
    }
    client.earlier_dns(authority)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::body::spill::HEAD_BYTES;
    use crate::model::{
        BodyKind, FormField, FormValue, KeyValue, Method, ProxyMode, ProxySettings, RawFormat,
        RequestDraft,
    };
    use std::io::Write;
    use std::path::PathBuf;
    use wiremock::matchers::{
        body_bytes, body_string, body_string_contains, header, header_regex, method, path,
        query_param,
    };
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn draft(m: Method, url: String) -> RequestDraft {
        RequestDraft {
            method: m,
            url,
            ..Default::default()
        }
    }

    async fn run(d: &RequestDraft) -> Result<HttpResponse, RequestError> {
        let client = build_client();
        execute(&client, prepare(d)?, None).await
    }

    #[tokio::test]
    async fn get_returns_status_headers_and_body() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/hello"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_string("hi")
                    .insert_header("x-test", "1")
                    .insert_header("content-type", "text/plain"),
            )
            .mount(&server)
            .await;
        let resp = run(&draft(Method::Get, format!("{}/hello", server.uri())))
            .await
            .unwrap();
        assert_eq!(resp.meta.status, 200);
        assert_eq!(resp.meta.status_text, "OK");
        assert_eq!(resp.body.memory().unwrap(), b"hi");
        assert_eq!(resp.meta.body_len, 2);
        assert_eq!(resp.meta.content_type.as_deref(), Some("text/plain"));
        assert!(
            resp.meta
                .headers
                .iter()
                .any(|(k, v)| k == "x-test" && v == "1")
        );
    }

    #[tokio::test]
    async fn redirects_are_followed_only_when_the_setting_says_so() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/old"))
            .respond_with(ResponseTemplate::new(302).insert_header("location", "/new"))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/new"))
            .respond_with(ResponseTemplate::new(200).set_body_string("moved"))
            .mount(&server)
            .await;
        let d = draft(Method::Get, format!("{}/old", server.uri()));

        let follow = build_client_with(&RequestSettings::default());
        let resp = execute(&follow, prepare(&d).unwrap(), None).await.unwrap();
        assert_eq!(resp.meta.status, 200);
        assert_eq!(resp.body.memory().unwrap(), b"moved");

        let stay = build_client_with(&RequestSettings {
            follow_redirects: false,
            ..Default::default()
        });
        let resp = execute(&stay, prepare(&d).unwrap(), None).await.unwrap();
        assert_eq!(resp.meta.status, 302);
    }

    #[test]
    fn every_settings_combination_builds_a_client() {
        // 默认头的禁用清单也进来遍历一遍：关掉 Accept-Encoding 会连带改动
        // gzip/brotli/zstd 三个 builder 开关，是这里唯一有分支的一维
        let header_sets = [
            Vec::new(),
            vec!["user-agent".to_string()],
            vec!["accept-encoding".to_string()],
            DEFAULT_HEADERS
                .iter()
                .map(|(k, _)| k.to_ascii_lowercase())
                .collect(),
        ];
        for timeout_secs in [0, 5] {
            for follow_redirects in [true, false] {
                for verify_tls in [true, false] {
                    for disabled_default_headers in &header_sets {
                        let _ = build_client_with(&RequestSettings {
                            timeout_secs,
                            follow_redirects,
                            max_redirects: 3,
                            verify_tls,
                            disabled_default_headers: disabled_default_headers.clone(),
                            ..RequestSettings::default()
                        });
                    }
                }
            }
        }
    }

    #[tokio::test]
    async fn post_raw_json_sets_content_type_and_user_agent() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/items"))
            .and(header("content-type", "application/json"))
            .and(header("user-agent", USER_AGENT_VALUE))
            .and(body_string(r#"{"a":1}"#))
            .respond_with(ResponseTemplate::new(201))
            .mount(&server)
            .await;
        let mut d = draft(Method::Post, format!("{}/items", server.uri()));
        d.body = BodyKind::Raw {
            format: RawFormat::Json,
            text: r#"{"a":1}"#.into(),
        };
        assert_eq!(run(&d).await.unwrap().meta.status, 201);
    }

    /// 起一个照单全收的 server，按给定设置发一次 GET，返回它**实际收到**的请求头。
    ///
    /// 默认头是 client 级下发的，`prepare()` 产出的 `HttpRequest.headers` 里根本看不到，
    /// 服务端这一侧是「少发 / 多发一个头」唯一可靠的观测点。
    async fn sent_headers(settings: &RequestSettings, headers: Vec<KeyValue>) -> HeaderMap {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200))
            .mount(&server)
            .await;
        let mut d = draft(Method::Get, server.uri());
        d.headers = headers;
        let client = build_client_with(settings);
        execute(&client, prepare(&d).unwrap(), None).await.unwrap();
        server.received_requests().await.unwrap().remove(0).headers
    }

    #[tokio::test]
    async fn default_headers_are_sent() {
        let sent = sent_headers(&RequestSettings::default(), vec![]).await;
        for (key, value) in DEFAULT_HEADERS {
            assert_eq!(
                sent.get(*key).map(|v| v.to_str().unwrap()),
                Some(*value),
                "默认头 {key} 没有原样发出去"
            );
        }
    }

    /// 请求自己填的同名 header 必须赢：reqwest 是以 vacant-entry 语义合入 client 级
    /// 默认头的，这条钉住那个语义——一旦上游改成 append，服务端会收到两个 Accept。
    #[tokio::test]
    async fn request_header_overrides_default_header() {
        let sent = sent_headers(
            &RequestSettings::default(),
            vec![KeyValue::new("Accept", "application/json")],
        )
        .await;
        assert_eq!(sent["accept"], "application/json");
        assert_eq!(sent.get_all("accept").iter().count(), 1);
    }

    #[tokio::test]
    async fn disabled_default_header_is_not_sent() {
        let settings = RequestSettings {
            disabled_default_headers: vec!["user-agent".into()],
            ..Default::default()
        };
        let sent = sent_headers(&settings, vec![]).await;
        assert!(sent.get("user-agent").is_none());
        // 只关掉点名的那一条，其余照发
        assert_eq!(sent["accept"], "*/*");
    }

    /// 关掉 Accept-Encoding 不能只是「少发一个头」：解压中间件会在请求缺该头时自己补上，
    /// 那样开关等于没按。所以这一条必须连自动解压一起关，用户拿到的才是原始压缩字节。
    #[tokio::test]
    async fn disabling_accept_encoding_also_disables_decompression() {
        let server = MockServer::start().await;
        let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        enc.write_all(b"hello gzip").unwrap();
        let gz = enc.finish().unwrap();
        Mock::given(method("GET"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_bytes(gz.clone())
                    .insert_header("content-encoding", "gzip"),
            )
            .mount(&server)
            .await;

        let settings = RequestSettings {
            disabled_default_headers: vec!["accept-encoding".into()],
            ..Default::default()
        };
        let client = build_client_with(&settings);
        let d = draft(Method::Get, server.uri());
        let resp = execute(&client, prepare(&d).unwrap(), None).await.unwrap();

        assert_eq!(resp.body.memory().unwrap(), &gz[..]);
        let sent = server.received_requests().await.unwrap().remove(0).headers;
        assert!(sent.get("accept-encoding").is_none());
    }

    /// Content-Length / Transfer-Encoding / Host 由 reqwest/hyper 自行计算，用户手填的值
    /// 不得透传：服务端按真实 body 长度（3 字节）匹配，若用户的 "1" 被透传就会请求失败。
    #[tokio::test]
    async fn user_content_length_header_is_not_forwarded() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(header("content-length", "3"))
            .and(body_string("abc"))
            .respond_with(ResponseTemplate::new(200))
            .mount(&server)
            .await;
        let mut d = draft(Method::Post, server.uri());
        d.headers = vec![KeyValue::new("Content-Length", "1")];
        d.body = BodyKind::Raw {
            format: RawFormat::Text,
            text: "abc".into(),
        };
        assert_eq!(run(&d).await.unwrap().meta.status, 200);
    }

    #[tokio::test]
    async fn user_content_type_overrides_default() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(header("content-type", "text/plain"))
            .respond_with(ResponseTemplate::new(200))
            .mount(&server)
            .await;
        let mut d = draft(Method::Post, server.uri());
        d.headers = vec![KeyValue::new("Content-Type", "text/plain")];
        d.body = BodyKind::Raw {
            format: RawFormat::Json,
            text: "{}".into(),
        };
        assert_eq!(run(&d).await.unwrap().meta.status, 200);
    }

    #[tokio::test]
    async fn form_urlencoded_body() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(header("content-type", "application/x-www-form-urlencoded"))
            .and(body_string("a=1&b=x+y"))
            .respond_with(ResponseTemplate::new(200))
            .mount(&server)
            .await;
        let mut d = draft(Method::Post, server.uri());
        d.body = BodyKind::FormUrlEncoded {
            fields: vec![
                KeyValue::new("a", "1"),
                KeyValue::new("b", "x y"),
                KeyValue {
                    enabled: false,
                    ..KeyValue::new("c", "off")
                },
            ],
        };
        assert_eq!(run(&d).await.unwrap().meta.status, 200);
    }

    #[tokio::test]
    async fn graphql_body_is_sent_as_json() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(header("content-type", "application/json"))
            .and(body_string(
                r#"{"query":"{ me { id } }","variables":{"a":1}}"#,
            ))
            .respond_with(ResponseTemplate::new(200))
            .expect(1)
            .mount(&server)
            .await;
        let mut d = draft(Method::Post, server.uri());
        d.body = BodyKind::GraphQl {
            query: "{ me { id } }".into(),
            variables: "{ \"a\": 1 }".into(),
            operation_name: String::new(),
        };
        assert_eq!(run(&d).await.unwrap().meta.status, 200);
        // 变量为空：省略 variables 字段
        d.body = BodyKind::GraphQl {
            query: "{ x }".into(),
            variables: "  ".into(),
            operation_name: String::new(),
        };
        let OutboundBody::Bytes { data, .. } = prepare(&d).unwrap().body else {
            panic!("bytes body")
        };
        assert_eq!(data, br#"{"query":"{ x }"}"#);

        // Non-empty operation_name is serialized as operationName.
        d.body = BodyKind::GraphQl {
            query: "query GetX { x }".into(),
            variables: String::new(),
            operation_name: "GetX".into(),
        };
        let OutboundBody::Bytes { data, .. } = prepare(&d).unwrap().body else {
            panic!("bytes body")
        };
        let parsed: serde_json::Value = serde_json::from_slice(&data).unwrap();
        assert_eq!(
            parsed,
            serde_json::json!({"query": "query GetX { x }", "operationName": "GetX"})
        );
    }

    #[test]
    fn graphql_invalid_variables_fail_before_send() {
        let mut d = draft(Method::Post, "http://x/graphql".into());
        for bad in ["{ nope", "[1, 2]", "\"str\""] {
            d.body = BodyKind::GraphQl {
                query: "{ x }".into(),
                variables: bad.into(),
                operation_name: String::new(),
            };
            assert!(
                matches!(prepare(&d), Err(RequestError::InvalidGraphQlVariables(_))),
                "{bad}"
            );
        }
    }

    #[tokio::test]
    async fn path_and_query_params_are_applied() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/users/7"))
            .and(query_param("page", "2"))
            .respond_with(ResponseTemplate::new(200))
            .mount(&server)
            .await;
        let mut d = draft(Method::Get, format!("{}/users/{{id}}", server.uri()));
        d.path_params = vec![KeyValue::new("id", "7")];
        d.params = vec![KeyValue::new("page", "2")];
        assert_eq!(run(&d).await.unwrap().meta.status, 200);
    }

    #[tokio::test]
    async fn gzip_is_transparently_decoded() {
        let server = MockServer::start().await;
        let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        enc.write_all(b"hello gzip").unwrap();
        let gz = enc.finish().unwrap();
        Mock::given(method("GET"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_bytes(gz)
                    .insert_header("content-encoding", "gzip"),
            )
            .mount(&server)
            .await;
        let resp = run(&draft(Method::Get, server.uri())).await.unwrap();
        assert_eq!(resp.body.memory().unwrap(), b"hello gzip");
    }

    #[tokio::test]
    async fn progress_reports_final_total() {
        let server = MockServer::start().await;
        let size = 1usize << 20;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(vec![b'a'; size]))
            .mount(&server)
            .await;
        let (tx, mut rx) = tokio::sync::mpsc::channel(64);
        let client = build_client();
        let resp = execute(
            &client,
            prepare(&draft(Method::Get, server.uri())).unwrap(),
            Some(tx),
        )
        .await
        .unwrap();
        assert_eq!(resp.body.len(), size as u64);
        let mut head = None;
        let mut last = None;
        while let Ok(ev) = rx.try_recv() {
            match ev {
                StreamEvent::Head { status, .. } => head = Some(status),
                StreamEvent::Progress(p) => last = Some(p),
                StreamEvent::Chunk(_) => panic!("non-SSE responses must not forward chunks"),
                StreamEvent::Timeline(_) => {}
            }
        }
        assert_eq!(head, Some(200), "head event arrives before progress");
        let last = last.expect("at least one progress event");
        assert_eq!(last.received, size as u64);
        assert!(resp.meta.ttfb.is_some());
        assert!(resp.meta.ttfb.unwrap() <= resp.meta.duration);
    }

    /// SSE 响应逐块转发 body 分片，且分片按序拼回完整响应体。
    #[tokio::test]
    async fn sse_responses_forward_chunks() {
        let server = MockServer::start().await;
        let body = "data: hello\n\ndata: [DONE]\n\n";
        Mock::given(method("GET"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("content-type", "text/event-stream")
                    .set_body_bytes(body.as_bytes().to_vec()),
            )
            .mount(&server)
            .await;
        let (tx, mut rx) = tokio::sync::mpsc::channel(64);
        let client = build_client();
        let resp = execute(
            &client,
            prepare(&draft(Method::Get, server.uri())).unwrap(),
            Some(tx),
        )
        .await
        .unwrap();
        let mut chunks: Vec<u8> = Vec::new();
        let mut saw_head = false;
        while let Ok(ev) = rx.try_recv() {
            match ev {
                StreamEvent::Head {
                    status,
                    content_type,
                } => {
                    saw_head = true;
                    assert_eq!(status, 200);
                    assert!(crate::sse::is_sse(content_type.as_deref()));
                }
                StreamEvent::Chunk(c) => chunks.extend_from_slice(&c),
                StreamEvent::Progress(_) => {
                    panic!("SSE responses must not emit redundant Progress events")
                }
                StreamEvent::Timeline(_) => {}
            }
        }
        assert!(saw_head);
        assert_eq!(chunks, body.as_bytes(), "chunks must reassemble the body");
        assert_eq!(resp.body.memory().unwrap(), body.as_bytes());
    }

    #[test]
    fn http_clients_builds_default_client_lazily() {
        let clients = build_clients();
        assert!(
            clients.inner.built.lock().unwrap().is_empty(),
            "HttpClients::new must not eagerly initialize reqwest/TLS before first request"
        );
        let _ = clients.get(ClientKey::default());
        assert_eq!(clients.inner.built.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn chunked_sink_uses_stepped_growth_above_threshold_and_shrinks_excess() {
        let mut sink = Sink::with_capacity(None, MAX_BODY_BYTES);
        let chunk = vec![b'a'; 1024 * 1024];
        // Push 19 MiB without Content-Length: past 16 MiB it grows by +8 MiB (to 24 MiB) instead
        // of doubling to 32 MiB, then finish() shrinks >4 MiB excess before freezing to Bytes.
        for _ in 0..19 {
            sink.push(&chunk, MAX_BODY_BYTES).await.unwrap();
        }
        if let Sink::Memory(ref buf) = sink {
            assert!(
                buf.capacity() <= 24 * 1024 * 1024,
                "expected stepped growth <= 24 MiB, got {} bytes",
                buf.capacity()
            );
        } else {
            panic!("expected in-memory sink");
        }
        let body = sink.finish().await.unwrap();
        assert_eq!(body.len(), 19 * 1024 * 1024);
        assert_eq!(body.memory_bytes().unwrap().len(), 19 * 1024 * 1024);
    }

    /// 声明 `Accept: text/event-stream` 或 JSON 体带 `"stream": true` 时，自动发
    /// `Accept-Encoding: identity` 以免代理 / 压缩中间件把事件流攒到结束才吐；
    /// 用户显式填写了 `Accept-Encoding` 时仍尊重用户值，普通请求照常带默认压缩头。
    #[tokio::test]
    async fn sse_requests_send_identity_accept_encoding_unless_overridden() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200))
            .mount(&server)
            .await;

        let client = build_client();

        // 1. Accept 含 text/event-stream → Accept-Encoding: identity
        let mut d1 = draft(Method::Get, server.uri());
        d1.headers = vec![KeyValue::new(
            "Accept",
            "application/json, text/event-stream",
        )];
        execute(&client, prepare(&d1).unwrap(), None).await.unwrap();

        // 2. JSON 请求体带 "stream": true → Accept-Encoding: identity
        let mut d2 = draft(Method::Post, server.uri());
        d2.body = BodyKind::Raw {
            format: RawFormat::Json,
            text: r#"{"model":"gpt","stream":true}"#.into(),
        };
        execute(&client, prepare(&d2).unwrap(), None).await.unwrap();

        // 3. 用户显式指定了 Accept-Encoding → 尊重用户设置
        let mut d3 = draft(Method::Get, server.uri());
        d3.headers = vec![
            KeyValue::new("Accept", "text/event-stream"),
            KeyValue::new("Accept-Encoding", "gzip"),
        ];
        execute(&client, prepare(&d3).unwrap(), None).await.unwrap();

        // 4. 非流式请求（"stream": false）→ 保留默认的 gzip, br, zstd
        let mut d4 = draft(Method::Post, server.uri());
        d4.body = BodyKind::Raw {
            format: RawFormat::Json,
            text: r#"{"model":"gpt","stream":false}"#.into(),
        };
        execute(&client, prepare(&d4).unwrap(), None).await.unwrap();

        let reqs = server.received_requests().await.unwrap();
        assert_eq!(reqs.len(), 4);
        assert_eq!(reqs[0].headers["accept-encoding"], "identity");
        assert_eq!(reqs[1].headers["accept-encoding"], "identity");
        assert_eq!(reqs[2].headers["accept-encoding"], "gzip");
        assert_eq!(reqs[3].headers["accept-encoding"], "gzip, br, zstd");
    }

    /// 即便服务端忽略 `Accept-Encoding: identity` 强行返回 `Content-Encoding: gzip`，
    /// 只要服务端按事件 sync flush，reqwest 解压流也必须在关流前实时吐出分片。
    #[tokio::test]
    async fn gzip_flushed_sse_stream_forwards_chunks_before_eof() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (gate_tx, gate_rx) = tokio::sync::oneshot::channel::<()>();

        let server = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 4096];
            let mut got = Vec::new();
            while let Ok(n) = sock.read(&mut buf).await {
                if n == 0 {
                    break;
                }
                got.extend_from_slice(&buf[..n]);
                if got.windows(4).any(|w| w == b"\r\n\r\n") {
                    break;
                }
            }
            let head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Encoding: gzip\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n";
            sock.write_all(head.as_bytes()).await.unwrap();

            let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
            gz.write_all(b"data: first\n\n").unwrap();
            gz.flush().unwrap();
            let part1 = std::mem::take(gz.get_mut());
            let frame1 = format!("{:x}\r\n", part1.len());
            sock.write_all(frame1.as_bytes()).await.unwrap();
            sock.write_all(&part1).await.unwrap();
            sock.write_all(b"\r\n").await.unwrap();
            sock.flush().await.unwrap();

            // 等客户端确认在途已收到第一块，再放行第二块与结束帧
            let _ = gate_rx.await;

            gz.write_all(b"data: second\n\n").unwrap();
            let part2 = gz.finish().unwrap();
            let frame2 = format!("{:x}\r\n", part2.len());
            sock.write_all(frame2.as_bytes()).await.unwrap();
            sock.write_all(&part2).await.unwrap();
            sock.write_all(b"\r\n0\r\n\r\n").await.unwrap();
            sock.flush().await.unwrap();
        });

        let (tx, mut rx) = tokio::sync::mpsc::channel(64);
        let client = build_client();
        let url = format!("http://{addr}/sse");
        let exec = tokio::spawn(async move {
            execute(
                &client,
                prepare(&draft(Method::Get, url)).unwrap(),
                Some(tx),
            )
            .await
        });

        let mut received_before_eof = Vec::new();
        tokio::time::timeout(Duration::from_secs(3), async {
            while let Some(ev) = rx.recv().await {
                if let StreamEvent::Chunk(chunk) = ev {
                    received_before_eof.extend_from_slice(&chunk);
                    if received_before_eof
                        .windows(b"data: first\n\n".len())
                        .any(|w| w == b"data: first\n\n")
                    {
                        break;
                    }
                }
            }
        })
        .await
        .expect("第一块 gzip SSE 分片必须在关流前到达");

        gate_tx.send(()).unwrap();
        let resp = exec.await.unwrap().unwrap();
        server.await.unwrap();
        assert_eq!(
            resp.body.memory().unwrap(),
            b"data: first\n\ndata: second\n\n"
        );
    }

    async fn run_with_threshold(d: &RequestDraft, threshold: u64) -> HttpResponse {
        let client = build_client();
        execute_with_threshold(
            &client,
            prepare(d).unwrap(),
            None,
            threshold,
            Instant::now(),
        )
        .await
        .unwrap()
    }

    async fn serve_bytes(body: Vec<u8>) -> MockServer {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(body))
            .mount(&server)
            .await;
        server
    }

    #[tokio::test]
    async fn body_at_or_below_threshold_stays_in_memory() {
        for size in [1023usize, 1024] {
            let server = serve_bytes(vec![b'a'; size]).await;
            let resp = run_with_threshold(&draft(Method::Get, server.uri()), 1024).await;
            assert!(!resp.body.is_spilled(), "{size} bytes must stay in memory");
            assert_eq!(resp.body.memory().unwrap().len(), size);
            assert_eq!(resp.body.path(), None);
            assert_eq!(resp.meta.body_len, size as u64);
        }
    }

    #[tokio::test]
    async fn body_over_threshold_is_spilled_to_disk_with_head() {
        let mut body = vec![b'a'; 1025];
        body[0] = b'{';
        body[1024] = b'z';
        let server = serve_bytes(body.clone()).await;
        let resp = run_with_threshold(&draft(Method::Get, server.uri()), 1024).await;
        assert!(resp.body.is_spilled());
        assert!(resp.body.memory().is_none());
        assert_eq!(resp.body.len(), 1025);
        assert_eq!(resp.meta.body_len, 1025);
        assert_eq!(resp.body.head(4), b"{aaa");
        // 1025 < HEAD_BYTES：head 就是全文
        assert_eq!(resp.body.head(usize::MAX), &body[..]);
        let path = resp.body.path().unwrap().to_path_buf();
        assert_eq!(std::fs::read(&path).unwrap(), body);
        drop(resp);
        assert!(
            !path.exists(),
            "spill file must be deleted when the last BodyStore is dropped"
        );
    }

    #[tokio::test]
    async fn spilled_head_is_capped_at_head_bytes() {
        let size = HEAD_BYTES + 1;
        let server = serve_bytes(vec![b'b'; size]).await;
        let resp = run_with_threshold(&draft(Method::Get, server.uri()), 4096).await;
        assert!(resp.body.is_spilled());
        assert_eq!(resp.body.head(usize::MAX).len(), HEAD_BYTES);
        assert_eq!(resp.body.len(), size as u64);
        assert_eq!(
            std::fs::metadata(resp.body.path().unwrap()).unwrap().len(),
            size as u64
        );
    }

    #[tokio::test]
    async fn chunked_gzip_body_over_threshold_is_spilled() {
        // gzip 响应无可用 Content-Length（reqwest 解压后 content_length() 为 None），走流式累积中的落盘分支
        let server = MockServer::start().await;
        let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        enc.write_all(&vec![b'a'; 4096]).unwrap();
        let gz = enc.finish().unwrap();
        Mock::given(method("GET"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_bytes(gz)
                    .insert_header("content-encoding", "gzip"),
            )
            .mount(&server)
            .await;
        let resp = run_with_threshold(&draft(Method::Get, server.uri()), 512).await;
        assert!(resp.body.is_spilled());
        assert_eq!(resp.body.len(), 4096);
        assert_eq!(resp.body.head(usize::MAX), &vec![b'a'; 4096][..]);
    }

    #[tokio::test]
    async fn cloned_body_stores_share_one_spill_file() {
        let server = serve_bytes(vec![b'c'; 2048]).await;
        let resp = run_with_threshold(&draft(Method::Get, server.uri()), 1024).await;
        let path = resp.body.path().unwrap().to_path_buf();
        let second = resp.body.clone();
        drop(resp);
        assert!(path.exists(), "still referenced by the clone");
        drop(second);
        assert!(!path.exists());
    }

    #[test]
    fn effective_headers_merge_user_body_and_defaults() {
        let mut d = draft(Method::Post, "https://x.test/".into());
        d.headers = vec![
            KeyValue::new("Accept", "application/json"),
            KeyValue::new("Content-Length", "999"),
        ];
        d.body = BodyKind::Raw {
            format: RawFormat::Json,
            text: "{}".into(),
        };
        let req = prepare(&d).unwrap();
        let settings = RequestSettings {
            disabled_default_headers: vec!["connection".into()],
            ..RequestSettings::default()
        };
        let headers = effective_headers(&req, &settings);
        let get = |k: &str| {
            headers
                .iter()
                .filter(|(n, _)| n.eq_ignore_ascii_case(k))
                .map(|(_, v)| v.as_str())
                .collect::<Vec<_>>()
        };
        // 用户的同名头盖过默认头，且只出现一次
        assert_eq!(get("accept"), vec!["application/json"]);
        assert_eq!(get("content-type"), vec!["application/json"]);
        assert_eq!(get("user-agent"), vec![USER_AGENT_VALUE]);
        // 关掉的默认头与 hyper 自己算的头都不在
        assert!(get("connection").is_empty());
        assert!(get("content-length").is_empty());
    }

    #[tokio::test]
    async fn progress_reports_received_bytes_for_spilled_bodies() {
        let server = serve_bytes(vec![b'd'; 8192]).await;
        let (tx, mut rx) = tokio::sync::mpsc::channel(64);
        let client = build_client();
        let resp = execute_with_threshold(
            &client,
            prepare(&draft(Method::Get, server.uri())).unwrap(),
            Some(tx),
            1024,
            Instant::now(),
        )
        .await
        .unwrap();
        assert!(resp.body.is_spilled());
        let mut last = None;
        while let Ok(ev) = rx.try_recv() {
            if let StreamEvent::Progress(p) = ev {
                last = Some(p);
            }
        }
        assert_eq!(last.expect("progress").received, 8192);
    }

    /// 假代理：接一条连接，把请求行回传，回 200。
    fn fake_proxy() -> (String, std::sync::mpsc::Receiver<String>) {
        use std::io::{BufRead, BufReader};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            if let Ok((stream, _)) = listener.accept() {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                let _ = reader.read_line(&mut line);
                let _ = tx.send(line.trim_end().to_string());
                let mut stream = stream;
                let _ = stream.write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
                );
            }
        });
        (format!("http://{addr}"), rx)
    }

    fn proxy_settings(mode: ProxyMode, url: &str, no_proxy: &str) -> RequestSettings {
        RequestSettings {
            proxy: ProxySettings {
                mode,
                url: url.into(),
                no_proxy: no_proxy.into(),
            },
            ..RequestSettings::default()
        }
    }

    #[tokio::test]
    async fn manual_proxy_routes_requests() {
        let (proxy, rx) = fake_proxy();
        let client = build_client_with(&proxy_settings(ProxyMode::Manual, &proxy, ""));
        let req = prepare(&draft(Method::Get, "http://target.invalid/x?y=1".into())).unwrap();
        let resp = execute(&client, req, None).await.unwrap();
        assert_eq!(resp.meta.status, 200);
        let line = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(line, "GET http://target.invalid/x?y=1 HTTP/1.1");
    }

    #[tokio::test]
    async fn no_proxy_list_bypasses_the_proxy() {
        let (proxy, rx) = fake_proxy();
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(204))
            .mount(&server)
            .await;
        let client = build_client_with(&proxy_settings(
            ProxyMode::Manual,
            &proxy,
            "localhost, 127.0.0.1",
        ));
        let req = prepare(&draft(Method::Get, format!("{}/direct", server.uri()))).unwrap();
        let resp = execute(&client, req, None).await.unwrap();
        assert_eq!(resp.meta.status, 204, "直连到了 mock 服务器");
        assert!(rx.try_recv().is_err(), "代理不该收到请求");
    }

    const DIGEST_CHALLENGE: &str =
        r#"Digest realm="api", nonce="abc123", qop="auth", algorithm=MD5, opaque="op""#;

    fn digest_draft(server: &MockServer, url_path: &str) -> RequestDraft {
        let mut d = draft(Method::Get, format!("{}{url_path}", server.uri()));
        d.auth = AuthConfig::Digest {
            username: "Mufasa".into(),
            password: "Circle of Life".into(),
        };
        d
    }

    fn param<'a>(header: &'a str, name: &str) -> &'a str {
        let quoted = format!("{name}=\"");
        if let Some(start) = header.find(&quoted) {
            let rest = &header[start + quoted.len()..];
            return &rest[..rest.find('"').unwrap()];
        }
        let bare = format!("{name}=");
        let start = header.find(&bare).unwrap() + bare.len();
        let rest = &header[start..];
        &rest[..rest.find(',').unwrap_or(rest.len())]
    }

    /// 401 + Digest challenge → 带正确应答重发一次；应答按服务端的参数重算后一致。
    #[tokio::test]
    async fn digest_retries_once_with_a_valid_response() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/d"))
            .and(header_regex("authorization", "^Digest "))
            .respond_with(ResponseTemplate::new(200).set_body_string("ok"))
            .with_priority(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/d"))
            .respond_with(
                ResponseTemplate::new(401).insert_header("www-authenticate", DIGEST_CHALLENGE),
            )
            .mount(&server)
            .await;
        let resp = run(&digest_draft(&server, "/d?x=1")).await.unwrap();
        assert_eq!(resp.meta.status, 200);
        let received = server.received_requests().await.unwrap();
        assert_eq!(received.len(), 2);
        assert!(
            received[0].headers.get("authorization").is_none(),
            "首次不带凭据"
        );
        let auth = received[1].headers["authorization"]
            .to_str()
            .unwrap()
            .to_string();
        assert_eq!(param(&auth, "uri"), "/d?x=1");
        assert_eq!(param(&auth, "opaque"), "op");
        let challenge = digest::pick_challenge([DIGEST_CHALLENGE]).unwrap();
        let expected = digest::authorization(
            &challenge,
            "Mufasa",
            "Circle of Life",
            "GET",
            "/d?x=1",
            param(&auth, "cnonce"),
        )
        .unwrap();
        assert_eq!(auth, expected);
    }

    /// 重发后还是 401（密码错）：原样返回，不再重试。
    #[tokio::test]
    async fn digest_gives_up_after_one_retry() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(
                ResponseTemplate::new(401).insert_header("www-authenticate", DIGEST_CHALLENGE),
            )
            .mount(&server)
            .await;
        let resp = run(&digest_draft(&server, "/d")).await.unwrap();
        assert_eq!(resp.meta.status, 401);
        assert_eq!(server.received_requests().await.unwrap().len(), 2);
    }

    /// 401 但不是 Digest challenge：不重试；非 401 更不会。
    #[tokio::test]
    async fn digest_needs_a_digest_challenge_to_retry() {
        let server = MockServer::start().await;
        Mock::given(path("/basic"))
            .respond_with(
                ResponseTemplate::new(401).insert_header("www-authenticate", r#"Basic realm="x""#),
            )
            .mount(&server)
            .await;
        Mock::given(path("/ok"))
            .respond_with(ResponseTemplate::new(200))
            .mount(&server)
            .await;
        assert_eq!(
            run(&digest_draft(&server, "/basic"))
                .await
                .unwrap()
                .meta
                .status,
            401
        );
        assert_eq!(
            run(&digest_draft(&server, "/ok"))
                .await
                .unwrap()
                .meta
                .status,
            200
        );
        assert_eq!(server.received_requests().await.unwrap().len(), 2);
    }

    /// 文件请求体在重发时重新打开：两次都发出完整内容。
    #[tokio::test]
    async fn digest_replays_a_file_body() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(
                ResponseTemplate::new(401).insert_header("www-authenticate", DIGEST_CHALLENGE),
            )
            .mount(&server)
            .await;
        let mut file = tempfile::NamedTempFile::new().unwrap();
        file.write_all(b"payload-bytes").unwrap();
        let mut d = digest_draft(&server, "/upload");
        d.method = Method::Post;
        d.body = BodyKind::Binary {
            path: file.path().to_path_buf(),
            content_type: None,
        };
        run(&d).await.unwrap();
        let received = server.received_requests().await.unwrap();
        assert_eq!(received.len(), 2);
        assert!(received.iter().all(|r| r.body == b"payload-bytes"));
    }

    /// SigV4：服务端收到的请求按 SignedHeaders 列出的头重算签名，必须与 Authorization 一致；
    /// 请求体哈希、Content-Type 与 host 都在签名范围内。
    #[tokio::test]
    async fn sigv4_signs_the_request_as_sent() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200))
            .mount(&server)
            .await;
        let mut d = draft(Method::Post, format!("{}/p/a b?z=1&a=2", server.uri()));
        d.headers.push(KeyValue::new("X-Trace", "t1"));
        d.body = BodyKind::Raw {
            format: RawFormat::Json,
            text: "{\"k\":1}".into(),
        };
        let config = SigV4Config {
            access_key: "AK".into(),
            secret_key: "SK".into(),
            session_token: "ST".into(),
            region: "eu-west-1".into(),
            service: "execute-api".into(),
        };
        d.auth = AuthConfig::AwsSigV4 {
            access_key: config.access_key.clone(),
            secret_key: config.secret_key.clone(),
            session_token: config.session_token.clone(),
            region: config.region.clone(),
            service: config.service.clone(),
        };
        assert_eq!(run(&d).await.unwrap().meta.status, 200);
        let req = &server.received_requests().await.unwrap()[0];
        let header = |n: &str| req.headers[n].to_str().unwrap().to_string();
        let auth = header("authorization");
        assert!(
            auth.starts_with("AWS4-HMAC-SHA256 Credential=AK/"),
            "{auth}"
        );
        assert_eq!(
            header("x-amz-content-sha256"),
            sigv4::sha256_hex(b"{\"k\":1}")
        );
        assert_eq!(header("x-amz-security-token"), "ST");
        let signed = auth
            .split("SignedHeaders=")
            .nth(1)
            .unwrap()
            .split(',')
            .next()
            .unwrap()
            .to_string();
        for must in ["content-type", "host", "x-amz-date", "x-trace"] {
            assert!(signed.split(';').any(|h| h == must), "{signed}");
        }
        let headers: Vec<(String, String)> = signed
            .split(';')
            .map(|n| (n.to_string(), header(n)))
            .collect();
        let expected = sigv4::authorization(
            &config,
            "POST",
            &req.url,
            &headers,
            &header("x-amz-content-sha256"),
            &header("x-amz-date"),
        );
        assert_eq!(auth, expected);
    }

    /// 文件请求体：哈希按文件内容算。
    #[tokio::test]
    async fn sigv4_hashes_a_file_body() {
        let server = MockServer::start().await;
        Mock::given(method("PUT"))
            .respond_with(ResponseTemplate::new(200))
            .mount(&server)
            .await;
        let mut file = tempfile::NamedTempFile::new().unwrap();
        file.write_all(b"file-bytes").unwrap();
        let mut d = draft(Method::Put, format!("{}/o", server.uri()));
        d.body = BodyKind::Binary {
            path: file.path().to_path_buf(),
            content_type: None,
        };
        d.auth = AuthConfig::AwsSigV4 {
            access_key: "AK".into(),
            secret_key: "SK".into(),
            session_token: String::new(),
            region: "us-east-1".into(),
            service: "s3".into(),
        };
        run(&d).await.unwrap();
        let req = &server.received_requests().await.unwrap()[0];
        assert_eq!(
            req.headers["x-amz-content-sha256"].to_str().unwrap(),
            sigv4::sha256_hex(b"file-bytes")
        );
        assert!(req.headers.get("x-amz-security-token").is_none());
    }

    /// OAuth 2.0 客户端凭证：先到令牌端点取令牌，再以 Bearer 发出；令牌写进挂上的缓存。
    #[tokio::test]
    async fn oauth2_client_credentials_injects_bearer_and_caches() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "access_token": "AT", "expires_in": 3600
            })))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api"))
            .and(header("authorization", "Bearer AT"))
            .respond_with(ResponseTemplate::new(200))
            .mount(&server)
            .await;
        let mut d = draft(Method::Get, format!("{}/api", server.uri()));
        d.auth = AuthConfig::OAuth2 {
            grant: crate::model::OAuth2Grant::ClientCredentials,
            token_url: format!("{}/token", server.uri()),
            auth_url: String::new(),
            client_id: "c".into(),
            client_secret: "s".into(),
            scope: String::new(),
            redirect_port: 0,
            username: String::new(),
            password: String::new(),
            device_auth_url: String::new(),
            audience: String::new(),
            client_auth_in_body: false,
            use_id_token: false,
        };
        let store = TokenStore::default();
        for _ in 0..2 {
            let mut req = prepare(&d).unwrap();
            req.tokens = Some(store.clone());
            let resp = execute(&build_client(), req, None).await.unwrap();
            assert_eq!(resp.meta.status, 200);
        }
        assert_eq!(store.snapshot().tokens.len(), 1);
    }

    /// 授权码模式还没有令牌：明确报错，不发出请求。
    #[tokio::test]
    async fn oauth2_authorization_code_without_token_fails_before_sending() {
        let server = MockServer::start().await;
        let mut d = draft(Method::Get, format!("{}/api", server.uri()));
        d.auth = AuthConfig::OAuth2 {
            grant: crate::model::OAuth2Grant::AuthorizationCode,
            token_url: format!("{}/token", server.uri()),
            auth_url: format!("{}/authorize", server.uri()),
            client_id: "c".into(),
            client_secret: String::new(),
            scope: String::new(),
            redirect_port: 0,
            username: String::new(),
            password: String::new(),
            device_auth_url: String::new(),
            audience: String::new(),
            client_auth_in_body: false,
            use_id_token: false,
        };
        let err = run(&d).await.unwrap_err();
        assert_eq!(
            err,
            RequestError::OAuth(oauth2::OAuthError::NeedsAuthorization)
        );
        assert!(server.received_requests().await.unwrap().is_empty());
    }

    /// 手写了 Authorization 头时不走 Digest。
    #[test]
    fn explicit_authorization_header_disables_digest() {
        let mut d = draft(Method::Get, "http://h/".into());
        d.auth = AuthConfig::Digest {
            username: "u".into(),
            password: "p".into(),
        };
        assert!(prepare(&d).unwrap().digest.is_some());
        d.headers.push(KeyValue::new("Authorization", "Token x"));
        assert!(prepare(&d).unwrap().digest.is_none());
    }

    #[test]
    fn proxy_settings_validate_urls() {
        assert!(
            proxy_settings(ProxyMode::Manual, "http://127.0.0.1:8080", "")
                .proxy
                .validate()
                .is_ok()
        );
        assert!(
            proxy_settings(ProxyMode::Manual, "socks5://127.0.0.1:1080", "")
                .proxy
                .validate()
                .is_ok()
        );
        assert!(
            proxy_settings(ProxyMode::Manual, "{{proxy}}", "")
                .proxy
                .validate()
                .is_ok(),
            "变量展开前不校验"
        );
        assert!(
            proxy_settings(ProxyMode::Manual, "", "")
                .proxy
                .validate()
                .is_err()
        );
        assert!(
            proxy_settings(ProxyMode::Manual, "ftp://x", "")
                .proxy
                .validate()
                .is_err()
        );
        assert!(
            proxy_settings(ProxyMode::System, "", "")
                .proxy
                .validate()
                .is_ok()
        );
        let old: RequestSettings = serde_json::from_str("{}").unwrap();
        assert_eq!(old.proxy.mode, ProxyMode::System, "旧设置文件默认跟随系统");
    }

    #[tokio::test]
    async fn connection_refused_is_classified() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        let err = run(&draft(Method::Get, format!("http://127.0.0.1:{port}/")))
            .await
            .unwrap_err();
        assert!(matches!(err, RequestError::ConnectionRefused(_)), "{err:?}");
    }

    /// 回归：reqwest 会把 ` for url (<url>)` 拼进顶层错误文本，URL 里的
    /// "dns"/"tls"/"resolve" 等字样不得影响分类。
    #[tokio::test]
    async fn url_keywords_do_not_affect_classification() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        let err = run(&draft(
            Method::Get,
            format!("http://127.0.0.1:{port}/dns/tls/resolve"),
        ))
        .await
        .unwrap_err();
        assert!(matches!(err, RequestError::ConnectionRefused(_)), "{err:?}");
    }

    #[tokio::test]
    async fn dns_failure_is_classified() {
        // 某些本地代理（如 Clash 的 fake-ip 模式）会把任意域名解析到 198.18.0.0/15，
        // 此时无法测到真正的 DNS 失败，跳过而不是误报。
        if tokio::net::lookup_host("nonexistent.invalid:80")
            .await
            .is_ok()
        {
            eprintln!("skipped: environment resolves nonexistent.invalid (fake-ip DNS?)");
            return;
        }
        let err = run(&draft(Method::Get, "http://nonexistent.invalid/".into()))
            .await
            .unwrap_err();
        assert!(matches!(err, RequestError::Dns(_)), "{err:?}");
    }

    #[test]
    fn prepare_rejects_invalid_header_and_url() {
        let mut d = draft(Method::Get, "https://x.com".into());
        d.headers = vec![KeyValue::new("bad header", "x")];
        assert!(matches!(prepare(&d), Err(RequestError::InvalidHeader(_))));
        let d = draft(Method::Get, "".into());
        assert!(matches!(prepare(&d), Err(RequestError::EmptyUrl)));
        let d = draft(Method::Get, "ftp://x.com".into());
        assert!(matches!(prepare(&d), Err(RequestError::InvalidUrl(_))));
    }

    #[test]
    fn prepare_skips_disabled_and_blank_headers() {
        let mut d = draft(Method::Get, "https://x.com".into());
        d.headers = vec![
            KeyValue::new("X-A", "1"),
            KeyValue {
                enabled: false,
                ..KeyValue::new("X-B", "2")
            },
            KeyValue::new("  ", ""),
        ];
        let req = prepare(&d).unwrap();
        assert_eq!(req.headers, vec![("X-A".to_string(), "1".to_string())]);
    }

    /// Creates a uniquely isolated temp directory and writes `name` inside it.
    fn temp_upload_file(name: &str, payload: &[u8]) -> (tempfile::TempDir, std::path::PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(name);
        std::fs::write(&path, payload).unwrap();
        (dir, path)
    }

    #[tokio::test]
    async fn file_body_is_streamed_with_content_length_and_type() {
        // 300 KB：大于 ReaderStream 的单块（4 KiB），保证走多块流式路径
        let payload: Vec<u8> = (0..300_000u32).map(|i| b'0' + (i % 10) as u8).collect();
        let (_dir, path) = temp_upload_file("upload.json", &payload);
        let server = MockServer::start().await;
        Mock::given(method("PUT"))
            .and(header("content-type", "application/json"))
            .and(header("content-length", "300000"))
            .and(body_bytes(payload.clone()))
            .respond_with(ResponseTemplate::new(200))
            .mount(&server)
            .await;
        let mut d = draft(Method::Put, server.uri());
        d.body = BodyKind::Binary {
            path: path.clone(),
            content_type: Some(guess_content_type(&path).to_string()),
        };
        assert_eq!(run(&d).await.unwrap().meta.status, 200);
    }

    #[tokio::test]
    async fn user_content_type_overrides_file_guess() {
        let (_dir, path) = temp_upload_file("upload.bin", b"xyz");
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(header("content-type", "text/plain"))
            .and(body_bytes(b"xyz".to_vec()))
            .respond_with(ResponseTemplate::new(200))
            .mount(&server)
            .await;
        let mut d = draft(Method::Post, server.uri());
        d.headers = vec![KeyValue::new("Content-Type", "text/plain")];
        d.body = BodyKind::Binary {
            path: path.clone(),
            content_type: Some("application/octet-stream".into()),
        };
        assert_eq!(run(&d).await.unwrap().meta.status, 200);
    }

    #[tokio::test]
    async fn directory_as_file_body_is_reported_as_file_body_error() {
        let dir = tempfile::tempdir().unwrap();
        let mut d = draft(Method::Post, "http://127.0.0.1:1/".into());
        d.body = BodyKind::Binary {
            path: dir.path().to_path_buf(),
            content_type: None,
        };
        let err = run(&d).await.unwrap_err();
        assert!(matches!(err, RequestError::FileBody(_)), "{err:?}");
    }

    #[tokio::test]
    async fn missing_file_is_reported_as_file_body_error() {
        let mut d = draft(Method::Post, "http://127.0.0.1:1/".into());
        d.body = BodyKind::Binary {
            path: "/nonexistent/getcat/upload.bin".into(),
            content_type: None,
        };
        let err = run(&d).await.unwrap_err();
        assert!(matches!(err, RequestError::FileBody(_)), "{err:?}");
        assert!(err.to_string().contains("upload.bin"));
    }

    #[test]
    fn prepare_rejects_empty_file_path() {
        let mut d = draft(Method::Post, "https://x.com".into());
        d.body = BodyKind::Binary {
            path: std::path::PathBuf::new(),
            content_type: None,
        };
        assert!(matches!(prepare(&d), Err(RequestError::FileBody(_))));
    }

    #[test]
    fn content_type_is_guessed_from_extension() {
        use std::path::Path;
        assert_eq!(guess_content_type(Path::new("a.JSON")), "application/json");
        assert_eq!(guess_content_type(Path::new("a.xml")), "application/xml");
        assert_eq!(guess_content_type(Path::new("a.txt")), "text/plain");
        assert_eq!(guess_content_type(Path::new("a.png")), "image/png");
        assert_eq!(guess_content_type(Path::new("a.jpeg")), "image/jpeg");
        assert_eq!(
            guess_content_type(Path::new("a")),
            "application/octet-stream"
        );
        assert_eq!(
            guess_content_type(Path::new("a.weird")),
            "application/octet-stream"
        );
    }

    /// Content-Type 恰好一个且是 multipart；有 Content-Length、无 Transfer-Encoding（定长而非 chunked）。
    struct MultipartFixedLength;
    impl wiremock::Match for MultipartFixedLength {
        fn matches(&self, req: &wiremock::Request) -> bool {
            let cts: Vec<_> = req.headers.get_all("content-type").iter().collect();
            cts.len() == 1
                && cts[0]
                    .to_str()
                    .map(|v| v.starts_with("multipart/form-data; boundary="))
                    .unwrap_or(false)
                && req.headers.contains_key("content-length")
                && !req.headers.contains_key("transfer-encoding")
        }
    }

    #[tokio::test]
    async fn form_data_is_sent_as_fixed_length_multipart() {
        // 300 KB：大于 ReaderStream 单块，保证文件 part 走多块流式路径
        let payload: Vec<u8> = (0..300_000u32).map(|i| b'0' + (i % 10) as u8).collect();
        let (_dir, path) = temp_upload_file("form-upload.json", &payload);
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(MultipartFixedLength)
            .and(body_string_contains("name=\"note\""))
            .and(body_string_contains("hi there"))
            .and(body_string_contains(
                "name=\"doc\"; filename=\"form-upload.json\"",
            ))
            .and(body_string_contains("Content-Type: application/json"))
            .and(body_string_contains(
                std::str::from_utf8(&payload[..4096]).unwrap(),
            ))
            .respond_with(ResponseTemplate::new(200))
            .mount(&server)
            .await;
        let mut d = draft(Method::Post, server.uri());
        d.body = BodyKind::FormData {
            fields: vec![
                FormField::text("note", "hi there"),
                FormField::file("doc", path.clone()),
            ],
        };
        assert_eq!(run(&d).await.unwrap().meta.status, 200);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn form_data_ignores_user_content_type_header() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(MultipartFixedLength)
            .and(header("x-keep", "1"))
            .respond_with(ResponseTemplate::new(200))
            .mount(&server)
            .await;
        let mut d = draft(Method::Post, server.uri());
        d.headers = vec![
            KeyValue::new("Content-Type", "text/plain"),
            KeyValue::new("X-Keep", "1"),
        ];
        d.body = BodyKind::FormData {
            fields: vec![FormField::text("a", "1")],
        };
        assert_eq!(run(&d).await.unwrap().meta.status, 200);
    }

    #[tokio::test]
    async fn empty_form_data_still_sends_multipart() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(header_regex(
                "content-type",
                "^multipart/form-data; boundary=",
            ))
            .respond_with(ResponseTemplate::new(204))
            .mount(&server)
            .await;
        let mut d = draft(Method::Post, server.uri());
        d.body = BodyKind::FormData { fields: vec![] };
        assert_eq!(run(&d).await.unwrap().meta.status, 204);
    }

    #[tokio::test]
    async fn form_data_sends_non_ascii_field_names_raw() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(body_string_contains("name=\"用户名\""))
            .and(body_string_contains("小明"))
            .respond_with(ResponseTemplate::new(200))
            .mount(&server)
            .await;
        let mut d = draft(Method::Post, server.uri());
        d.body = BodyKind::FormData {
            fields: vec![FormField::text("用户名", "小明")],
        };
        assert_eq!(run(&d).await.unwrap().meta.status, 200);
    }

    #[tokio::test]
    async fn form_file_part_uses_explicit_content_type_when_given() {
        let (_dir, path) = temp_upload_file("data.json", b"a,b\n1,2\n");
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(body_string_contains("filename=\"data.json\""))
            .and(body_string_contains("Content-Type: text/csv"))
            .respond_with(ResponseTemplate::new(200))
            .mount(&server)
            .await;
        let mut d = draft(Method::Post, server.uri());
        d.body = BodyKind::FormData {
            fields: vec![FormField {
                value: FormValue::File {
                    path: path.clone(),
                    content_type: Some("text/csv".into()),
                },
                ..FormField::file("f", PathBuf::new())
            }],
        };
        assert_eq!(run(&d).await.unwrap().meta.status, 200);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn prepare_skips_disabled_and_unnamed_form_fields() {
        let mut d = draft(Method::Post, "https://x.com".into());
        d.body = BodyKind::FormData {
            fields: vec![
                FormField::text("a", "1"),
                FormField {
                    enabled: false,
                    ..FormField::text("b", "2")
                },
                FormField::text("", "3"),
                FormField {
                    enabled: false,
                    ..FormField::file("f", PathBuf::new())
                },
            ],
        };
        let req = prepare(&d).unwrap();
        assert_eq!(
            req.body,
            OutboundBody::Multipart {
                parts: vec![OutboundPart::Text {
                    name: "a".into(),
                    value: "1".into()
                }]
            }
        );
    }

    #[test]
    fn prepare_rejects_form_file_without_path_and_names_the_field() {
        let mut d = draft(Method::Post, "https://x.com".into());
        d.body = BodyKind::FormData {
            fields: vec![FormField::file("avatar", PathBuf::new())],
        };
        let err = prepare(&d).unwrap_err();
        assert!(matches!(err, RequestError::FileBody(_)), "{err:?}");
        assert!(
            err.to_string()
                .contains("Field \"avatar\" has no file selected"),
            "{err}"
        );
    }

    #[tokio::test]
    async fn missing_form_file_is_reported_with_field_name() {
        let mut d = draft(Method::Post, "http://127.0.0.1:1/".into());
        d.body = BodyKind::FormData {
            fields: vec![FormField::file(
                "doc",
                "/nonexistent/getcat/report.pdf".into(),
            )],
        };
        let err = run(&d).await.unwrap_err();
        assert!(matches!(err, RequestError::FileBody(_)), "{err:?}");
        let msg = err.to_string();
        assert!(msg.contains("doc") && msg.contains("report.pdf"), "{msg}");
    }

    #[tokio::test]
    async fn directory_as_form_file_is_reported_as_file_body_error() {
        let dir = tempfile::tempdir().unwrap();
        let mut d = draft(Method::Post, "http://127.0.0.1:1/".into());
        d.body = BodyKind::FormData {
            fields: vec![FormField::file("doc", dir.path().to_path_buf())],
        };
        let err = run(&d).await.unwrap_err();
        assert!(err.to_string().contains("Not a regular file"), "{err}");
    }

    #[test]
    fn prepare_applies_bearer_basic_and_api_key_auth() {
        let mut bearer = draft(Method::Get, "https://api.example.com/items".into());
        bearer.auth = AuthConfig::Bearer {
            token: "  sk-123  ".into(),
        };
        let req = prepare(&bearer).unwrap();
        assert_eq!(
            req.headers,
            vec![("Authorization".into(), "Bearer sk-123".into())]
        );

        // 用户显式填写了 Authorization 时，Auth 配置不会重复追加或覆盖
        bearer
            .headers
            .push(KeyValue::new("authorization", "Custom override"));
        let req = prepare(&bearer).unwrap();
        assert_eq!(
            req.headers,
            vec![("authorization".into(), "Custom override".into())]
        );

        let mut basic = draft(Method::Get, "https://api.example.com/items".into());
        basic.auth = AuthConfig::Basic {
            username: "alice".into(),
            password: "secret".into(),
        };
        let req = prepare(&basic).unwrap();
        assert_eq!(
            req.headers,
            vec![("Authorization".into(), "Basic YWxpY2U6c2VjcmV0".into())]
        );

        let mut api_header = draft(Method::Get, "https://api.example.com/items".into());
        api_header.auth = AuthConfig::ApiKey {
            key: "X-API-Key".into(),
            value: "k-42".into(),
            location: ApiKeyLocation::Header,
        };
        let req = prepare(&api_header).unwrap();
        assert_eq!(req.headers, vec![("X-API-Key".into(), "k-42".into())]);

        let mut api_query = draft(Method::Get, "https://api.example.com/items?page=1".into());
        api_query.auth = AuthConfig::ApiKey {
            key: "api_key".into(),
            value: "k-42".into(),
            location: ApiKeyLocation::Query,
        };
        let req = prepare(&api_query).unwrap();
        assert_eq!(
            req.url.as_str(),
            "https://api.example.com/items?page=1&api_key=k-42"
        );
    }

    #[test]
    fn prepare_strips_jsonc_comments_only_for_json_and_graphql_variables() {
        let mut jsonc = draft(Method::Post, "https://api.example.com/items".into());
        jsonc.body = BodyKind::Raw {
            format: RawFormat::Json,
            text: "{\n  // comment\n  \"a\": 1,\n  # trailing\n}".into(),
        };
        let req = prepare(&jsonc).unwrap();
        let OutboundBody::Bytes { data, .. } = req.body else {
            panic!("expected bytes");
        };
        let parsed: serde_json::Value = serde_json::from_slice(&data).unwrap();
        assert_eq!(parsed, serde_json::json!({ "a": 1 }));

        // RawFormat::Text must never strip comments.
        let mut text_body = draft(Method::Post, "https://api.example.com/items".into());
        let raw_text = "// keep me\n# and me";
        text_body.body = BodyKind::Raw {
            format: RawFormat::Text,
            text: raw_text.into(),
        };
        let OutboundBody::Bytes { data, .. } = prepare(&text_body).unwrap().body else {
            panic!("expected bytes");
        };
        assert_eq!(data, raw_text.as_bytes());

        // GraphQL variables support JSONC comments as well.
        let payload = graphql_payload("query { ok }", "{\n  // var\n  \"id\": 7,\n}").unwrap();
        let v: serde_json::Value = serde_json::from_slice(&payload).unwrap();
        assert_eq!(v["variables"], serde_json::json!({ "id": 7 }));
    }

    #[tokio::test]
    async fn per_request_redirect_overrides_work() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/r"))
            .respond_with(ResponseTemplate::new(302).insert_header("location", "/dest"))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/dest"))
            .respond_with(ResponseTemplate::new(200).set_body_string("arrived"))
            .mount(&server)
            .await;

        let client = build_client_with(&RequestSettings {
            follow_redirects: true,
            ..Default::default()
        });
        let mut no_follow = draft(Method::Get, format!("{}/r", server.uri()));
        no_follow.options.follow_redirects = Some(false);
        let res = execute(&client, prepare(&no_follow).unwrap(), None)
            .await
            .unwrap();
        assert_eq!(res.meta.status, 302);

        let follow = draft(Method::Get, format!("{}/r", server.uri()));
        let res2 = execute(&client, prepare(&follow).unwrap(), None)
            .await
            .unwrap();
        assert_eq!(res2.meta.status, 200);
    }

    #[tokio::test]
    async fn follow_original_method_preserves_post_on_302() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/jump"))
            .respond_with(ResponseTemplate::new(302).insert_header("location", "/target"))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/target"))
            .respond_with(ResponseTemplate::new(200).set_body_string("got"))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/target"))
            .respond_with(ResponseTemplate::new(200).set_body_string("posted"))
            .mount(&server)
            .await;

        let client = build_client();
        let mut d = draft(Method::Post, format!("{}/jump", server.uri()));
        let default_res = execute(&client, prepare(&d).unwrap(), None).await.unwrap();
        assert_eq!(default_res.body.memory().unwrap(), b"got");

        d.options.follow_original_method = true;
        let kept_res = execute(&client, prepare(&d).unwrap(), None).await.unwrap();
        assert_eq!(kept_res.body.memory().unwrap(), b"posted");
    }

    #[tokio::test]
    async fn cross_origin_redirect_auth_and_referer_flags() {
        let s1 = MockServer::start().await;
        let s2 = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/start"))
            .respond_with(
                ResponseTemplate::new(302).insert_header("location", format!("{}/end", s2.uri())),
            )
            .mount(&s1)
            .await;
        Mock::given(method("GET"))
            .and(path("/end"))
            .respond_with(ResponseTemplate::new(200).set_body_string("ok"))
            .mount(&s2)
            .await;

        let client = build_client();
        let mut d = draft(Method::Get, format!("{}/start", s1.uri()));
        d.headers = vec![
            crate::model::KeyValue::new("Authorization", "Bearer secret"),
            crate::model::KeyValue::new("Referer", "https://origin.example/page"),
        ];
        // Default strips Authorization on cross-origin redirect and keeps Referer.
        execute(&client, prepare(&d).unwrap(), None).await.unwrap();
        let reqs = s2.received_requests().await.unwrap();
        assert!(reqs[0].headers.get("authorization").is_none());
        assert!(reqs[0].headers.get("referer").is_some());

        // With both flags flipped: keep Authorization, strip Referer.
        d.options.follow_auth_header = true;
        d.options.remove_referer_on_redirect = true;
        execute(&client, prepare(&d).unwrap(), None).await.unwrap();
        let reqs2 = s2.received_requests().await.unwrap();
        assert_eq!(
            reqs2[1]
                .headers
                .get("authorization")
                .unwrap()
                .to_str()
                .unwrap(),
            "Bearer secret"
        );
        assert!(reqs2[1].headers.get("referer").is_none());
    }

    #[tokio::test]
    async fn disable_cookies_prevents_sending_and_storing() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/set"))
            .respond_with(ResponseTemplate::new(200).insert_header("set-cookie", "sid=abc; Path=/"))
            .mount(&server)
            .await;

        let jar = SharedJar::default();
        let clients = build_clients_with_jar(&RequestSettings::default(), Some(&jar));

        let mut d = draft(Method::Get, format!("{}/set", server.uri()));
        d.options.disable_cookies = true;
        let client = clients.get(d.options.client_key());
        execute(&client, prepare(&d).unwrap(), None).await.unwrap();
        assert!(jar.list("global").is_empty());

        d.options.disable_cookies = false;
        let client_with_jar = clients.get(d.options.client_key());
        execute(&client_with_jar, prepare(&d).unwrap(), None)
            .await
            .unwrap();
        assert_eq!(jar.list("global").len(), 1);
    }

    #[tokio::test]
    async fn per_request_timeout_override_triggers_timeout() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/slow"))
            .respond_with(ResponseTemplate::new(200).set_delay(Duration::from_secs(3)))
            .mount(&server)
            .await;

        let client = build_client(); // global timeout_secs = 0 (unlimited)
        let mut d = draft(Method::Get, format!("{}/slow", server.uri()));
        d.options.timeout_secs = Some(1);
        let err = execute(&client, prepare(&d).unwrap(), None)
            .await
            .unwrap_err();
        assert_eq!(err, RequestError::Timeout);
    }

    #[tokio::test]
    async fn per_request_max_redirects_override() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/a"))
            .respond_with(ResponseTemplate::new(302).insert_header("location", "/b"))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/b"))
            .respond_with(ResponseTemplate::new(302).insert_header("location", "/c"))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/c"))
            .respond_with(ResponseTemplate::new(200))
            .mount(&server)
            .await;

        let client = build_client();
        let mut d = draft(Method::Get, format!("{}/a", server.uri()));
        d.options.max_redirects = Some(1);
        let err = execute(&client, prepare(&d).unwrap(), None)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("too many redirects"), "{err}");
    }

    #[test]
    fn api_key_cookie_merges_and_respects_manual_override() {
        let mut d = draft(Method::Get, "https://example.com/api".into());
        d.auth = AuthConfig::ApiKey {
            key: "sid".into(),
            value: "abc".into(),
            location: ApiKeyLocation::Cookie,
        };
        let req = prepare(&d).unwrap();
        assert!(req.headers.contains(&("Cookie".into(), "sid=abc".into())));

        // Merges cleanly into existing Cookie header.
        d.headers = vec![KeyValue::new("Cookie", "lang=en")];
        let req2 = prepare(&d).unwrap();
        assert!(
            req2.headers
                .contains(&("Cookie".into(), "lang=en; sid=abc".into())),
            "{:?}",
            req2.headers
        );

        // Does not duplicate when user already set the same cookie name manually.
        d.headers = vec![KeyValue::new("Cookie", "sid=manual; lang=en")];
        let req3 = prepare(&d).unwrap();
        assert!(
            req3.headers
                .contains(&("Cookie".into(), "sid=manual; lang=en".into())),
            "{:?}",
            req3.headers
        );
    }

    #[tokio::test]
    async fn jwt_bearer_signs_dynamically_at_send_time() {
        use base64::Engine as _;
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/protected"))
            .respond_with(ResponseTemplate::new(200))
            .mount(&server)
            .await;

        let mut d = draft(Method::Get, format!("{}/protected", server.uri()));
        d.auth = AuthConfig::JwtBearer {
            algorithm: crate::model::JwtAlgorithm::Hs256,
            secret: "my-hmac-secret".into(),
            secret_base64: false,
            payload: r#"{"sub":"cat-1"}"#.into(),
            header_prefix: "Bearer".into(),
        };
        let resp = run(&d).await.unwrap();
        assert_eq!(resp.meta.status, 200);

        let received = &server.received_requests().await.unwrap()[0];
        let auth = received.headers["authorization"].to_str().unwrap();
        let token = auth.strip_prefix("Bearer ").expect("Bearer prefix");
        let parts: Vec<&str> = token.split('.').collect();
        assert_eq!(parts.len(), 3);
        let sig = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(parts[2])
            .unwrap();
        let key = aws_lc_rs::hmac::Key::new(aws_lc_rs::hmac::HMAC_SHA256, b"my-hmac-secret");
        aws_lc_rs::hmac::verify(&key, format!("{}.{}", parts[0], parts[1]).as_bytes(), &sig)
            .unwrap();
    }

    #[tokio::test]
    async fn oauth2_use_id_token_sends_id_token_in_authorization_header() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "access_token": "AT-VAL",
                "id_token": "ID-TOKEN-VAL",
                "expires_in": 3600
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api"))
            .and(header("authorization", "Bearer ID-TOKEN-VAL"))
            .respond_with(ResponseTemplate::new(200))
            .expect(1)
            .mount(&server)
            .await;

        let mut d = draft(Method::Get, format!("{}/api", server.uri()));
        d.auth = AuthConfig::OAuth2 {
            grant: crate::model::OAuth2Grant::Password,
            token_url: format!("{}/token", server.uri()),
            auth_url: String::new(),
            client_id: "cid".into(),
            client_secret: "sec".into(),
            scope: "openid".into(),
            redirect_port: 0,
            username: "bob".into(),
            password: "pw".into(),
            device_auth_url: String::new(),
            audience: "https://api.test".into(),
            client_auth_in_body: true,
            use_id_token: true,
        };
        let resp = run(&d).await.unwrap();
        assert_eq!(resp.meta.status, 200);
    }

    #[tokio::test]
    async fn custom_root_ca_trusts_local_https_server_and_rejects_bad_ca_file() {
        use rcgen::{BasicConstraints, CertificateParams, DnType, IsCa, Issuer, KeyPair};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let ca_key = KeyPair::generate().unwrap();
        let mut ca_params = CertificateParams::new(Vec::<String>::new()).unwrap();
        ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        ca_params
            .distinguished_name
            .push(DnType::CommonName, "GetCat Custom CA");
        let ca_cert = ca_params.self_signed(&ca_key).unwrap();
        let issuer = Issuer::new(ca_params, ca_key);

        let srv_key = KeyPair::generate().unwrap();
        let srv_cert = CertificateParams::new(vec!["localhost".to_string()])
            .unwrap()
            .signed_by(&srv_key, &issuer)
            .unwrap();

        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let srv_cfg = rustls::ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(
                vec![srv_cert.der().clone()],
                rustls::pki_types::PrivateKeyDer::Pkcs8(srv_key.serialize_der().into()),
            )
            .unwrap();
        let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(srv_cfg));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            while let Ok((tcp, _)) = listener.accept().await {
                let acceptor = acceptor.clone();
                tokio::spawn(async move {
                    let Ok(mut tls) = acceptor.accept(tcp).await else {
                        return;
                    };
                    let mut buf = [0u8; 4096];
                    let _ = tls.read(&mut buf).await;
                    let _ = tls
                        .write_all(
                            b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
                        )
                        .await;
                    let _ = tls.shutdown().await;
                });
            }
        });

        let dir = tempfile::tempdir().unwrap();
        let ca_path = dir.path().join("custom-ca.pem");
        std::fs::write(&ca_path, ca_cert.pem()).unwrap();

        let d = draft(Method::Get, format!("https://localhost:{port}/"));

        // Without custom CA: verification fails.
        let default_settings = RequestSettings {
            verify_tls: true,
            proxy: ProxySettings {
                mode: ProxyMode::None,
                ..Default::default()
            },
            ..RequestSettings::default()
        };
        let err = execute(
            &build_client_with(&default_settings),
            prepare(&d).unwrap(),
            None,
        )
        .await
        .unwrap_err();
        assert!(matches!(err, RequestError::Tls(_)), "{err:?}");

        // With custom CA: verification succeeds!
        let with_ca = RequestSettings {
            custom_ca_certs: vec![ca_path],
            ..default_settings.clone()
        };
        let resp = execute(&build_client_with(&with_ca), prepare(&d).unwrap(), None)
            .await
            .unwrap();
        assert_eq!(resp.meta.status, 200);
        assert_eq!(resp.body.memory().unwrap(), b"ok");

        // Unreadable custom CA path returns a clear TLS error.
        let bad_ca = RequestSettings {
            custom_ca_certs: vec![dir.path().join("missing-ca.pem")],
            ..default_settings
        };
        let err = execute(&build_client_with(&bad_ca), prepare(&d).unwrap(), None)
            .await
            .unwrap_err();
        assert!(
            matches!(err, RequestError::Tls(ref msg) if msg.contains("missing-ca.pem")),
            "{err:?}"
        );
    }

    #[tokio::test]
    async fn host_resolve_override_routes_unresolvable_domain_to_local_server() {
        let server = MockServer::start().await;
        let port = server.address().port();
        Mock::given(method("GET"))
            .and(path("/resolved"))
            .respond_with(ResponseTemplate::new(200).set_body_string("routed"))
            .mount(&server)
            .await;

        let settings = RequestSettings {
            proxy: ProxySettings {
                mode: ProxyMode::None,
                ..Default::default()
            },
            resolve_overrides: vec![KeyValue::new(
                format!("getcat-override.invalid:{port}"),
                "127.0.0.1",
            )],
            ..RequestSettings::default()
        };
        let client = build_client_with(&settings);
        let d = draft(
            Method::Get,
            format!("http://getcat-override.invalid:{port}/resolved"),
        );
        let resp = execute(&client, prepare(&d).unwrap(), None).await.unwrap();
        assert_eq!(resp.meta.status, 200);
        assert_eq!(resp.body.memory().unwrap(), b"routed");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn unix_domain_socket_transport_sends_http_request() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let dir = tempfile::tempdir().unwrap();
        let sock_path = dir.path().join("getcat-test.sock");
        let listener = tokio::net::UnixListener::bind(&sock_path).unwrap();

        tokio::spawn(async move {
            if let Ok((mut stream, _)) = listener.accept().await {
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).await.unwrap_or(0);
                let req_text = String::from_utf8_lossy(&buf[..n]);
                assert!(req_text.starts_with("GET /unix-ping "), "{req_text}");
                let _ = stream
                    .write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Length: 9\r\nConnection: close\r\n\r\nunix-pong",
                    )
                    .await;
                let _ = stream.shutdown().await;
            }
        });

        let mut d = draft(Method::Get, "http://localhost/unix-ping".into());
        d.options.unix_socket = sock_path.to_string_lossy().into_owned();
        let clients = build_clients();
        let client = clients.get(d.options.client_key());
        let resp = execute(&client, prepare(&d).unwrap(), None).await.unwrap();
        assert_eq!(resp.meta.status, 200);
        assert_eq!(resp.body.memory().unwrap(), b"unix-pong");
    }

    #[test]
    fn handshake_cache_enforces_capacity_and_ttl_expiry() {
        let client = build_client();
        let make = |cipher: &str| TlsDetails {
            version: "TLS 1.3".into(),
            cipher_suite: cipher.into(),
            key_exchange: "X25519".into(),
            post_quantum: false,
            from_earlier_handshake: false,
        };

        // Capacity bound evicts the least-recently-used authority.
        client.remember_handshake_with_limit(
            "a:443".into(),
            make("c1"),
            2,
            Duration::from_secs(60),
        );
        std::thread::sleep(Duration::from_millis(2));
        client.remember_handshake_with_limit(
            "b:443".into(),
            make("c2"),
            2,
            Duration::from_secs(60),
        );
        std::thread::sleep(Duration::from_millis(2));
        // Touch a:443 so b:443 becomes LRU.
        let hit = client
            .earlier_handshake_with_ttl("a:443", Duration::from_secs(60))
            .unwrap();
        assert!(hit.from_earlier_handshake);
        std::thread::sleep(Duration::from_millis(2));
        client.remember_handshake_with_limit(
            "c:443".into(),
            make("c3"),
            2,
            Duration::from_secs(60),
        );

        assert!(
            client
                .earlier_handshake_with_ttl("a:443", Duration::from_secs(60))
                .is_some()
        );
        assert!(
            client
                .earlier_handshake_with_ttl("b:443", Duration::from_secs(60))
                .is_none(),
            "LRU authority b:443 should have been evicted"
        );
        assert!(
            client
                .earlier_handshake_with_ttl("c:443", Duration::from_secs(60))
                .is_some()
        );

        // Zero TTL expires immediately on lookup.
        assert!(
            client
                .earlier_handshake_with_ttl("c:443", Duration::ZERO)
                .is_none()
        );
    }
}
