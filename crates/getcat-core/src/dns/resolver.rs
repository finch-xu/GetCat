//! Unified DNS resolver supporting static resolve overrides, OS native resolution, and custom
//! multi-protocol upstream DNS servers (UDP, TCP, DoT, DoH, DoQ, DoH3) with sequential failover,
//! concurrent racing, TTL caching, and exact per-lookup telemetry.

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures::future::{BoxFuture, FutureExt, select_ok};
use hickory_resolver::TokioResolver;
use hickory_resolver::config::{
    ConnectionConfig, LookupIpStrategy, NameServerConfig, ResolveHosts, ResolverConfig,
    ResolverOpts,
};
use hickory_resolver::net::runtime::TokioRuntimeProvider;

use super::system::system_nameservers;
use super::uri::{DEFAULT_DOH_PATH, ParsedDnsServer, parse_dns_server};
use crate::http::connect::ResolveOverrides;
use crate::http::tls_config;
use crate::model::{DnsIpStrategy, DnsMode, DnsProtocol, DnsSettings, DnsStrategy};

/// Maximum entries retained in GetCat's in-memory custom DNS cache per resolver instance.
const MAX_DNS_CACHE_ENTRIES: usize = 512;
/// Minimum positive TTL for cached entries (when upstream TTL > 0).
const MIN_CACHE_TTL: Duration = Duration::from_secs(5);
/// Maximum positive TTL for cached entries.
const MAX_CACHE_TTL: Duration = Duration::from_secs(300);
/// Cache TTL for bootstrapped upstream DNS server hostnames (e.g. `dns.google` -> `8.8.8.8`).
const BOOTSTRAP_CACHE_TTL: Duration = Duration::from_secs(300);
/// Safety margin added above Hickory's query timeout for outer `tokio::time::timeout`.
const OUTER_TIMEOUT_MARGIN: Duration = Duration::from_millis(500);

/// Where a DNS resolution answer came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DnsSource {
    /// Matched a static `ResolveOverrides` rule (`host` or `host:port` -> IP).
    StaticOverride { rule: String },
    /// Resolved through the operating system's native resolver (`getaddrinfo`).
    /// `os_servers` lists the OS's configured DNS servers as reference only.
    System { os_servers: Vec<String> },
    /// Resolved through one of GetCat's configured custom upstream DNS servers.
    Custom {
        /// Normalized upstream URI (e.g. `https://dns.google/dns-query`).
        server: String,
        /// Actual upstream `IP:port` dialed (e.g. `8.8.8.8:443`).
        server_ip: Option<String>,
        protocol: DnsProtocol,
        /// Prior servers that failed before this server succeeded (in sequential/failover mode).
        failed_attempts: Vec<(String, String)>,
    },
    /// Domain resolution was delegated to a proxy server (HTTP proxy or `socks5h://`).
    ProxyRemote { proxy: String },
    /// Target host was already an IP literal; no DNS query was issued.
    DirectIp,
    /// Request routed over a Unix domain socket; no DNS query was issued.
    UnixSocket,
}

/// Telemetry recorded for a single DNS lookup and displayed in response Advanced Info.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DnsDetails {
    pub query_host: String,
    pub source: DnsSource,
    /// All resolved IP addresses returned by the lookup.
    pub resolved_ips: Vec<String>,
    /// Minimum answer TTL in seconds (available for custom DNS lookups).
    pub ttl_secs: Option<u32>,
    /// Time spent resolving (zero for cache/static/IP-literal hits).
    pub duration: Duration,
    /// Whether the answer came from GetCat's in-memory custom DNS cache.
    pub from_cache: bool,
    /// Whether this metadata was carried forward from an earlier connection (connection reuse).
    pub from_earlier_connection: bool,
}

/// Resolved socket addresses paired with detailed telemetry.
#[derive(Debug, Clone)]
pub struct DnsResolution {
    pub addrs: Vec<SocketAddr>,
    pub details: DnsDetails,
}

