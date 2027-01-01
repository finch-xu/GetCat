//! reqwest connector instrumentation (DNS resolver + connector layer), host DNS resolve
//! overrides (`--resolve`), and reusable proxy-aware TCP tunneling (HTTP `CONNECT` & SOCKS5)
//! shared by WebSocket, GraphQL subscriptions, and gRPC transports.

use std::collections::HashMap;
use std::future::Future;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use percent_encoding::percent_decode_str;
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};
use tokio::net::TcpStream;

use super::tls_config;
use super::trace;
use crate::dns::GetCatDnsResolver;
use crate::model::{KeyValue, ProxyMode, ProxySettings};

tokio::task_local! {
    /// Target `(host, port)` of the active HTTP request hop so:
    /// 1) `host:port -> ip` resolve overrides match even though `reqwest::dns::Resolve::resolve`
    ///    only receives the hostname, and
    /// 2) proxy hostname lookups are distinguished from target hostname lookups in `ConnTrace`.
    static TARGET_HINT: Option<(String, Option<u16>)>;
}

/// Runs `fut` with the request's target `(host, port)` recorded in task-local storage for
/// `TracingResolver`.
pub(crate) async fn scope_target_hint<F: Future>(
    host: Option<String>,
    port: Option<u16>,
    fut: F,
) -> F::Output {
    let hint = host.map(|h| (normalize_host(&h), port));
    TARGET_HINT.scope(hint, fut).await
}

fn current_target_hint() -> Option<(String, Option<u16>)> {
    TARGET_HINT.try_with(Clone::clone).ok().flatten()
}

/// Pre-parsed host DNS override table (`host` or `host:port` -> IP addresses).
#[derive(Debug, Clone, Default)]
pub struct ResolveOverrides {
    /// Exact `(normalized_host, port)` overrides.
    by_host_port: HashMap<(String, u16), Vec<IpAddr>>,
    /// Wildcard-port `normalized_host` overrides.
    by_host: HashMap<String, Vec<IpAddr>>,
}

impl ResolveOverrides {
    /// Parses enabled `KeyValue` entries (`host` or `host:port` -> IP address).
    /// Malformed or disabled entries are skipped cleanly.
    pub fn from_settings(entries: &[KeyValue]) -> Self {
        let mut table = Self::default();
        for kv in entries.iter().filter(|kv| kv.enabled) {
            let Some((host, port)) = parse_override_key(&kv.key) else {
                continue;
            };
            let Some(ip) = parse_override_ip(&kv.value) else {
                continue;
            };
            match port {
                Some(p) => table.by_host_port.entry((host, p)).or_default().push(ip),
                None => table.by_host.entry(host).or_default().push(ip),
            }
        }
        table
    }

    pub fn is_empty(&self) -> bool {
        self.by_host.is_empty() && self.by_host_port.is_empty()
    }

    /// Looks up overridden addresses for `host` (and optional `port`).
    /// Exact `(host, port)` matches take precedence over port-agnostic `host` matches.
    pub fn lookup(&self, host: &str, port: Option<u16>) -> Option<Vec<SocketAddr>> {
        self.lookup_with_rule(host, port).map(|(addrs, _)| addrs)
    }

    /// Same as [`Self::lookup`], also returning a human-readable summary of the matched rule
    /// (e.g. `api.example.com:8443 → 127.0.0.1`).
    pub fn lookup_with_rule(
        &self,
        host: &str,
        port: Option<u16>,
    ) -> Option<(Vec<SocketAddr>, String)> {
        if self.is_empty() {
            return None;
        }
        let norm = normalize_host(host);
        let out_port = port.unwrap_or(0);
        if let Some(p) = port
            && let Some(ips) = self.by_host_port.get(&(norm.clone(), p))
        {
            let ip_list = ips
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", ");
            let rule = format!("{norm}:{p} → {ip_list}");
            let addrs = ips
                .iter()
                .map(|ip| SocketAddr::new(*ip, out_port))
                .collect();
            return Some((addrs, rule));
        }
        self.by_host.get(&norm).map(|ips| {
            let ip_list = ips
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", ");
            let rule = format!("{norm} → {ip_list}");
            let addrs = ips
                .iter()
                .map(|ip| SocketAddr::new(*ip, out_port))
                .collect();
            (addrs, rule)
        })
    }
}

