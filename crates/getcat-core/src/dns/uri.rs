//! Parser and validator for multi-protocol DNS server URIs and curated public DNS presets.

use std::net::{IpAddr, SocketAddr};

use crate::model::{DnsProtocol, DnsServer};

/// Default HTTP path for DoH and DoH3 endpoints (RFC 8484).
pub const DEFAULT_DOH_PATH: &str = "/dns-query";

/// Curated public DNS preset offered in Settings and per-request DNS editors.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DnsPreset {
    pub id: &'static str,
    pub label: &'static str,
    pub protocol: DnsProtocol,
    pub address: &'static str,
    pub bootstrap_ip: &'static str,
}

/// Well-known public DNS servers covering UDP, TCP, DoT, DoH, DoQ, and DoH3.
pub const DNS_PRESETS: &[DnsPreset] = &[
    DnsPreset {
        id: "cloudflare_doh",
        label: "Cloudflare DoH",
        protocol: DnsProtocol::Doh,
        address: "https://cloudflare-dns.com/dns-query",
        bootstrap_ip: "1.1.1.1",
    },
    DnsPreset {
        id: "cloudflare_doh3",
        label: "Cloudflare DoH3",
        protocol: DnsProtocol::Doh3,
        address: "h3://cloudflare-dns.com/dns-query",
        bootstrap_ip: "1.1.1.1",
    },
    DnsPreset {
        id: "cloudflare_dot",
        label: "Cloudflare DoT",
        protocol: DnsProtocol::Dot,
        address: "tls://one.one.one.one",
        bootstrap_ip: "1.1.1.1",
    },
    DnsPreset {
        id: "cloudflare_udp",
        label: "Cloudflare UDP",
        protocol: DnsProtocol::Udp,
        address: "1.1.1.1",
        bootstrap_ip: "",
    },
    DnsPreset {
        id: "google_doh",
        label: "Google DoH",
        protocol: DnsProtocol::Doh,
        address: "https://dns.google/dns-query",
        bootstrap_ip: "8.8.8.8",
    },
    DnsPreset {
        id: "google_doh3",
        label: "Google DoH3",
        protocol: DnsProtocol::Doh3,
        address: "h3://dns.google/dns-query",
        bootstrap_ip: "8.8.8.8",
    },
    DnsPreset {
        id: "google_dot",
        label: "Google DoT",
        protocol: DnsProtocol::Dot,
        address: "tls://dns.google",
        bootstrap_ip: "8.8.8.8",
    },
    DnsPreset {
        id: "google_udp",
        label: "Google UDP",
        protocol: DnsProtocol::Udp,
        address: "8.8.8.8",
        bootstrap_ip: "",
    },
    DnsPreset {
        id: "quad9_doh",
        label: "Quad9 DoH",
        protocol: DnsProtocol::Doh,
        address: "https://dns.quad9.net/dns-query",
        bootstrap_ip: "9.9.9.9",
    },
    DnsPreset {
        id: "adguard_doq",
        label: "AdGuard DoQ",
        protocol: DnsProtocol::Doq,
        address: "quic://dns.adguard-dns.com",
        bootstrap_ip: "94.140.14.14",
    },
    DnsPreset {
        id: "alidns_doh",
        label: "AliDNS DoH",
        protocol: DnsProtocol::Doh,
        address: "https://dns.alidns.com/dns-query",
        bootstrap_ip: "223.5.5.5",
    },
    DnsPreset {
        id: "alidns_doq",
        label: "AliDNS DoQ",
        protocol: DnsProtocol::Doq,
        address: "quic://dns.alidns.com",
        bootstrap_ip: "223.5.5.5",
    },
    DnsPreset {
        id: "dnspod_doh",
        label: "DNSPod DoH",
        protocol: DnsProtocol::Doh,
        address: "https://doh.pub/dns-query",
        bootstrap_ip: "1.12.12.12",
    },
];

/// Errors produced when parsing a configured [`DnsServer`].
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DnsUriError {
    #[error("DNS server address is empty")]
    Empty,
    #[error("unsupported DNS scheme: {0}")]
    UnsupportedScheme(String),
    #[error("invalid DNS server address: {0}")]
    InvalidAddress(String),
    #[error("invalid DNS port: {0}")]
    InvalidPort(String),
    #[error("invalid bootstrap IP: {0}")]
    InvalidBootstrapIp(String),
}