/// Errors returned by [`GetCatDnsResolver`].
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DnsError {
    #[error("custom DNS is enabled but no valid DNS servers are configured: {0}")]
    NoValidServers(String),
    #[error("DNS lookup failed for {host}: {reason}")]
    LookupFailed { host: String, reason: String },
}

#[derive(Debug, Clone)]
struct CacheEntry {
    ips: Vec<IpAddr>,
    server: String,
    server_ip: Option<String>,
    protocol: DnsProtocol,
    ttl_secs: Option<u32>,
    expires_at: Instant,
    last_used: Instant,
}

#[derive(Debug, Clone)]
struct BootstrapEntry {
    ip: IpAddr,
    expires_at: Instant,
}

/// Shared multi-protocol DNS resolver attached to each HTTP/H3/transport client.
pub struct GetCatDnsResolver {
    settings: DnsSettings,
    overrides: Arc<ResolveOverrides>,
    custom_ca_certs: Vec<PathBuf>,
    parsed_servers: Vec<ParsedDnsServer>,
    parse_errors: Vec<String>,
    /// Cached per-upstream Hickory resolvers keyed by `(server, dialed_ip)` so DoT/DoH/DoQ/DoH3
    /// upstream connections are reused across lookups.
    upstreams: Mutex<HashMap<(ParsedDnsServer, IpAddr), Arc<TokioResolver>>>,
    /// Cached bootstrap IP resolutions for hostname-based DNS servers.
    bootstrap_cache: Mutex<HashMap<String, BootstrapEntry>>,
    /// Unified in-memory TTL cache for custom DNS lookups.
    cache: Mutex<HashMap<String, CacheEntry>>,
}

impl std::fmt::Debug for GetCatDnsResolver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GetCatDnsResolver")
            .field("mode", &self.settings.mode)
            .field("servers", &self.parsed_servers.len())
            .field("strategy", &self.settings.strategy)
            .field("ip_strategy", &self.settings.ip_strategy)
            .finish()
    }
}

impl GetCatDnsResolver {
    pub fn new(
        settings: DnsSettings,
        overrides: Arc<ResolveOverrides>,
        custom_ca_certs: Vec<PathBuf>,
    ) -> Self {
        let mut parsed_servers = Vec::new();
        let mut parse_errors = Vec::new();
        if settings.mode == DnsMode::Custom {
            for srv in settings.servers.iter().filter(|s| s.enabled) {
                match parse_dns_server(srv) {
                    Ok(parsed) => parsed_servers.push(parsed),
                    Err(err) => parse_errors.push(format!("{}: {err}", srv.address.trim())),
                }
            }
        }
        Self {
            settings,
            overrides,
            custom_ca_certs,
            parsed_servers,
            parse_errors,
            upstreams: Mutex::default(),
            bootstrap_cache: Mutex::default(),
            cache: Mutex::default(),
        }
    }

    pub fn settings(&self) -> &DnsSettings {
        &self.settings
    }

    /// Clears the in-memory custom DNS response cache and bootstrap cache.
    pub fn clear_cache(&self) {
        self.cache.lock().unwrap_or_else(|e| e.into_inner()).clear();
        self.bootstrap_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }

    /// Resolves `host` to socket addresses (using `port_hint.unwrap_or(0)`) together with
    /// complete [`DnsDetails`] telemetry.
    pub async fn resolve_detailed(
        &self,
        host: &str,
        port_hint: Option<u16>,
        bypass_cache: bool,
    ) -> Result<DnsResolution, DnsError> {
        let clean_host = host.trim().trim_start_matches('[').trim_end_matches(']');
        let out_port = port_hint.unwrap_or(0);

        // 1. Direct IP literal — no DNS lookup needed.
        if let Ok(ip) = clean_host.parse::<IpAddr>() {
            return Ok(DnsResolution {
                addrs: vec![SocketAddr::new(ip, out_port)],
                details: DnsDetails {
                    query_host: clean_host.to_string(),
                    source: DnsSource::DirectIp,
                    resolved_ips: vec![ip.to_string()],
                    ttl_secs: None,
                    duration: Duration::ZERO,
                    from_cache: false,
                    from_earlier_connection: false,
                },
            });
        }

        // 2. Static Resolve Overrides (highest priority, equivalent to /etc/hosts / --resolve).
        if let Some((addrs, rule)) = self.overrides.lookup_with_rule(clean_host, port_hint) {
            let resolved_ips = addrs.iter().map(|a| a.ip().to_string()).collect();
            return Ok(DnsResolution {
                addrs,
                details: DnsDetails {
                    query_host: clean_host.to_string(),
                    source: DnsSource::StaticOverride { rule },
                    resolved_ips,
                    ttl_secs: None,
                    duration: Duration::ZERO,
                    from_cache: false,
                    from_earlier_connection: false,
                },
            });
        }

        // 3. System native resolver (`getaddrinfo`).
        if self.settings.mode == DnsMode::System {
            return self.resolve_system(clean_host, out_port).await;
        }

        // 4. Custom multi-protocol DNS resolver.
        self.resolve_custom(clean_host, out_port, bypass_cache)
            .await
    }