fn normalize_host(raw: &str) -> String {
    raw.trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim_end_matches('.')
        .to_ascii_lowercase()
}

fn parse_override_key(raw: &str) -> Option<(String, Option<u16>)> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(rest) = trimmed.strip_prefix('[') {
        let (host_part, tail) = rest.split_once(']')?;
        let host = normalize_host(host_part);
        if host.is_empty() {
            return None;
        }
        if tail.is_empty() {
            return Some((host, None));
        }
        let port = tail.strip_prefix(':')?.trim().parse::<u16>().ok()?;
        return Some((host, Some(port)));
    }
    if let Some((left, right)) = trimmed.rsplit_once(':')
        && !left.contains(':')
        && let Ok(port) = right.trim().parse::<u16>()
    {
        let host = normalize_host(left);
        if host.is_empty() {
            return None;
        }
        return Some((host, Some(port)));
    }
    let host = normalize_host(trimmed);
    (!host.is_empty()).then_some((host, None))
}

fn parse_override_ip(raw: &str) -> Option<IpAddr> {
    let trimmed = raw.trim().trim_start_matches('[').trim_end_matches(']');
    if let Ok(ip) = trimmed.parse::<IpAddr>() {
        return Some(ip);
    }
    raw.trim().parse::<SocketAddr>().ok().map(|s| s.ip())
}

/// DNS resolver backed by [`GetCatDnsResolver`] with timing and server-attribution tracing.
#[derive(Debug, Clone)]
pub struct TracingResolver {
    resolver: Arc<GetCatDnsResolver>,
    bypass_cache: bool,
}

impl TracingResolver {
    pub fn new(resolver: Arc<GetCatDnsResolver>, bypass_cache: bool) -> Self {
        Self {
            resolver,
            bypass_cache,
        }
    }
}

impl Resolve for TracingResolver {
    fn resolve(&self, name: Name) -> Resolving {
        let host = name.as_str().to_string();
        let norm_host = normalize_host(&host);
        let resolver = Arc::clone(&self.resolver);
        let bypass_cache = self.bypass_cache;
        let target_hint = current_target_hint();
        let (matches_target, port_hint) = match &target_hint {
            Some((target_host, port)) if *target_host == norm_host => (true, *port),
            Some(_) => (false, None),
            None => (true, None),
        };
        Box::pin(async move {
            trace::dns_start();
            let result = resolver
                .resolve_detailed(&host, port_hint, bypass_cache)
                .await;
            trace::dns_end();
            let resolution = result?;
            if matches_target {
                trace::dns_details(resolution.details);
            }
            // Port is replaced by hyper with the destination URL's port.
            Ok(Box::new(resolution.addrs.into_iter()) as Addrs)
        })
    }
}

/// 包住 reqwest 的整个连接器（DNS + TCP + 代理 + TLS），记建连的开始与结束。
#[derive(Debug, Clone, Copy, Default)]
pub struct TracingLayer;

impl<S> tower_layer::Layer<S> for TracingLayer {
    type Service = TracingConnector<S>;

    fn layer(&self, inner: S) -> Self::Service {
        TracingConnector(inner)
    }
}

#[derive(Debug, Clone)]
pub struct TracingConnector<S>(S);

type BoxFuture<T, E> = Pin<Box<dyn Future<Output = Result<T, E>> + Send>>;

impl<S, Req> tower_service::Service<Req> for TracingConnector<S>
where
    S: tower_service::Service<Req>,
    S::Future: Send + 'static,
    S::Response: 'static,
    S::Error: 'static,
{
    type Response = S::Response;
    type Error = S::Error;
    type Future = BoxFuture<S::Response, S::Error>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.0.poll_ready(cx)
    }

    fn call(&mut self, req: Req) -> Self::Future {
        let fut = self.0.call(req);
        Box::pin(async move {
            trace::connect_start();
            let result = fut.await;
            trace::connect_end(result.is_ok());
            result
        })
    }
}