/// Canonical, validated representation of a configured upstream DNS server.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ParsedDnsServer {
    pub protocol: DnsProtocol,
    /// Hostname or IP literal extracted from the URI (without IPv6 brackets).
    pub host: String,
    /// Direct IP if `host` is an IP literal; otherwise `None` (resolved via bootstrap or OS DNS).
    pub host_ip: Option<IpAddr>,
    /// Optional explicit bootstrap IP overriding hostname lookup for dialing.
    pub bootstrap_ip: Option<IpAddr>,
    pub port: u16,
    /// HTTP query path for DoH / DoH3 (always starts with `/`).
    pub path: Option<String>,
    /// Normalized display URI (e.g. `https://dns.google/dns-query`, `udp://1.1.1.1:53`).
    pub display: String,
}

impl ParsedDnsServer {
    /// Returns the immediate IP to dial if already known (explicit `bootstrap_ip` takes priority
    /// over an IP literal in `host`).
    pub fn fixed_ip(&self) -> Option<IpAddr> {
        self.bootstrap_ip.or(self.host_ip)
    }

    /// TLS SNI / certificate validation server name for encrypted protocols.
    pub fn tls_server_name(&self) -> &str {
        &self.host
    }
}

/// Parses and validates a [`DnsServer`] entry.
///
/// Supported forms:
/// - Bare IP or `ip:port` / `[ipv6]:port` → UDP (default port 53)
/// - `udp://host_or_ip[:port]` → UDP (default port 53)
/// - `tcp://host_or_ip[:port]` → TCP (default port 53)
/// - `tls://host_or_ip[:port]` or `dot://...` → DoT (default port 853)
/// - `https://host_or_ip[:port][/path]` or `doh://...` → DoH (default port 443, default `/dns-query`)
/// - `quic://host_or_ip[:port]` or `doq://...` → DoQ (default port 853)
/// - `h3://host_or_ip[:port][/path]` or `doh3://...` → DoH3 (default port 443, default `/dns-query`)
pub fn parse_dns_server(server: &DnsServer) -> Result<ParsedDnsServer, DnsUriError> {
    let raw = server.address.trim();
    if raw.is_empty() {
        return Err(DnsUriError::Empty);
    }

    let bootstrap_ip = parse_optional_bootstrap(&server.bootstrap_ip)?;

    let (protocol, rest) = if let Some((scheme, tail)) = raw.split_once("://") {
        let proto = match scheme.to_ascii_lowercase().as_str() {
            "udp" => DnsProtocol::Udp,
            "tcp" => DnsProtocol::Tcp,
            "tls" | "dot" => DnsProtocol::Dot,
            "https" | "doh" => DnsProtocol::Doh,
            "quic" | "doq" => DnsProtocol::Doq,
            "h3" | "doh3" => DnsProtocol::Doh3,
            other => return Err(DnsUriError::UnsupportedScheme(other.to_string())),
        };
        (proto, tail.trim())
    } else {
        (DnsProtocol::Udp, raw)
    };

    if rest.is_empty() {
        return Err(DnsUriError::InvalidAddress(raw.to_string()));
    }

    let (authority, raw_path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], Some(&rest[idx..])),
        None => (rest, None),
    };

    // Reject path segments on non-HTTP transports except an empty trailing slash.
    let path = match protocol {
        DnsProtocol::Doh | DnsProtocol::Doh3 => {
            let p = match raw_path {
                None | Some("/") | Some("") => DEFAULT_DOH_PATH.to_string(),
                Some(p) => p.to_string(),
            };
            Some(p)
        }
        _ => {
            if let Some(p) = raw_path
                && p != "/"
            {
                return Err(DnsUriError::InvalidAddress(raw.to_string()));
            }
            None
        }
    };

    let (host, port_opt) = parse_authority(authority, raw)?;
    let port = port_opt.unwrap_or_else(|| protocol.default_port());
    if port == 0 {
        return Err(DnsUriError::InvalidPort("0".to_string()));
    }

    let host_ip = host.parse::<IpAddr>().ok();
    if host_ip.is_none() && !is_valid_hostname(&host) {
        return Err(DnsUriError::InvalidAddress(raw.to_string()));
    }

    let display = format_server_uri(protocol, &host, port, path.as_deref());

    Ok(ParsedDnsServer {
        protocol,
        host,
        host_ip,
        bootstrap_ip,
        port,
        path,
        display,
    })
}