    async fn resolve_system(&self, host: &str, out_port: u16) -> Result<DnsResolution, DnsError> {
        let started = Instant::now();
        let resolved = tokio::net::lookup_host((host, out_port))
            .await
            .map_err(|e| DnsError::LookupFailed {
                host: host.to_string(),
                reason: e.to_string(),
            })?;
        let duration = started.elapsed();
        let mut addrs = Vec::new();
        let mut resolved_ips = Vec::new();
        for addr in resolved {
            let ip_str = addr.ip().to_string();
            if !resolved_ips.contains(&ip_str) {
                resolved_ips.push(ip_str);
            }
            addrs.push(addr);
        }
        if addrs.is_empty() {
            return Err(DnsError::LookupFailed {
                host: host.to_string(),
                reason: "no addresses returned".to_string(),
            });
        }
        let os_servers = system_nameservers()
            .into_iter()
            .map(|ip| ip.to_string())
            .collect();
        Ok(DnsResolution {
            addrs,
            details: DnsDetails {
                query_host: host.to_string(),
                source: DnsSource::System { os_servers },
                resolved_ips,
                ttl_secs: None,
                duration,
                from_cache: false,
                from_earlier_connection: false,
            },
        })
    }

    async fn resolve_custom(
        &self,
        host: &str,
        out_port: u16,
        bypass_cache: bool,
    ) -> Result<DnsResolution, DnsError> {
        if self.parsed_servers.is_empty() {
            let detail = if self.parse_errors.is_empty() {
                "add at least one enabled DNS server".to_string()
            } else {
                self.parse_errors.join("; ")
            };
            return Err(DnsError::NoValidServers(detail));
        }

        let cache_key = host.trim_end_matches('.').to_ascii_lowercase();
        if self.settings.cache_enabled
            && !bypass_cache
            && let Some(hit) = self.lookup_cache(&cache_key)
        {
            let addrs = hit
                .ips
                .iter()
                .map(|ip| SocketAddr::new(*ip, out_port))
                .collect();
            let resolved_ips = hit.ips.iter().map(ToString::to_string).collect();
            return Ok(DnsResolution {
                addrs,
                details: DnsDetails {
                    query_host: host.to_string(),
                    source: DnsSource::Custom {
                        server: hit.server,
                        server_ip: hit.server_ip,
                        protocol: hit.protocol,
                        failed_attempts: Vec::new(),
                    },
                    resolved_ips,
                    ttl_secs: hit.ttl_secs,
                    duration: Duration::ZERO,
                    from_cache: true,
                    from_earlier_connection: false,
                },
            });
        }

        let fqdn = ensure_fqdn(host);
        let started = Instant::now();
        let outcome = match self.settings.strategy {
            DnsStrategy::Sequential => self.query_sequential(&fqdn).await,
            DnsStrategy::Concurrent => self.query_concurrent(&fqdn).await,
        }?;
        let duration = started.elapsed();

        if self.settings.cache_enabled
            && !bypass_cache
            && let Some(ttl) = outcome.ttl_secs
            && ttl > 0
        {
            self.insert_cache(
                cache_key,
                CacheEntry {
                    ips: outcome.ips.clone(),
                    server: outcome.server.clone(),
                    server_ip: outcome.server_ip.clone(),
                    protocol: outcome.protocol,
                    ttl_secs: Some(ttl),
                    expires_at: Instant::now()
                        + Duration::from_secs(u64::from(ttl)).clamp(MIN_CACHE_TTL, MAX_CACHE_TTL),
                    last_used: Instant::now(),
                },
            );
        }

        let addrs = outcome
            .ips
            .iter()
            .map(|ip| SocketAddr::new(*ip, out_port))
            .collect();
        let resolved_ips = outcome.ips.iter().map(ToString::to_string).collect();
        Ok(DnsResolution {
            addrs,
            details: DnsDetails {
                query_host: host.to_string(),
                source: DnsSource::Custom {
                    server: outcome.server,
                    server_ip: outcome.server_ip,
                    protocol: outcome.protocol,
                    failed_attempts: outcome.failed_attempts,
                },
                resolved_ips,
                ttl_secs: outcome.ttl_secs,
                duration,
                from_cache: false,
                from_earlier_connection: false,
            },
        })
    }