// ---------------------------------------------------------------------------
// Proxy-aware TCP transport (HTTP CONNECT & SOCKS5) for WS, GraphQL, and gRPC
// ---------------------------------------------------------------------------

/// Underlying byte stream established either directly or through an HTTP(S) CONNECT / SOCKS5 proxy.
#[derive(Debug)]
pub(crate) enum TransportStream {
    Tcp(TcpStream),
    Tls(Box<tokio_rustls::client::TlsStream<TcpStream>>),
}

impl AsyncRead for TransportStream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        match self.get_mut() {
            TransportStream::Tcp(s) => Pin::new(s).poll_read(cx, buf),
            TransportStream::Tls(s) => Pin::new(s).poll_read(cx, buf),
        }
    }
}

impl AsyncWrite for TransportStream {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        match self.get_mut() {
            TransportStream::Tcp(s) => Pin::new(s).poll_write(cx, buf),
            TransportStream::Tls(s) => Pin::new(s).poll_write(cx, buf),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            TransportStream::Tcp(s) => Pin::new(s).poll_flush(cx),
            TransportStream::Tls(s) => Pin::new(s).poll_flush(cx),
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            TransportStream::Tcp(s) => Pin::new(s).poll_shutdown(cx),
            TransportStream::Tls(s) => Pin::new(s).poll_shutdown(cx),
        }
    }
}

/// Resolves which proxy URL (if any) applies to a connection to `(scheme, host, port)`, honoring
/// `ProxyMode` and `no_proxy`. `ws` / `wss` / `grpc` / `grpcs` schemes are mapped to `http`/`https`
/// for `hyper_util`'s matcher so standard `HTTP_PROXY` / `HTTPS_PROXY` / `NO_PROXY` rules apply.
pub(crate) fn resolve_proxy_for_target(
    is_tls: bool,
    host: &str,
    port: u16,
    proxy: &ProxySettings,
) -> Result<Option<url::Url>, String> {
    let scheme = if is_tls { "https" } else { "http" };
    let authority = format_host_port(host, port);
    let uri: http::Uri = format!("{scheme}://{authority}/")
        .parse()
        .map_err(|e| format!("invalid target URI for proxy matching: {e}"))?;

    match proxy.mode {
        ProxyMode::None => Ok(None),
        ProxyMode::System => {
            let matcher = hyper_util::client::proxy::matcher::Matcher::from_system();
            let Some(intercept) = matcher.intercept(&uri) else {
                return Ok(None);
            };
            let parsed = url::Url::parse(&intercept.uri().to_string())
                .map_err(|e| format!("invalid system proxy URL: {e}"))?;
            Ok(Some(parsed))
        }
        ProxyMode::Manual => {
            proxy
                .validate()
                .map_err(|e| format!("invalid proxy configuration: {e}"))?;
            let matcher = hyper_util::client::proxy::matcher::Matcher::builder()
                .all(proxy.url.trim().to_string())
                .no(proxy.no_proxy.trim().to_string())
                .build_lossy();
            if matcher.intercept(&uri).is_none() {
                return Ok(None);
            }
            let parsed =
                url::Url::parse(proxy.url.trim()).map_err(|e| format!("invalid proxy URL: {e}"))?;
            Ok(Some(parsed))
        }
    }
}

