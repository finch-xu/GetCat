//! Custom multi-protocol DNS resolution (UDP, TCP, DoT, DoH, DoQ, DoH3), OS system nameserver
//! inspection, and per-request DNS telemetry.

mod presets;
mod resolver;
mod system;
mod uri;

pub use presets::{
    DNS_PRESET_PROVIDERS, DnsFilterTag, DnsPresetCategory, DnsPresetEndpoint,
    DnsPresetFilterCategory, DnsPresetProtocolFilter, DnsPresetProvider, DnsPresetVariant,
    FilteredPresetProvider, FilteredPresetVariant, count_providers_in_category,
    filter_preset_providers,
};
pub use resolver::{DnsDetails, DnsError, DnsResolution, DnsSource, GetCatDnsResolver, test_query};
pub use system::{parse_resolv_conf, system_nameservers};
pub use uri::{
    DNS_PRESETS, DnsPreset, DnsUriError, ParsedDnsServer, format_server_uri, parse_dns_server,
};
