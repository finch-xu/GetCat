//! Custom multi-protocol DNS resolution (UDP, TCP, DoT, DoH, DoQ, DoH3), OS system nameserver
//! inspection, and per-request DNS telemetry.

mod resolver;
mod system;
mod uri;

pub use resolver::{DnsDetails, DnsError, DnsResolution, DnsSource, GetCatDnsResolver, test_query};
pub use system::{parse_resolv_conf, system_nameservers};
pub use uri::{
    DNS_PRESETS, DnsPreset, DnsUriError, ParsedDnsServer, format_server_uri, parse_dns_server,
};