/// Connects a TCP stream to `(target_host, target_port)` directly or via an HTTP(S) `CONNECT`
/// or SOCKS5 proxy, honoring `proxy.no_proxy`.
pub(crate) async fn connect_stream_via_proxy(
    target_host: &str,
    target_port: u16,
    target_tls: bool,
    proxy: &ProxySettings,
    verify_tls: bool,
    custom_ca_certs: &[PathBuf],
) -> Result<TransportStream, String> {
    let Some(proxy_url) = resolve_proxy_for_target(target_tls, target_host, target_port, proxy)?
    else {
        let tcp = TcpStream::connect((target_host, target_port))
            .await
            .map_err(|e| e.to_string())?;
        let _ = tcp.set_nodelay(true);
        return Ok(TransportStream::Tcp(tcp));
    };

    let proxy_host = proxy_url
        .host_str()
        .map(|h| h.trim_start_matches('[').trim_end_matches(']'))
        .filter(|h| !h.is_empty())
        .ok_or_else(|| "proxy URL is missing a host".to_string())?;
    let default_port = match proxy_url.scheme() {
        "https" => 443,
        "socks5" | "socks5h" => 1080,
        _ => 80,
    };
    let proxy_port = proxy_url.port().unwrap_or(default_port);

    match proxy_url.scheme() {
        "http" | "https" => {
            let tcp = TcpStream::connect((proxy_host, proxy_port))
                .await
                .map_err(|e| format!("proxy connect failed: {e}"))?;
            let _ = tcp.set_nodelay(true);
            let mut stream = if proxy_url.scheme() == "https" {
                let cfg = tls_config::plain_rustls_config_with(
                    verify_tls,
                    &[b"http/1.1"],
                    custom_ca_certs,
                    None,
                )?;
                let server_name = rustls::pki_types::ServerName::try_from(proxy_host.to_string())
                    .map_err(|e| format!("invalid proxy host '{proxy_host}': {e}"))?;
                let tls = tokio_rustls::TlsConnector::from(cfg)
                    .connect(server_name, tcp)
                    .await
                    .map_err(|e| format!("proxy TLS handshake failed: {e}"))?;
                TransportStream::Tls(Box::new(tls))
            } else {
                TransportStream::Tcp(tcp)
            };
            http_connect_tunnel(&mut stream, target_host, target_port, &proxy_url).await?;
            Ok(stream)
        }
        "socks5" | "socks5h" => {
            let mut tcp = TcpStream::connect((proxy_host, proxy_port))
                .await
                .map_err(|e| format!("SOCKS5 proxy connect failed: {e}"))?;
            let _ = tcp.set_nodelay(true);
            let remote_dns = proxy_url.scheme() == "socks5h";
            socks5_handshake(&mut tcp, target_host, target_port, &proxy_url, remote_dns).await?;
            Ok(TransportStream::Tcp(tcp))
        }
        other => Err(format!("unsupported proxy scheme '{other}'")),
    }
}

fn format_host_port(host: &str, port: u16) -> String {
    let bare = host.trim_start_matches('[').trim_end_matches(']');
    if bare.contains(':') {
        format!("[{bare}]:{port}")
    } else {
        format!("{bare}:{port}")
    }
}

fn proxy_credentials(proxy_url: &url::Url) -> Option<(String, String)> {
    let user = proxy_url.username();
    let pass = proxy_url.password();
    if user.is_empty() && pass.is_none() {
        return None;
    }
    let decoded_user = percent_decode_str(user).decode_utf8_lossy().into_owned();
    let decoded_pass = pass
        .map(|p| percent_decode_str(p).decode_utf8_lossy().into_owned())
        .unwrap_or_default();
    Some((decoded_user, decoded_pass))
}

async fn http_connect_tunnel<S: AsyncRead + AsyncWrite + Unpin>(
    stream: &mut S,
    target_host: &str,
    target_port: u16,
    proxy_url: &url::Url,
) -> Result<(), String> {
    let target = format_host_port(target_host, target_port);
    let mut req = format!("CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n");
    if let Some((user, pass)) = proxy_credentials(proxy_url) {
        let encoded = STANDARD.encode(format!("{user}:{pass}").as_bytes());
        req.push_str(&format!("Proxy-Authorization: Basic {encoded}\r\n"));
    }
    req.push_str("\r\n");
    stream
        .write_all(req.as_bytes())
        .await
        .map_err(|e| format!("proxy CONNECT write failed: {e}"))?;
    stream
        .flush()
        .await
        .map_err(|e| format!("proxy CONNECT flush failed: {e}"))?;

    // Read response headers one byte at a time so we never over-read into the tunneled stream.
    const MAX_HEADER_BYTES: usize = 16 * 1024;
    let mut buf = Vec::with_capacity(256);
    let mut byte = [0u8; 1];
    while !buf.ends_with(b"\r\n\r\n") {
        if buf.len() >= MAX_HEADER_BYTES {
            return Err("proxy CONNECT response headers exceeded limit".to_string());
        }
        let n = stream
            .read(&mut byte)
            .await
            .map_err(|e| format!("proxy CONNECT read failed: {e}"))?;
        if n == 0 {
            return Err("proxy closed connection during CONNECT handshake".to_string());
        }
        buf.push(byte[0]);
    }
    let header_text = String::from_utf8_lossy(&buf);
    let status_line = header_text.lines().next().unwrap_or("").trim();
    let status_code = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(0);
    if !(200..300).contains(&status_code) {
        return Err(format!("proxy CONNECT rejected: {status_line}"));
    }
    Ok(())
}

