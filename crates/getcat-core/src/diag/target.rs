//! Target normalization, IP classification, and local egress probing.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket};

use url::Url;

use crate::http::goes_direct;
use crate::model::{ProxyMode, ProxySettings};

use super::DiagError;

/// Parsed diagnostic target normalized from a bare IP, domain, host:port, or full URL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiagTarget {
    /// Original trimmed user input.
    pub raw: String,
    /// Unbracketed hostname or IP literal.
    pub host: String,
    /// Present when the input itself is an IPv4 or IPv6 literal.
    pub ip_literal: Option<IpAddr>,
    /// Target port used for TCP/TLS probes (defaults to 443, or 80 for explicit http/ws URLs).
    pub port: u16,
    /// Whether TLS/HTTP3 handshakes make sense against this target port.
    pub tls_candidate: bool,
    /// Synthesized URL used to evaluate GetCat / system proxy matching rules.
    pub url_for_proxy: Url,
}

/// Semantic classification for a resolved IP address or traceroute hop.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IpClassTag {
    Loopback,
    /// RFC 2544 benchmarking range (`198.18.0.0/15`), widely used by Clash/Surge TUN Fake-IP.
    FakeIp,
    /// RFC 6598 CGNAT (`100.64.0.0/10`, also Tailscale/WireGuard VPNs) or IPv6 ULA (`fc00::/7`).
    CarrierNatOrTun,
    PrivateLan,
    LinkLocal,
    Public,
}

/// Local network egress and proxy routing metadata.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct EgressInfo {
    /// True when the configured HTTP proxy (system or manual) intercepts this target URL.
    pub proxy_active: bool,
    /// Human-readable proxy mode/address summary when a proxy is active.
    pub proxy_summary: Option<String>,
    /// Kernel-selected local source IPv4 address for reaching the target (zero packets sent).
    pub local_ipv4: Option<Ipv4Addr>,
    /// Kernel-selected local source IPv6 address for reaching the target (zero packets sent).
    pub local_ipv6: Option<Ipv6Addr>,
    /// Classification of the primary resolved target IP.
    pub target_ip_tag: Option<IpClassTag>,
}

/// Parse an IP literal, bare domain, `host:port`, or full URL into a [`DiagTarget`].
pub fn parse_target(raw: &str) -> Result<DiagTarget, DiagError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(DiagError::EmptyTarget);
    }

    if let Some((scheme_raw, _)) = trimmed.split_once("://") {
        let parsed =
            Url::parse(trimmed).map_err(|e| DiagError::InvalidTarget(format!("{trimmed}: {e}")))?;
        let host_raw = parsed
            .host_str()
            .ok_or_else(|| DiagError::InvalidTarget(trimmed.to_string()))?;
        let host = strip_brackets(host_raw).to_string();
        if host.is_empty() {
            return Err(DiagError::InvalidTarget(trimmed.to_string()));
        }
        let scheme = scheme_raw.to_ascii_lowercase();
        let default_port = match scheme.as_str() {
            "http" | "ws" => 80,
            _ => 443,
        };
        let port = parsed.port().unwrap_or(default_port);
        let tls_candidate = matches!(scheme.as_str(), "https" | "wss") || port == 443;
        let ip_literal = host.parse::<IpAddr>().ok();
        let url_for_proxy = build_proxy_url(&host, port, tls_candidate)?;
        return Ok(DiagTarget {
            raw: trimmed.to_string(),
            host,
            ip_literal,
            port,
            tls_candidate,
            url_for_proxy,
        });
    }

    // Bare IPv6 literal without brackets (e.g. `2606:4700::1111` or `::1`).
    if let Ok(ip) = trimmed.parse::<IpAddr>() {
        let host = ip.to_string();
        let port = 443;
        let url_for_proxy = build_proxy_url(&host, port, true)?;
        return Ok(DiagTarget {
            raw: trimmed.to_string(),
            host,
            ip_literal: Some(ip),
            port,
            tls_candidate: true,
            url_for_proxy,
        });
    }

    // Strip any path/query/fragment if the user pasted `example.com/v1/users` without a scheme.
    let authority = trimmed
        .split(['/', '?', '#'])
        .next()
        .unwrap_or(trimmed)
        .trim();
    if authority.is_empty() {
        return Err(DiagError::InvalidTarget(trimmed.to_string()));
    }

    let (host, port) = split_host_port(authority)?;
    if host.is_empty() || host.chars().any(char::is_whitespace) {
        return Err(DiagError::InvalidTarget(trimmed.to_string()));
    }
    let ip_literal = host.parse::<IpAddr>().ok();
    let tls_candidate = port != 80;
    let url_for_proxy = build_proxy_url(&host, port, tls_candidate)?;
    Ok(DiagTarget {
        raw: trimmed.to_string(),
        host,
        ip_literal,
        port,
        tls_candidate,
        url_for_proxy,
    })
}