/// Formats a normalized URI string for a DNS server.
pub fn format_server_uri(
    protocol: DnsProtocol,
    host: &str,
    port: u16,
    path: Option<&str>,
) -> String {
    let bare = host.trim().trim_start_matches('[').trim_end_matches(']');
    let host_fmt = if bare.contains(':') {
        format!("[{bare}]")
    } else {
        bare.to_string()
    };
    let port_part = if port == protocol.default_port() {
        String::new()
    } else {
        format!(":{port}")
    };
    let path_part = match protocol {
        DnsProtocol::Doh | DnsProtocol::Doh3 => path.unwrap_or(DEFAULT_DOH_PATH),
        _ => "",
    };
    format!("{}://{host_fmt}{port_part}{path_part}", protocol.scheme())
}

fn parse_optional_bootstrap(raw: &str) -> Result<Option<IpAddr>, DnsUriError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let bare = trimmed.trim_start_matches('[').trim_end_matches(']');
    bare.parse::<IpAddr>()
        .map(Some)
        .map_err(|_| DnsUriError::InvalidBootstrapIp(trimmed.to_string()))
}

fn parse_authority(authority: &str, original: &str) -> Result<(String, Option<u16>), DnsUriError> {
    let auth = authority.trim();
    if auth.is_empty() || auth.contains(char::is_whitespace) || auth.contains('@') {
        return Err(DnsUriError::InvalidAddress(original.to_string()));
    }

    // Direct IPv4 or IPv6 literal without port (e.g. `1.1.1.1` or `2606:4700:4700::1111`).
    if let Ok(ip) = auth.parse::<IpAddr>() {
        return Ok((ip.to_string(), None));
    }
    // Direct SocketAddr (e.g. `1.1.1.1:5353` or `[2606:4700:4700::1111]:853`).
    if let Ok(sa) = auth.parse::<SocketAddr>() {
        return Ok((sa.ip().to_string(), Some(sa.port())));
    }

    // Bracketed IPv6 without port: `[::1]`.
    if let Some(rest) = auth.strip_prefix('[') {
        let (inside, tail) = rest
            .split_once(']')
            .ok_or_else(|| DnsUriError::InvalidAddress(original.to_string()))?;
        let ip = inside
            .parse::<IpAddr>()
            .map_err(|_| DnsUriError::InvalidAddress(original.to_string()))?;
        if tail.is_empty() {
            return Ok((ip.to_string(), None));
        }
        let port_str = tail
            .strip_prefix(':')
            .ok_or_else(|| DnsUriError::InvalidAddress(original.to_string()))?;
        let port = port_str
            .parse::<u16>()
            .map_err(|_| DnsUriError::InvalidPort(port_str.to_string()))?;
        return Ok((ip.to_string(), Some(port)));
    }

    // Hostname[:port]
    if let Some((left, right)) = auth.rsplit_once(':') {
        if left.contains(':') {
            return Err(DnsUriError::InvalidAddress(original.to_string()));
        }
        let port = right
            .parse::<u16>()
            .map_err(|_| DnsUriError::InvalidPort(right.to_string()))?;
        return Ok((left.to_ascii_lowercase(), Some(port)));
    }

    Ok((auth.to_ascii_lowercase(), None))
}