async fn socks5_handshake(
    stream: &mut TcpStream,
    target_host: &str,
    target_port: u16,
    proxy_url: &url::Url,
    remote_dns: bool,
) -> Result<(), String> {
    let creds = proxy_credentials(proxy_url);
    let greeting: &[u8] = if creds.is_some() {
        &[0x05, 0x02, 0x00, 0x02]
    } else {
        &[0x05, 0x01, 0x00]
    };
    stream
        .write_all(greeting)
        .await
        .map_err(|e| format!("SOCKS5 greeting failed: {e}"))?;

    let mut method_resp = [0u8; 2];
    stream
        .read_exact(&mut method_resp)
        .await
        .map_err(|e| format!("SOCKS5 greeting read failed: {e}"))?;
    if method_resp[0] != 0x05 {
        return Err(format!("unexpected SOCKS version: {}", method_resp[0]));
    }
    match method_resp[1] {
        0x00 => {}
        0x02 => {
            let (user, pass) = creds.ok_or_else(|| {
                "SOCKS5 proxy requires username/password authentication".to_string()
            })?;
            if user.len() > 255 || pass.len() > 255 {
                return Err("SOCKS5 credentials exceed 255 bytes".to_string());
            }
            let mut auth = Vec::with_capacity(3 + user.len() + pass.len());
            auth.push(0x01);
            auth.push(user.len() as u8);
            auth.extend_from_slice(user.as_bytes());
            auth.push(pass.len() as u8);
            auth.extend_from_slice(pass.as_bytes());
            stream
                .write_all(&auth)
                .await
                .map_err(|e| format!("SOCKS5 auth write failed: {e}"))?;
            let mut auth_resp = [0u8; 2];
            stream
                .read_exact(&mut auth_resp)
                .await
                .map_err(|e| format!("SOCKS5 auth read failed: {e}"))?;
            if auth_resp[1] != 0x00 {
                return Err("SOCKS5 authentication failed".to_string());
            }
        }
        0xff => return Err("SOCKS5 proxy rejected authentication methods".to_string()),
        other => {
            return Err(format!(
                "SOCKS5 proxy selected unsupported auth method {other}"
            ));
        }
    }

    let bare_host = target_host.trim_start_matches('[').trim_end_matches(']');
    let mut req = vec![0x05, 0x01, 0x00];
    if let Ok(ip) = bare_host.parse::<IpAddr>() {
        push_socks5_ip(&mut req, ip);
    } else if !remote_dns
        && let Ok(mut resolved) = tokio::net::lookup_host((bare_host, target_port)).await
        && let Some(addr) = resolved.next()
    {
        push_socks5_ip(&mut req, addr.ip());
    } else {
        if bare_host.len() > 255 {
            return Err("SOCKS5 target hostname exceeds 255 bytes".to_string());
        }
        req.push(0x03);
        req.push(bare_host.len() as u8);
        req.extend_from_slice(bare_host.as_bytes());
    }
    req.extend_from_slice(&target_port.to_be_bytes());
    stream
        .write_all(&req)
        .await
        .map_err(|e| format!("SOCKS5 connect write failed: {e}"))?;

    let mut head = [0u8; 4];
    stream
        .read_exact(&mut head)
        .await
        .map_err(|e| format!("SOCKS5 connect read failed: {e}"))?;
    if head[0] != 0x05 {
        return Err(format!("unexpected SOCKS5 reply version: {}", head[0]));
    }
    if head[1] != 0x00 {
        let reason = match head[1] {
            0x01 => "general SOCKS server failure",
            0x02 => "connection not allowed by ruleset",
            0x03 => "network unreachable",
            0x04 => "host unreachable",
            0x05 => "connection refused",
            0x06 => "TTL expired",
            0x07 => "command not supported",
            0x08 => "address type not supported",
            _ => "unknown error",
        };
        return Err(format!("SOCKS5 connect rejected ({}): {reason}", head[1]));
    }
    match head[3] {
        0x01 => {
            let mut skip = [0u8; 6];
            stream
                .read_exact(&mut skip)
                .await
                .map_err(|e| format!("SOCKS5 reply read failed: {e}"))?;
        }
        0x04 => {
            let mut skip = [0u8; 18];
            stream
                .read_exact(&mut skip)
                .await
                .map_err(|e| format!("SOCKS5 reply read failed: {e}"))?;
        }
        0x03 => {
            let mut len = [0u8; 1];
            stream
                .read_exact(&mut len)
                .await
                .map_err(|e| format!("SOCKS5 reply read failed: {e}"))?;
            let mut skip = vec![0u8; usize::from(len[0]) + 2];
            stream
                .read_exact(&mut skip)
                .await
                .map_err(|e| format!("SOCKS5 reply read failed: {e}"))?;
        }
        other => return Err(format!("SOCKS5 unsupported bound address type {other}")),
    }
    Ok(())
}