fn strip_brackets(host: &str) -> &str {
    host.strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(host)
}

fn split_host_port(authority: &str) -> Result<(String, u16), DiagError> {
    if let Some(rest) = authority.strip_prefix('[') {
        let (addr, tail) = rest
            .split_once(']')
            .ok_or_else(|| DiagError::InvalidTarget(authority.to_string()))?;
        let port = if let Some(port_str) = tail.strip_prefix(':') {
            port_str
                .parse::<u16>()
                .map_err(|_| DiagError::InvalidTarget(authority.to_string()))?
        } else if tail.is_empty() {
            443
        } else {
            return Err(DiagError::InvalidTarget(authority.to_string()));
        };
        return Ok((addr.to_string(), port));
    }

    if let Some((host, port_str)) = authority.rsplit_once(':')
        && !host.contains(':')
    {
        let port = port_str
            .parse::<u16>()
            .map_err(|_| DiagError::InvalidTarget(authority.to_string()))?;
        return Ok((host.to_string(), port));
    }

    Ok((authority.to_string(), 443))
}

fn build_proxy_url(host: &str, port: u16, tls: bool) -> Result<Url, DiagError> {
    let scheme = if tls { "https" } else { "http" };
    let host_fmt = if host.contains(':') {
        format!("[{host}]")
    } else {
        host.to_string()
    };
    Url::parse(&format!("{scheme}://{host_fmt}:{port}/"))
        .map_err(|e| DiagError::InvalidTarget(format!("{host}: {e}")))
}

/// Classify an IP address into loopback, Fake-IP, CGNAT/TUN, private LAN, link-local, or public.
pub fn classify_ip(ip: IpAddr) -> IpClassTag {
    if ip.is_loopback() {
        return IpClassTag::Loopback;
    }
    match ip {
        IpAddr::V4(v4) => {
            let [a, b, ..] = v4.octets();
            if a == 198 && (b == 18 || b == 19) {
                IpClassTag::FakeIp
            } else if a == 100 && (b & 0xc0) == 64 {
                IpClassTag::CarrierNatOrTun
            } else if v4.is_private() {
                IpClassTag::PrivateLan
            } else if v4.is_link_local() {
                IpClassTag::LinkLocal
            } else {
                IpClassTag::Public
            }
        }
        IpAddr::V6(v6) => {
            let seg0 = v6.segments()[0];
            if (seg0 & 0xfe00) == 0xfc00 {
                IpClassTag::CarrierNatOrTun
            } else if (seg0 & 0xffc0) == 0xfe80 {
                IpClassTag::LinkLocal
            } else {
                IpClassTag::Public
            }
        }
    }
}