fn is_valid_hostname(host: &str) -> bool {
    let trimmed = host.trim_end_matches('.');
    if trimmed.is_empty() || trimmed.len() > 253 {
        return false;
    }
    trimmed.split('.').all(|label| {
        !label.is_empty()
            && label.len() <= 63
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_all_supported_protocols_and_defaults() {
        let udp = parse_dns_server(&DnsServer::new("1.1.1.1")).unwrap();
        assert_eq!(udp.protocol, DnsProtocol::Udp);
        assert_eq!(udp.port, 53);
        assert_eq!(udp.fixed_ip(), Some("1.1.1.1".parse().unwrap()));
        assert_eq!(udp.display, "udp://1.1.1.1");

        let udp_port = parse_dns_server(&DnsServer::new("udp://127.0.0.1:5353")).unwrap();
        assert_eq!(udp_port.protocol, DnsProtocol::Udp);
        assert_eq!(udp_port.port, 5353);
        assert_eq!(udp_port.display, "udp://127.0.0.1:5353");

        let tcp = parse_dns_server(&DnsServer::new("tcp://8.8.8.8")).unwrap();
        assert_eq!(tcp.protocol, DnsProtocol::Tcp);
        assert_eq!(tcp.port, 53);

        let dot =
            parse_dns_server(&DnsServer::with_bootstrap("tls://dns.google", "8.8.8.8")).unwrap();
        assert_eq!(dot.protocol, DnsProtocol::Dot);
        assert_eq!(dot.port, 853);
        assert_eq!(dot.tls_server_name(), "dns.google");
        assert_eq!(dot.fixed_ip(), Some("8.8.8.8".parse().unwrap()));

        let doh = parse_dns_server(&DnsServer::new("https://dns.google")).unwrap();
        assert_eq!(doh.protocol, DnsProtocol::Doh);
        assert_eq!(doh.port, 443);
        assert_eq!(doh.path.as_deref(), Some("/dns-query"));
        assert_eq!(doh.display, "https://dns.google/dns-query");

        let doh_custom =
            parse_dns_server(&DnsServer::new("https://1.1.1.1:8443/custom-dns")).unwrap();
        assert_eq!(doh_custom.port, 8443);
        assert_eq!(doh_custom.path.as_deref(), Some("/custom-dns"));

        let doq = parse_dns_server(&DnsServer::new("quic://dns.adguard-dns.com")).unwrap();
        assert_eq!(doq.protocol, DnsProtocol::Doq);
        assert_eq!(doq.port, 853);

        let doh3 = parse_dns_server(&DnsServer::new("h3://dns.google/dns-query")).unwrap();
        assert_eq!(doh3.protocol, DnsProtocol::Doh3);
        assert_eq!(doh3.port, 443);
        assert_eq!(doh3.path.as_deref(), Some("/dns-query"));

        let ipv6 = parse_dns_server(&DnsServer::new("[2606:4700:4700::1111]:5353")).unwrap();
        assert_eq!(ipv6.protocol, DnsProtocol::Udp);
        assert_eq!(ipv6.port, 5353);
        assert_eq!(ipv6.host_ip, Some("2606:4700:4700::1111".parse().unwrap()));
    }

    #[test]
    fn rejects_invalid_dns_uris_and_bootstrap() {
        assert!(matches!(
            parse_dns_server(&DnsServer::new("")),
            Err(DnsUriError::Empty)
        ));
        assert!(matches!(
            parse_dns_server(&DnsServer::new("ftp://1.1.1.1")),
            Err(DnsUriError::UnsupportedScheme(_))
        ));
        assert!(matches!(
            parse_dns_server(&DnsServer::new("udp://1.1.1.1/dns-query")),
            Err(DnsUriError::InvalidAddress(_))
        ));
        assert!(matches!(
            parse_dns_server(&DnsServer::new("udp://1.1.1.1:0")),
            Err(DnsUriError::InvalidPort(_))
        ));
        assert!(matches!(
            parse_dns_server(&DnsServer::with_bootstrap("tls://dns.google", "not-an-ip")),
            Err(DnsUriError::InvalidBootstrapIp(_))
        ));
    }

    #[test]
    fn all_builtin_presets_are_valid() {
        for preset in DNS_PRESETS {
            let parsed = parse_dns_server(&DnsServer::with_bootstrap(
                preset.address,
                preset.bootstrap_ip,
            ))
            .unwrap_or_else(|e| panic!("preset {} invalid: {e}", preset.id));
            assert_eq!(parsed.protocol, preset.protocol, "preset {}", preset.id);
        }
    }
}