    async fn query_sequential(&self, fqdn: &str) -> Result<UpstreamOutcome, DnsError> {
        let mut failed_attempts = Vec::new();
        for server in &self.parsed_servers {
            match self.query_single_server(server, fqdn).await {
                Ok(mut out) => {
                    out.failed_attempts = failed_attempts;
                    return Ok(out);
                }
                Err(err) => {
                    failed_attempts.push((server.display.clone(), err));
                }
            }
        }
        let reason = failed_attempts
            .iter()
            .map(|(srv, err)| format!("{srv}: {err}"))
            .collect::<Vec<_>>()
            .join("; ");
        Err(DnsError::LookupFailed {
            host: fqdn.trim_end_matches('.').to_string(),
            reason,
        })
    }

    async fn query_concurrent(&self, fqdn: &str) -> Result<UpstreamOutcome, DnsError> {
        if self.parsed_servers.len() == 1 {
            return self.query_sequential(fqdn).await;
        }
        let futs: Vec<BoxFuture<'_, Result<UpstreamOutcome, (String, String)>>> = self
            .parsed_servers
            .iter()
            .map(|server| {
                let display = server.display.clone();
                async move {
                    self.query_single_server(server, fqdn)
                        .await
                        .map_err(|e| (display, e))
                }
                .boxed()
            })
            .collect();

        match select_ok(futs).await {
            Ok((out, _remaining)) => Ok(out),
            Err((srv, err)) => Err(DnsError::LookupFailed {
                host: fqdn.trim_end_matches('.').to_string(),
                reason: format!(
                    "all {} DNS servers failed (last: {srv}: {err})",
                    self.parsed_servers.len()
                ),
            }),
        }
    }

    async fn query_single_server(
        &self,
        server: &ParsedDnsServer,
        fqdn: &str,
    ) -> Result<UpstreamOutcome, String> {
        let timeout = Duration::from_millis(self.settings.clamped_timeout_ms());
        let dialed_ip = self.resolve_bootstrap_ip(server, timeout).await?;
        let resolver = self.get_or_build_upstream(server, dialed_ip)?;

        let lookup = tokio::time::timeout(timeout + OUTER_TIMEOUT_MARGIN, resolver.lookup_ip(fqdn))
            .await
            .map_err(|_| format!("timed out after {}ms", timeout.as_millis()))?
            .map_err(|e| e.to_string())?;

        let mut ips = Vec::new();
        for ip in lookup.iter() {
            if !ips.contains(&ip) {
                ips.push(ip);
            }
        }
        if ips.is_empty() {
            return Err("no A/AAAA records returned".to_string());
        }

        let ttl_secs = lookup
            .as_lookup()
            .answers()
            .iter()
            .filter(|r| r.data.ip_addr().is_some())
            .map(|r| r.ttl)
            .min();

        Ok(UpstreamOutcome {
            ips,
            server: server.display.clone(),
            server_ip: Some(SocketAddr::new(dialed_ip, server.port).to_string()),
            protocol: server.protocol,
            ttl_secs,
            failed_attempts: Vec::new(),
        })
    }