/// Probe the kernel routing table for outbound source IPs and evaluate HTTP proxy interception.
///
/// Connecting an unbound UDP socket does not emit any network packets; the OS simply selects the
/// egress interface and source address according to the local routing table.
pub fn probe_egress(
    v4_dest: Option<Ipv4Addr>,
    v6_dest: Option<Ipv6Addr>,
    port: u16,
    url_for_proxy: &Url,
    proxy: &ProxySettings,
    primary_ip: Option<IpAddr>,
) -> EgressInfo {
    let proxy_active = !goes_direct(url_for_proxy, proxy);
    let proxy_summary = if proxy_active {
        match proxy.mode {
            ProxyMode::System => Some("System proxy".to_string()),
            ProxyMode::Manual => {
                let u = proxy.url.trim();
                Some(if u.is_empty() {
                    "Manual proxy".to_string()
                } else {
                    u.to_string()
                })
            }
            ProxyMode::None => None,
        }
    } else {
        None
    };

    let probe_port = port.max(1);
    let local_ipv4 = v4_dest.and_then(|dest| {
        let sock = UdpSocket::bind(SocketAddr::from((Ipv4Addr::UNSPECIFIED, 0))).ok()?;
        sock.connect(SocketAddr::from((dest, probe_port))).ok()?;
        match sock.local_addr().ok()?.ip() {
            IpAddr::V4(ip) => Some(ip),
            IpAddr::V6(_) => None,
        }
    });
    let local_ipv6 = v6_dest.and_then(|dest| {
        let sock = UdpSocket::bind(SocketAddr::from((Ipv6Addr::UNSPECIFIED, 0))).ok()?;
        sock.connect(SocketAddr::from((dest, probe_port))).ok()?;
        match sock.local_addr().ok()?.ip() {
            IpAddr::V6(ip) => Some(ip),
            IpAddr::V4(_) => None,
        }
    });

    EgressInfo {
        proxy_active,
        proxy_summary,
        local_ipv4,
        local_ipv6,
        target_ip_tag: primary_ip.map(classify_ip),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_urls_domains_and_ip_literals() {
        let https = parse_target("https://api.example.com/v1/posts?a=1").unwrap();
        assert_eq!(https.host, "api.example.com");
        assert_eq!(https.port, 443);
        assert!(https.tls_candidate);
        assert!(https.ip_literal.is_none());

        let http = parse_target("http://api.example.com/health").unwrap();
        assert_eq!(http.host, "api.example.com");
        assert_eq!(http.port, 80);
        assert!(!http.tls_candidate);

        let custom = parse_target("https://api.example.com:8443/v2").unwrap();
        assert_eq!(custom.port, 8443);
        assert!(custom.tls_candidate);

        let bare_v4 = parse_target("1.1.1.1").unwrap();
        assert_eq!(
            bare_v4.ip_literal,
            Some(IpAddr::V4(Ipv4Addr::new(1, 1, 1, 1)))
        );
        assert_eq!(bare_v4.port, 443);

        let bare_v6 = parse_target("2606:4700:4700::1111").unwrap();
        assert_eq!(bare_v6.host, "2606:4700:4700::1111");
        assert!(bare_v6.ip_literal.is_some());

        let bracket_v6 = parse_target("[::1]:8443").unwrap();
        assert_eq!(bracket_v6.host, "::1");
        assert_eq!(bracket_v6.port, 8443);
        assert_eq!(bracket_v6.ip_literal, Some(IpAddr::V6(Ipv6Addr::LOCALHOST)));

        let bare_domain = parse_target("api.github.com/users").unwrap();
        assert_eq!(bare_domain.host, "api.github.com");
        assert_eq!(bare_domain.port, 443);

        assert!(parse_target("   ").is_err());
    }

    #[test]
    fn classifies_special_ip_ranges() {
        assert_eq!(
            classify_ip(IpAddr::V4(Ipv4Addr::LOCALHOST)),
            IpClassTag::Loopback
        );
        assert_eq!(
            classify_ip(IpAddr::V6(Ipv6Addr::LOCALHOST)),
            IpClassTag::Loopback
        );
        assert_eq!(
            classify_ip(IpAddr::V4(Ipv4Addr::new(198, 18, 0, 42))),
            IpClassTag::FakeIp
        );
        assert_eq!(
            classify_ip(IpAddr::V4(Ipv4Addr::new(198, 19, 255, 1))),
            IpClassTag::FakeIp
        );
        assert_eq!(
            classify_ip(IpAddr::V4(Ipv4Addr::new(100, 64, 1, 2))),
            IpClassTag::CarrierNatOrTun
        );
        assert_eq!(
            classify_ip(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 1))),
            IpClassTag::PrivateLan
        );
        assert_eq!(
            classify_ip(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1))),
            IpClassTag::PrivateLan
        );
        assert_eq!(
            classify_ip(IpAddr::V4(Ipv4Addr::new(169, 254, 1, 1))),
            IpClassTag::LinkLocal
        );
        assert_eq!(
            classify_ip(IpAddr::V4(Ipv4Addr::new(1, 1, 1, 1))),
            IpClassTag::Public
        );
    }

    #[test]
    fn probes_loopback_egress_without_sending_packets() {
        let target = parse_target("https://127.0.0.1:443/").unwrap();
        let proxy = ProxySettings {
            mode: ProxyMode::None,
            ..Default::default()
        };
        let info = probe_egress(
            Some(Ipv4Addr::LOCALHOST),
            None,
            443,
            &target.url_for_proxy,
            &proxy,
            Some(IpAddr::V4(Ipv4Addr::LOCALHOST)),
        );
        assert!(!info.proxy_active);
        assert_eq!(info.local_ipv4, Some(Ipv4Addr::LOCALHOST));
        assert_eq!(info.target_ip_tag, Some(IpClassTag::Loopback));
    }
}