fn push_socks5_ip(buf: &mut Vec<u8>, ip: IpAddr) {
    match ip {
        IpAddr::V4(v4) => {
            buf.push(0x01);
            buf.extend_from_slice(&v4.octets());
        }
        IpAddr::V6(v6) => {
            buf.push(0x04);
            buf.extend_from_slice(&v6.octets());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_overrides_match_host_and_host_port_with_precedence() {
        let overrides = ResolveOverrides::from_settings(&[
            KeyValue::new("api.example.com", "10.0.0.1"),
            KeyValue::new("api.example.com:8443", "127.0.0.1"),
            KeyValue {
                enabled: false,
                ..KeyValue::new("disabled.example.com", "10.0.0.9")
            },
            KeyValue::new("v6.example.com", "::1"),
        ]);

        assert_eq!(
            overrides.lookup("API.example.com.", Some(443)),
            Some(vec!["10.0.0.1:443".parse().unwrap()])
        );
        assert_eq!(
            overrides.lookup("api.example.com", Some(8443)),
            Some(vec!["127.0.0.1:8443".parse().unwrap()])
        );
        assert_eq!(
            overrides.lookup("v6.example.com", Some(8080)),
            Some(vec!["[::1]:8080".parse().unwrap()])
        );
        assert_eq!(overrides.lookup("disabled.example.com", Some(80)), None);
        assert_eq!(overrides.lookup("other.example.com", Some(80)), None);
    }

    #[test]
    fn resolve_proxy_for_target_respects_mode_and_no_proxy() {
        let none = ProxySettings {
            mode: ProxyMode::None,
            url: "http://127.0.0.1:8888".into(),
            no_proxy: String::new(),
        };
        assert!(
            resolve_proxy_for_target(true, "example.com", 443, &none)
                .unwrap()
                .is_none()
        );

        let manual = ProxySettings {
            mode: ProxyMode::Manual,
            url: "socks5h://127.0.0.1:1080".into(),
            no_proxy: "localhost, .internal.local".into(),
        };
        assert_eq!(
            resolve_proxy_for_target(true, "api.example.com", 443, &manual)
                .unwrap()
                .unwrap()
                .as_str(),
            "socks5h://127.0.0.1:1080"
        );
        assert!(
            resolve_proxy_for_target(false, "localhost", 8080, &manual)
                .unwrap()
                .is_none()
        );
        assert!(
            resolve_proxy_for_target(true, "svc.internal.local", 443, &manual)
                .unwrap()
                .is_none()
        );
    }
}