    async fn resolve_bootstrap_ip(
        &self,
        server: &ParsedDnsServer,
        timeout: Duration,
    ) -> Result<IpAddr, String> {
        if let Some(ip) = server.fixed_ip() {
            return Ok(ip);
        }
        let now = Instant::now();
        {
            let cache = self
                .bootstrap_cache
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if let Some(entry) = cache.get(&server.host)
                && entry.expires_at > now
            {
                return Ok(entry.ip);
            }
        }
        // Always bootstrap upstream DNS server hostnames via OS native resolver to prevent recursion.
        let addrs = tokio::time::timeout(
            timeout,
            tokio::net::lookup_host((server.host.as_str(), server.port)),
        )
        .await
        .map_err(|_| format!("bootstrap lookup timed out for {}", server.host))?
        .map_err(|e| format!("bootstrap lookup failed for {}: {e}", server.host))?;

        let chosen = addrs
            .min_by_key(|a| a.is_ipv6())
            .map(|a| a.ip())
            .ok_or_else(|| format!("bootstrap lookup returned no IP for {}", server.host))?;

        {
            let mut cache = self
                .bootstrap_cache
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            cache.insert(
                server.host.clone(),
                BootstrapEntry {
                    ip: chosen,
                    expires_at: Instant::now() + BOOTSTRAP_CACHE_TTL,
                },
            );
        }
        Ok(chosen)
    }

    fn get_or_build_upstream(
        &self,
        server: &ParsedDnsServer,
        dialed_ip: IpAddr,
    ) -> Result<Arc<TokioResolver>, String> {
        let key = (server.clone(), dialed_ip);
        {
            let map = self.upstreams.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(existing) = map.get(&key) {
                return Ok(Arc::clone(existing));
            }
        }

        let built = Arc::new(build_hickory_resolver(
            server,
            dialed_ip,
            &self.settings,
            &self.custom_ca_certs,
        )?);

        let mut map = self.upstreams.lock().unwrap_or_else(|e| e.into_inner());
        Ok(Arc::clone(map.entry(key).or_insert(built)))
    }

    fn lookup_cache(&self, key: &str) -> Option<CacheEntry> {
        let now = Instant::now();
        let mut map = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        if map.get(key).is_some_and(|e| e.expires_at <= now) {
            map.remove(key);
            return None;
        }
        let entry = map.get_mut(key)?;
        entry.last_used = now;
        Some(entry.clone())
    }

    fn insert_cache(&self, key: String, entry: CacheEntry) {
        let now = Instant::now();
        let mut map = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        map.retain(|_, v| v.expires_at > now);
        if !map.contains_key(&key)
            && map.len() >= MAX_DNS_CACHE_ENTRIES
            && let Some(lru_key) = map
                .iter()
                .min_by_key(|(_, v)| v.last_used)
                .map(|(k, _)| k.clone())
        {
            map.remove(&lru_key);
        }
        map.insert(key, entry);
    }
}

struct UpstreamOutcome {
    ips: Vec<IpAddr>,
    server: String,
    server_ip: Option<String>,
    protocol: DnsProtocol,
    ttl_secs: Option<u32>,
    failed_attempts: Vec<(String, String)>,
}

fn ensure_fqdn(host: &str) -> String {
    let trimmed = host.trim();
    if trimmed.ends_with('.') {
        trimmed.to_string()
    } else {
        format!("{trimmed}.")
    }
}

fn map_ip_strategy(strategy: DnsIpStrategy) -> LookupIpStrategy {
    match strategy {
        DnsIpStrategy::DualStack => LookupIpStrategy::Ipv4AndIpv6,
        DnsIpStrategy::Ipv4Only => LookupIpStrategy::Ipv4Only,
        DnsIpStrategy::Ipv6Only => LookupIpStrategy::Ipv6Only,
        DnsIpStrategy::Ipv4First => LookupIpStrategy::Ipv4thenIpv6,
        DnsIpStrategy::Ipv6First => LookupIpStrategy::Ipv6thenIpv4,
    }
}

fn build_hickory_resolver(
    server: &ParsedDnsServer,
    dialed_ip: IpAddr,
    settings: &DnsSettings,
    custom_ca_certs: &[PathBuf],
) -> Result<TokioResolver, String> {
    let server_name: Arc<str> = Arc::from(server.tls_server_name());
    let connections = match server.protocol {
        DnsProtocol::Udp => {
            let mut udp = ConnectionConfig::udp();
            udp.port = server.port;
            let mut tcp = ConnectionConfig::tcp();
            tcp.port = server.port;
            vec![udp, tcp]
        }
        DnsProtocol::Tcp => {
            let mut tcp = ConnectionConfig::tcp();
            tcp.port = server.port;
            vec![tcp]
        }
        DnsProtocol::Dot => {
            let mut tls = ConnectionConfig::tls(server_name);
            tls.port = server.port;
            vec![tls]
        }
        DnsProtocol::Doh => {
            let path: Arc<str> = Arc::from(server.path.as_deref().unwrap_or(DEFAULT_DOH_PATH));
            let mut https = ConnectionConfig::https(server_name, Some(path));
            https.port = server.port;
            vec![https]
        }
        DnsProtocol::Doq => {
            let mut quic = ConnectionConfig::quic(server_name);
            quic.port = server.port;
            vec![quic]
        }
        DnsProtocol::Doh3 => {
            let path: Arc<str> = Arc::from(server.path.as_deref().unwrap_or(DEFAULT_DOH_PATH));
            let mut h3 = ConnectionConfig::h3(server_name, Some(path));
            h3.port = server.port;
            vec![h3]
        }
    };

    let ns = NameServerConfig::new(dialed_ip, true, connections);
    let config = ResolverConfig::from_name_servers(vec![ns]);

    let mut opts = ResolverOpts::default();
    opts.timeout = Duration::from_millis(settings.clamped_timeout_ms());
    opts.attempts = 1;
    opts.cache_size = 0;
    opts.use_hosts_file = ResolveHosts::Never;
    opts.ip_strategy = map_ip_strategy(settings.ip_strategy);
    opts.try_tcp_on_error = server.protocol == DnsProtocol::Udp;
    // Avoid Windows Firewall prompts triggered by custom random UDP port selection.
    opts.os_port_selection = true;

    let mut builder = TokioResolver::builder_with_config(config, TokioRuntimeProvider::default())
        .with_options(opts);

    if server.protocol.is_encrypted() {
        // Non-traced rustls config with empty ALPN so Hickory injects the protocol-specific ALPN
        // (`h2`, `doq`, `h3`) while keeping DNS TLS handshakes out of HTTP's `ConnTrace`.
        let tls_cfg = tls_config::plain_rustls_config_with(true, &[], custom_ca_certs, None)?;
        builder = builder.with_tls_config((*tls_cfg).clone());
    }

    builder
        .build()
        .map_err(|e| format!("failed to build DNS resolver for {}: {e}", server.display))
}

/// One-shot diagnostic helper used by the Settings UI "Test DNS" button.
pub async fn test_query(
    settings: &DnsSettings,
    domain: &str,
    custom_ca_certs: &[PathBuf],
) -> Result<DnsDetails, String> {
    let host = domain.trim();
    if host.is_empty() {
        return Err("test domain is empty".to_string());
    }
    let resolver = GetCatDnsResolver::new(
        settings.clone(),
        Arc::new(ResolveOverrides::default()),
        custom_ca_certs.to_vec(),
    );
    resolver
        .resolve_detailed(host, Some(443), true)
        .await
        .map(|r| r.details)
        .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{DnsServer, KeyValue};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, UdpSocket};

    fn build_a_response(query: &[u8], ip: [u8; 4], ttl: u32) -> Vec<u8> {
        let mut resp = Vec::new();
        resp.extend_from_slice(&query[0..2]); // tx_id
        resp.extend_from_slice(&0x8180u16.to_be_bytes()); // standard response, no error
        resp.extend_from_slice(&1u16.to_be_bytes()); // qdcount
        resp.extend_from_slice(&1u16.to_be_bytes()); // ancount
        resp.extend_from_slice(&0u16.to_be_bytes());
        resp.extend_from_slice(&0u16.to_be_bytes());
        // Copy only the question section (strip any EDNS OPT additional record from query).
        let mut pos = 12;
        while pos < query.len() && query[pos] != 0 {
            pos += 1 + usize::from(query[pos]);
        }
        let q_end = (pos + 5).min(query.len());
        resp.extend_from_slice(&query[12..q_end]);
        // Answer: pointer to name at offset 12, type A (1), class IN (1), TTL, RDLENGTH=4, IP
        resp.extend_from_slice(&[0xc0, 12]);
        resp.extend_from_slice(&1u16.to_be_bytes());
        resp.extend_from_slice(&1u16.to_be_bytes());
        resp.extend_from_slice(&ttl.to_be_bytes());
        resp.extend_from_slice(&4u16.to_be_bytes());
        resp.extend_from_slice(&ip);
        resp
    }

    async fn spawn_mock_udp_dns(ip: [u8; 4], ttl: u32, delay: Duration) -> SocketAddr {
        let sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let addr = sock.local_addr().unwrap();
        tokio::spawn(async move {
            let mut buf = [0u8; 1024];
            loop {
                let Ok((n, peer)) = sock.recv_from(&mut buf).await else {
                    break;
                };
                if !delay.is_zero() {
                    tokio::time::sleep(delay).await;
                }
                let resp = build_a_response(&buf[..n], ip, ttl);
                let _ = sock.send_to(&resp, peer).await;
            }
        });
        addr
    }

    async fn spawn_mock_tcp_dns(ip: [u8; 4], ttl: u32) -> SocketAddr {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                tokio::spawn(async move {
                    let mut len_buf = [0u8; 2];
                    while stream.read_exact(&mut len_buf).await.is_ok() {
                        let len = u16::from_be_bytes(len_buf) as usize;
                        let mut query = vec![0u8; len];
                        if stream.read_exact(&mut query).await.is_err() {
                            break;
                        }
                        let resp = build_a_response(&query, ip, ttl);
                        let resp_len = (resp.len() as u16).to_be_bytes();
                        if stream.write_all(&resp_len).await.is_err()
                            || stream.write_all(&resp).await.is_err()
                        {
                            break;
                        }
                    }
                });
            }
        });
        addr
    }

    #[tokio::test]
    async fn resolves_via_custom_udp_server_and_caches_with_ttl() {
        let dns_addr = spawn_mock_udp_dns([198, 51, 100, 42], 120, Duration::ZERO).await;
        let settings = DnsSettings {
            mode: DnsMode::Custom,
            servers: vec![DnsServer::new(format!("udp://{dns_addr}"))],
            strategy: DnsStrategy::Sequential,
            ip_strategy: DnsIpStrategy::Ipv4Only,
            timeout_ms: 2000,
            cache_enabled: true,
        };
        let resolver =
            GetCatDnsResolver::new(settings, Arc::new(ResolveOverrides::default()), vec![]);

        let first = resolver
            .resolve_detailed("api.custom.test", Some(443), false)
            .await
            .unwrap();
        assert_eq!(first.addrs, vec!["198.51.100.42:443".parse().unwrap()]);
        assert!(!first.details.from_cache);
        assert_eq!(first.details.ttl_secs, Some(120));
        assert!(matches!(
            first.details.source,
            DnsSource::Custom {
                protocol: DnsProtocol::Udp,
                ..
            }
        ));

        let second = resolver
            .resolve_detailed("api.custom.test", Some(443), false)
            .await
            .unwrap();
        assert!(second.details.from_cache);
        assert_eq!(second.addrs, vec!["198.51.100.42:443".parse().unwrap()]);

        // Bypass cache hits the wire again.
        let fresh = resolver
            .resolve_detailed("api.custom.test", Some(443), true)
            .await
            .unwrap();
        assert!(!fresh.details.from_cache);
    }

    #[tokio::test]
    async fn sequential_strategy_falls_back_and_records_failed_attempts() {
        // Bind a UDP socket that drops all packets to force timeout on server #1.
        let blackhole = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let blackhole_addr = blackhole.local_addr().unwrap();
        let backup_addr = spawn_mock_tcp_dns([203, 0, 113, 7], 60).await;

        let settings = DnsSettings {
            mode: DnsMode::Custom,
            servers: vec![
                DnsServer::new(format!("udp://{blackhole_addr}")),
                DnsServer::new(format!("tcp://{backup_addr}")),
            ],
            strategy: DnsStrategy::Sequential,
            ip_strategy: DnsIpStrategy::Ipv4Only,
            timeout_ms: 500,
            cache_enabled: false,
        };
        let resolver =
            GetCatDnsResolver::new(settings, Arc::new(ResolveOverrides::default()), vec![]);

        let res = resolver
            .resolve_detailed("failover.test", Some(80), false)
            .await
            .unwrap();
        assert_eq!(res.addrs, vec!["203.0.113.7:80".parse().unwrap()]);
        match res.details.source {
            DnsSource::Custom {
                protocol,
                failed_attempts,
                ..
            } => {
                assert_eq!(protocol, DnsProtocol::Tcp);
                assert_eq!(failed_attempts.len(), 1);
                assert!(failed_attempts[0].0.contains(&blackhole_addr.to_string()));
            }
            other => panic!("expected Custom source, got {other:?}"),
        }
        drop(blackhole);
    }

    #[tokio::test]
    async fn concurrent_strategy_picks_fastest_responder() {
        let slow_addr = spawn_mock_udp_dns([198, 51, 100, 1], 60, Duration::from_millis(400)).await;
        let fast_addr = spawn_mock_udp_dns([198, 51, 100, 2], 60, Duration::ZERO).await;

        let settings = DnsSettings {
            mode: DnsMode::Custom,
            servers: vec![
                DnsServer::new(format!("udp://{slow_addr}")),
                DnsServer::new(format!("udp://{fast_addr}")),
            ],
            strategy: DnsStrategy::Concurrent,
            ip_strategy: DnsIpStrategy::Ipv4Only,
            timeout_ms: 2000,
            cache_enabled: false,
        };
        let resolver =
            GetCatDnsResolver::new(settings, Arc::new(ResolveOverrides::default()), vec![]);

        let res = resolver
            .resolve_detailed("race.test", Some(443), false)
            .await
            .unwrap();
        assert_eq!(res.addrs, vec!["198.51.100.2:443".parse().unwrap()]);
        match res.details.source {
            DnsSource::Custom { server, .. } => {
                assert!(server.contains(&fast_addr.to_string()), "{server}");
            }
            other => panic!("expected Custom source, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn static_override_and_ip_literal_take_precedence_over_custom_dns() {
        let overrides = Arc::new(ResolveOverrides::from_settings(&[KeyValue::new(
            "pin.test:8443",
            "10.0.0.9",
        )]));
        let settings = DnsSettings {
            mode: DnsMode::Custom,
            // Even with zero servers, static override and IP literal resolve cleanly.
            servers: Vec::new(),
            ..DnsSettings::default()
        };
        let resolver = GetCatDnsResolver::new(settings, overrides, vec![]);

        let pinned = resolver
            .resolve_detailed("pin.test", Some(8443), false)
            .await
            .unwrap();
        assert_eq!(pinned.addrs, vec!["10.0.0.9:8443".parse().unwrap()]);
        assert!(matches!(
            pinned.details.source,
            DnsSource::StaticOverride { .. }
        ));

        let literal = resolver
            .resolve_detailed("127.0.0.1", Some(8080), false)
            .await
            .unwrap();
        assert_eq!(literal.addrs, vec!["127.0.0.1:8080".parse().unwrap()]);
        assert_eq!(literal.details.source, DnsSource::DirectIp);

        let err = resolver
            .resolve_detailed("missing.test", Some(443), false)
            .await
            .unwrap_err();
        assert!(matches!(err, DnsError::NoValidServers(_)));
    }
}
