//! Categorized public DNS preset catalog and filtering helpers.
//!
//! Sourced from the AdGuard DNS Knowledge Base public provider directory, filtered to the
//! protocols supported natively by GetCat (`UDP`, `TCP`, `DoT`, `DoH`, `DoQ`, `DoH3`).
//! Unsupported `DNSCrypt` entries and SM2-only TLS endpoints are excluded, and domain-based
//! encrypted endpoints carry inferred bootstrap IPs where published.

use crate::model::DnsProtocol;

/// Architectural category of a curated public DNS provider.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DnsPresetCategory {
    /// Global Anycast public resolvers.
    Anycast,
    /// Country- or region-specific public resolvers.
    Regional,
    /// Independently operated and privacy-focused small/community resolvers.
    Personal,
}

/// Filter category shown in the DNS preset picker sidebar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DnsPresetFilterCategory {
    Popular,
    China,
    Anycast,
    Regional,
    Personal,
    All,
}

impl DnsPresetFilterCategory {
    pub const ALL: [Self; 6] = [
        Self::Popular,
        Self::China,
        Self::Anycast,
        Self::Regional,
        Self::Personal,
        Self::All,
    ];

    pub const fn matches(self, provider: &DnsPresetProvider) -> bool {
        match self {
            Self::Popular => provider.popular,
            Self::China => provider.china,
            Self::Anycast => matches!(provider.category, DnsPresetCategory::Anycast),
            Self::Regional => matches!(provider.category, DnsPresetCategory::Regional),
            Self::Personal => matches!(provider.category, DnsPresetCategory::Personal),
            Self::All => true,
        }
    }
}

/// Protocol filter pill shown at the top of the DNS preset picker.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DnsPresetProtocolFilter {
    All,
    Encrypted,
    Doh,
    Doh3,
    Doq,
    Dot,
    Udp,
}

impl DnsPresetProtocolFilter {
    pub const ALL: [Self; 7] = [
        Self::All,
        Self::Encrypted,
        Self::Doh,
        Self::Doh3,
        Self::Doq,
        Self::Dot,
        Self::Udp,
    ];

    pub const fn matches(self, protocol: DnsProtocol) -> bool {
        match self {
            Self::All => true,
            Self::Encrypted => protocol.is_encrypted(),
            Self::Doh => matches!(protocol, DnsProtocol::Doh),
            Self::Doh3 => matches!(protocol, DnsProtocol::Doh3),
            Self::Doq => matches!(protocol, DnsProtocol::Doq),
            Self::Dot => matches!(protocol, DnsProtocol::Dot),
            Self::Udp => matches!(protocol, DnsProtocol::Udp),
        }
    }
}

/// Content-filtering or privacy policy badge attached to a provider variant.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DnsFilterTag {
    Unfiltered,
    AdBlock,
    Security,
    Family,
    Privacy,
}

impl DnsFilterTag {
    pub const fn search_keywords(self) -> &'static str {
        match self {
            Self::Unfiltered => "unfiltered standard default",
            Self::AdBlock => "adblock ads ad-blocking tracker",
            Self::Security => "security malware threat phishing safe",
            Self::Family => "family child kids adult parental",
            Self::Privacy => "privacy no-logs private",
        }
    }
}

/// A single selectable DNS endpoint belonging to a provider variant.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DnsPresetEndpoint {
    pub protocol: DnsProtocol,
    pub address: &'static str,
    pub bootstrap_ip: &'static str,
    pub is_ipv6: bool,
}

/// A filtering or regional variant offered by a DNS provider.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DnsPresetVariant {
    /// Variant subtitle (empty when the provider offers a single default configuration).
    pub name: &'static str,
    pub tags: &'static [DnsFilterTag],
    pub endpoints: &'static [DnsPresetEndpoint],
}

/// A public DNS provider with metadata and grouped protocol endpoints.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DnsPresetProvider {
    pub id: &'static str,
    pub name: &'static str,
    pub category: DnsPresetCategory,
    pub popular: bool,
    pub china: bool,
    pub region: &'static str,
    pub keywords: &'static str,
    pub variants: &'static [DnsPresetVariant],
}

/// Filtered view of a provider variant matching the current search and protocol filter.
#[derive(Debug, Clone)]
pub struct FilteredPresetVariant {
    pub variant: &'static DnsPresetVariant,
    pub endpoints: Vec<&'static DnsPresetEndpoint>,
}

/// Filtered view of a provider matching the current category, protocol filter, and query.
#[derive(Debug, Clone)]
pub struct FilteredPresetProvider {
    pub provider: &'static DnsPresetProvider,
    pub variants: Vec<FilteredPresetVariant>,
}

/// Counts providers in `category` that expose at least one endpoint matching `proto`.
pub fn count_providers_in_category(
    category: DnsPresetFilterCategory,
    proto: DnsPresetProtocolFilter,
) -> usize {
    DNS_PRESET_PROVIDERS
        .iter()
        .filter(|p| {
            category.matches(p)
                && p.variants
                    .iter()
                    .any(|v| v.endpoints.iter().any(|e| proto.matches(e.protocol)))
        })
        .count()
}

/// Filters [`DNS_PRESET_PROVIDERS`] by category, protocol filter, and optional free-text query.
///
/// When `query` is non-empty, filtering searches across **all** categories so users never miss
/// a provider because a narrower category was selected.
pub fn filter_preset_providers(
    category: DnsPresetFilterCategory,
    proto: DnsPresetProtocolFilter,
    query: &str,
) -> Vec<FilteredPresetProvider> {
    let q = query.trim().to_ascii_lowercase();
    let has_query = !q.is_empty();

    let mut out = Vec::new();
    for provider in DNS_PRESET_PROVIDERS {
        if !has_query && !category.matches(provider) {
            continue;
        }

        let provider_match = !has_query
            || provider.name.to_ascii_lowercase().contains(&q)
            || provider.region.to_ascii_lowercase().contains(&q)
            || provider.keywords.to_ascii_lowercase().contains(&q);

        let mut matched_variants = Vec::new();
        for variant in provider.variants {
            let variant_match = provider_match
                || variant.name.to_ascii_lowercase().contains(&q)
                || variant
                    .tags
                    .iter()
                    .any(|tag| tag.search_keywords().contains(&q));

            let endpoints: Vec<&'static DnsPresetEndpoint> = variant
                .endpoints
                .iter()
                .filter(|ep| {
                    if !proto.matches(ep.protocol) {
                        return false;
                    }
                    if variant_match {
                        return true;
                    }
                    ep.address.to_ascii_lowercase().contains(&q)
                        || ep.bootstrap_ip.to_ascii_lowercase().contains(&q)
                        || ep.protocol.label().to_ascii_lowercase().contains(&q)
                })
                .collect();

            if !endpoints.is_empty() {
                matched_variants.push(FilteredPresetVariant { variant, endpoints });
            }
        }

        if !matched_variants.is_empty() {
            out.push(FilteredPresetProvider {
                provider,
                variants: matched_variants,
            });
        }
    }

    out
}

/// Curated catalog of categorized public DNS providers and their supported endpoints.
pub const DNS_PRESET_PROVIDERS: &[DnsPresetProvider] = &[
    DnsPresetProvider {
        id: "cloudflare_dns",
        name: "Cloudflare DNS",
        category: DnsPresetCategory::Anycast,
        popular: true,
        china: false,
        region: "Global",
        keywords: "global anycast worldwide cloudflare 1111 one",
        variants: &[
            DnsPresetVariant {
                name: "Standard",
                tags: &[DnsFilterTag::Unfiltered],
                endpoints: &[
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Doh,
                        address: "https://cloudflare-dns.com/dns-query",
                        bootstrap_ip: "1.1.1.1",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Doh3,
                        address: "h3://cloudflare-dns.com/dns-query",
                        bootstrap_ip: "1.1.1.1",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Dot,
                        address: "tls://one.one.one.one",
                        bootstrap_ip: "1.1.1.1",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "1.1.1.1",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "1.0.0.1",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "2606:4700:4700::1111",
                        bootstrap_ip: "",
                        is_ipv6: true,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "2606:4700:4700::1001",
                        bootstrap_ip: "",
                        is_ipv6: true,
                    },
                ],
            },
            DnsPresetVariant {
                name: "Malware Blocking",
                tags: &[DnsFilterTag::Security],
                endpoints: &[
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Doh,
                        address: "https://security.cloudflare-dns.com/dns-query",
                        bootstrap_ip: "1.1.1.2",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Dot,
                        address: "tls://security.cloudflare-dns.com",
                        bootstrap_ip: "1.1.1.2",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "1.1.1.2",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "1.0.0.2",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "2606:4700:4700::1112",
                        bootstrap_ip: "",
                        is_ipv6: true,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "2606:4700:4700::1002",
                        bootstrap_ip: "",
                        is_ipv6: true,
                    },
                ],
            },
            DnsPresetVariant {
                name: "Malware & Adult Blocking",
                tags: &[DnsFilterTag::Family, DnsFilterTag::Security],
                endpoints: &[
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Doh,
                        address: "https://family.cloudflare-dns.com/dns-query",
                        bootstrap_ip: "1.1.1.3",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Dot,
                        address: "tls://family.cloudflare-dns.com",
                        bootstrap_ip: "1.1.1.3",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "1.1.1.3",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "1.0.0.3",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "2606:4700:4700::1113",
                        bootstrap_ip: "",
                        is_ipv6: true,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "2606:4700:4700::1003",
                        bootstrap_ip: "",
                        is_ipv6: true,
                    },
                ],
            },
        ],
    },
    DnsPresetProvider {
        id: "google_dns",
        name: "Google DNS",
        category: DnsPresetCategory::Anycast,
        popular: true,
        china: false,
        region: "Global",
        keywords: "global anycast worldwide google 8888",
        variants: &[DnsPresetVariant {
            name: "",
            tags: &[],
            endpoints: &[
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Doh,
                    address: "https://dns.google/dns-query",
                    bootstrap_ip: "8.8.8.8",
                    is_ipv6: false,
                },
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Doh3,
                    address: "h3://dns.google/dns-query",
                    bootstrap_ip: "8.8.8.8",
                    is_ipv6: false,
                },
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Dot,
                    address: "tls://dns.google",
                    bootstrap_ip: "8.8.8.8",
                    is_ipv6: false,
                },
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Udp,
                    address: "8.8.8.8",
                    bootstrap_ip: "",
                    is_ipv6: false,
                },
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Udp,
                    address: "8.8.4.4",
                    bootstrap_ip: "",
                    is_ipv6: false,
                },
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Udp,
                    address: "2001:4860:4860::8888",
                    bootstrap_ip: "",
                    is_ipv6: true,
                },
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Udp,
                    address: "2001:4860:4860::8844",
                    bootstrap_ip: "",
                    is_ipv6: true,
                },
            ],
        }],
    },
    DnsPresetProvider {
        id: "quad9_dns",
        name: "Quad9 DNS",
        category: DnsPresetCategory::Anycast,
        popular: true,
        china: false,
        region: "Global",
        keywords: "global anycast worldwide quad9 9999 swiss",
        variants: &[
            DnsPresetVariant {
                name: "Standard",
                tags: &[DnsFilterTag::Unfiltered],
                endpoints: &[
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Doh,
                        address: "https://dns.quad9.net/dns-query",
                        bootstrap_ip: "9.9.9.9",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Dot,
                        address: "tls://dns.quad9.net",
                        bootstrap_ip: "9.9.9.9",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "9.9.9.9",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "149.112.112.112",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "2620:fe::fe",
                        bootstrap_ip: "",
                        is_ipv6: true,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "2620:fe::9",
                        bootstrap_ip: "",
                        is_ipv6: true,
                    },
                ],
            },
            DnsPresetVariant {
                name: "Unsecured (No Blocking)",
                tags: &[DnsFilterTag::Unfiltered, DnsFilterTag::Security],
                endpoints: &[
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Doh,
                        address: "https://dns10.quad9.net/dns-query",
                        bootstrap_ip: "9.9.9.10",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Dot,
                        address: "tls://dns10.quad9.net",
                        bootstrap_ip: "9.9.9.10",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "9.9.9.10",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "149.112.112.10",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "2620:fe::10",
                        bootstrap_ip: "",
                        is_ipv6: true,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "2620:fe::fe:10",
                        bootstrap_ip: "",
                        is_ipv6: true,
                    },
                ],
            },
            DnsPresetVariant {
                name: "ECS Enabled",
                tags: &[],
                endpoints: &[
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Doh,
                        address: "https://dns11.quad9.net/dns-query",
                        bootstrap_ip: "9.9.9.11",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Dot,
                        address: "tls://dns11.quad9.net",
                        bootstrap_ip: "9.9.9.11",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "9.9.9.11",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "149.112.112.11",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "2620:fe::11",
                        bootstrap_ip: "",
                        is_ipv6: true,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "2620:fe::fe:11",
                        bootstrap_ip: "",
                        is_ipv6: true,
                    },
                ],
            },
        ],
    },
    DnsPresetProvider {
        id: "adguard_dns",
        name: "AdGuard DNS",
        category: DnsPresetCategory::Anycast,
        popular: true,
        china: false,
        region: "Global",
        keywords: "global anycast worldwide adguard adblock privacy",
        variants: &[
            DnsPresetVariant {
                name: "Default",
                tags: &[],
                endpoints: &[
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Doh,
                        address: "https://dns.adguard-dns.com/dns-query",
                        bootstrap_ip: "94.140.14.14",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Doq,
                        address: "quic://dns.adguard-dns.com",
                        bootstrap_ip: "94.140.14.14",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Dot,
                        address: "tls://dns.adguard-dns.com",
                        bootstrap_ip: "94.140.14.14",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "94.140.14.14",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "94.140.15.15",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "2a10:50c0::ad1:ff",
                        bootstrap_ip: "",
                        is_ipv6: true,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "2a10:50c0::ad2:ff",
                        bootstrap_ip: "",
                        is_ipv6: true,
                    },
                ],
            },
            DnsPresetVariant {
                name: "Family Protection",
                tags: &[DnsFilterTag::Family],
                endpoints: &[
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Doh,
                        address: "https://family.adguard-dns.com/dns-query",
                        bootstrap_ip: "94.140.14.15",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Doq,
                        address: "quic://family.adguard-dns.com",
                        bootstrap_ip: "94.140.14.15",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Dot,
                        address: "tls://family.adguard-dns.com",
                        bootstrap_ip: "94.140.14.15",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "94.140.14.15",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "94.140.15.16",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "2a10:50c0::bad1:ff",
                        bootstrap_ip: "",
                        is_ipv6: true,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "2a10:50c0::bad2:ff",
                        bootstrap_ip: "",
                        is_ipv6: true,
                    },
                ],
            },
            DnsPresetVariant {
                name: "Unfiltered",
                tags: &[DnsFilterTag::Unfiltered],
                endpoints: &[
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Doh,
                        address: "https://unfiltered.adguard-dns.com/dns-query",
                        bootstrap_ip: "94.140.14.140",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Doq,
                        address: "quic://unfiltered.adguard-dns.com",
                        bootstrap_ip: "94.140.14.140",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Dot,
                        address: "tls://unfiltered.adguard-dns.com",
                        bootstrap_ip: "94.140.14.140",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "94.140.14.140",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "94.140.14.141",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "2a10:50c0::bad1:ff",
                        bootstrap_ip: "",
                        is_ipv6: true,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "2a10:50c0::bad2:ff",
                        bootstrap_ip: "",
                        is_ipv6: true,
                    },
                ],
            },
        ],
    },
    DnsPresetProvider {
        id: "ali_dns",
        name: "Ali DNS",
        category: DnsPresetCategory::Anycast,
        popular: true,
        china: true,
        region: "CN",
        keywords: "china mainland cn alibaba aliyun ali",
        variants: &[DnsPresetVariant {
            name: "",
            tags: &[],
            endpoints: &[
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Doh,
                    address: "https://dns.alidns.com/dns-query",
                    bootstrap_ip: "223.5.5.5",
                    is_ipv6: false,
                },
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Doq,
                    address: "quic://dns.alidns.com",
                    bootstrap_ip: "223.5.5.5",
                    is_ipv6: false,
                },
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Dot,
                    address: "tls://dns.alidns.com",
                    bootstrap_ip: "223.5.5.5",
                    is_ipv6: false,
                },
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Udp,
                    address: "223.5.5.5",
                    bootstrap_ip: "",
                    is_ipv6: false,
                },
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Udp,
                    address: "223.6.6.6",
                    bootstrap_ip: "",
                    is_ipv6: false,
                },
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Udp,
                    address: "2400:3200::1",
                    bootstrap_ip: "",
                    is_ipv6: true,
                },
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Udp,
                    address: "2400:3200:baba::1",
                    bootstrap_ip: "",
                    is_ipv6: true,
                },
            ],
        }],
    },
    DnsPresetProvider {
        id: "dnspod_public_dns",
        name: "DNSPod Public DNS+",
        category: DnsPresetCategory::Anycast,
        popular: true,
        china: true,
        region: "CN",
        keywords: "china mainland cn tencent qq dnspod",
        variants: &[DnsPresetVariant {
            name: "",
            tags: &[],
            endpoints: &[
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Doh,
                    address: "https://doh.pub/dns-query",
                    bootstrap_ip: "1.12.12.12",
                    is_ipv6: false,
                },
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Doh,
                    address: "https://dns.pub/dns-query",
                    bootstrap_ip: "119.29.29.29",
                    is_ipv6: false,
                },
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Dot,
                    address: "tls://dot.pub",
                    bootstrap_ip: "119.29.29.29",
                    is_ipv6: false,
                },
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Udp,
                    address: "119.29.29.29",
                    bootstrap_ip: "",
                    is_ipv6: false,
                },
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Udp,
                    address: "2402:4e00::",
                    bootstrap_ip: "",
                    is_ipv6: true,
                },
            ],
        }],
    },
    DnsPresetProvider {
        id: "nextdns",
        name: "NextDNS",
        category: DnsPresetCategory::Anycast,
        popular: true,
        china: false,
        region: "Global",
        keywords: "global anycast worldwide nextdns cloud",
        variants: &[
            DnsPresetVariant {
                name: "Ultralow",
                tags: &[],
                endpoints: &[
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Doh,
                        address: "https://dns.nextdns.io",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Dot,
                        address: "tls://dns.nextdns.io",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                ],
            },
            DnsPresetVariant {
                name: "Anycast",
                tags: &[],
                endpoints: &[
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Doh,
                        address: "https://anycast.dns.nextdns.io",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Dot,
                        address: "tls://anycast.dns.nextdns.io",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                ],
            },
        ],
    },
    DnsPresetProvider {
        id: "controld",
        name: "ControlD",
        category: DnsPresetCategory::Anycast,
        popular: true,
        china: false,
        region: "Global",
        keywords: "global anycast worldwide controld windscribe",
        variants: &[
            DnsPresetVariant {
                name: "Unfiltered",
                tags: &[DnsFilterTag::Unfiltered],
                endpoints: &[
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Doh,
                        address: "https://freedns.controld.com/p0",
                        bootstrap_ip: "76.76.2.0",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Dot,
                        address: "tls://p0.freedns.controld.com",
                        bootstrap_ip: "76.76.2.0",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "76.76.2.0",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "76.76.10.0",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "2606:1a40::",
                        bootstrap_ip: "",
                        is_ipv6: true,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "2606:1a40:1::",
                        bootstrap_ip: "",
                        is_ipv6: true,
                    },
                ],
            },
            DnsPresetVariant {
                name: "Malware Blocking",
                tags: &[DnsFilterTag::Security],
                endpoints: &[
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Doh,
                        address: "https://freedns.controld.com/p1",
                        bootstrap_ip: "76.76.2.1",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Dot,
                        address: "tls://p1.freedns.controld.com",
                        bootstrap_ip: "76.76.2.1",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "76.76.2.1",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                ],
            },
            DnsPresetVariant {
                name: "Malware & Ad Blocking",
                tags: &[DnsFilterTag::AdBlock, DnsFilterTag::Security],
                endpoints: &[
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Doh,
                        address: "https://freedns.controld.com/p2",
                        bootstrap_ip: "76.76.2.2",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Dot,
                        address: "tls://p2.freedns.controld.com",
                        bootstrap_ip: "76.76.2.2",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "76.76.2.2",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                ],
            },
            DnsPresetVariant {
                name: "Malware, Ads & Social Blocking",
                tags: &[DnsFilterTag::AdBlock, DnsFilterTag::Security],
                endpoints: &[
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Doh,
                        address: "https://freedns.controld.com/p3",
                        bootstrap_ip: "76.76.2.3",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Dot,
                        address: "tls://p3.freedns.controld.com",
                        bootstrap_ip: "76.76.2.3",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "76.76.2.3",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                ],
            },
        ],
    },
    DnsPresetProvider {
        id: "cisco_opendns",
        name: "Cisco OpenDNS",
        category: DnsPresetCategory::Anycast,
        popular: true,
        china: false,
        region: "Global",
        keywords: "global anycast worldwide cisco opendns umbrella",
        variants: &[
            DnsPresetVariant {
                name: "Standard",
                tags: &[DnsFilterTag::Unfiltered],
                endpoints: &[
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Doh,
                        address: "https://doh.opendns.com/dns-query",
                        bootstrap_ip: "208.67.222.222",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Dot,
                        address: "tls://dns.opendns.com",
                        bootstrap_ip: "208.67.222.222",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "208.67.222.222",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "208.67.220.220",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "2620:119:35::35",
                        bootstrap_ip: "",
                        is_ipv6: true,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "2620:119:53::53",
                        bootstrap_ip: "",
                        is_ipv6: true,
                    },
                ],
            },
            DnsPresetVariant {
                name: "FamilyShield",
                tags: &[DnsFilterTag::Family, DnsFilterTag::Security],
                endpoints: &[
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Doh,
                        address: "https://doh.familyshield.opendns.com/dns-query",
                        bootstrap_ip: "208.67.222.123",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Dot,
                        address: "tls://familyshield.opendns.com",
                        bootstrap_ip: "208.67.222.123",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "208.67.222.123",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "208.67.220.123",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                ],
            },
            DnsPresetVariant {
                name: "Sandbox",
                tags: &[],
                endpoints: &[
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Doh,
                        address: "https://doh.sandbox.opendns.com/dns-query",
                        bootstrap_ip: "208.67.222.2",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Dot,
                        address: "tls://sandbox.opendns.com",
                        bootstrap_ip: "208.67.222.2",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "208.67.222.2",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "208.67.220.2",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "2620:0:ccc::2",
                        bootstrap_ip: "",
                        is_ipv6: true,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "2620:0:ccd::2",
                        bootstrap_ip: "",
                        is_ipv6: true,
                    },
                ],
            },
        ],
    },
    DnsPresetProvider {
        id: "dns_sb",
        name: "DNS.SB",
        category: DnsPresetCategory::Anycast,
        popular: true,
        china: false,
        region: "Global",
        keywords: "global anycast worldwide dnssb privacy no-logs",
        variants: &[DnsPresetVariant {
            name: "",
            tags: &[DnsFilterTag::Privacy],
            endpoints: &[
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Doh,
                    address: "https://doh.dns.sb/dns-query",
                    bootstrap_ip: "185.222.222.222",
                    is_ipv6: false,
                },
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Dot,
                    address: "tls://dot.sb",
                    bootstrap_ip: "185.222.222.222",
                    is_ipv6: false,
                },
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Udp,
                    address: "185.222.222.222",
                    bootstrap_ip: "",
                    is_ipv6: false,
                },
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Udp,
                    address: "45.11.45.11",
                    bootstrap_ip: "",
                    is_ipv6: false,
                },
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Udp,
                    address: "2a09::",
                    bootstrap_ip: "",
                    is_ipv6: true,
                },
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Udp,
                    address: "2a11::",
                    bootstrap_ip: "",
                    is_ipv6: true,
                },
            ],
        }],
    },
    DnsPresetProvider {
        id: "114dns",
        name: "114DNS",
        category: DnsPresetCategory::Regional,
        popular: false,
        china: true,
        region: "CN",
        keywords: "china mainland cn",
        variants: &[
            DnsPresetVariant {
                name: "Normal",
                tags: &[DnsFilterTag::Unfiltered],
                endpoints: &[
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "114.114.114.114",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "114.114.115.115",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                ],
            },
            DnsPresetVariant {
                name: "Safe",
                tags: &[DnsFilterTag::Security],
                endpoints: &[
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "114.114.114.119",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "114.114.115.119",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                ],
            },
            DnsPresetVariant {
                name: "Family",
                tags: &[DnsFilterTag::Family],
                endpoints: &[
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "114.114.114.110",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "114.114.115.110",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                ],
            },
        ],
    },
    DnsPresetProvider {
        id: "18bit_dns",
        name: "18Bit DNS",
        category: DnsPresetCategory::Personal,
        popular: false,
        china: true,
        region: "CN",
        keywords: "china mainland cn",
        variants: &[DnsPresetVariant {
            name: "",
            tags: &[],
            endpoints: &[
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Doh,
                    address: "https://doh.18bit.cn/dns-query",
                    bootstrap_ip: "",
                    is_ipv6: false,
                },
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Dot,
                    address: "tls://dns.18bit.cn",
                    bootstrap_ip: "",
                    is_ipv6: false,
                },
            ],
        }],
    },
    DnsPresetProvider {
        id: "360_secure_dns",
        name: "360 Secure DNS",
        category: DnsPresetCategory::Anycast,
        popular: false,
        china: true,
        region: "CN",
        keywords: "china mainland cn qihoo 360",
        variants: &[DnsPresetVariant {
            name: "",
            tags: &[],
            endpoints: &[
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Doh,
                    address: "https://doh.360.cn/dns-query",
                    bootstrap_ip: "101.226.4.6",
                    is_ipv6: false,
                },
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Dot,
                    address: "tls://dot.360.cn",
                    bootstrap_ip: "101.226.4.6",
                    is_ipv6: false,
                },
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Udp,
                    address: "101.226.4.6",
                    bootstrap_ip: "",
                    is_ipv6: false,
                },
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Udp,
                    address: "218.30.118.6",
                    bootstrap_ip: "",
                    is_ipv6: false,
                },
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Udp,
                    address: "123.125.81.6",
                    bootstrap_ip: "",
                    is_ipv6: false,
                },
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Udp,
                    address: "140.207.198.6",
                    bootstrap_ip: "",
                    is_ipv6: false,
                },
            ],
        }],
    },
    DnsPresetProvider {
        id: "ahadns",
        name: "AhaDNS",
        category: DnsPresetCategory::Personal,
        popular: false,
        china: false,
        region: "NL/US",
        keywords: "netherlands us los angeles nl europe",
        variants: &[
            DnsPresetVariant {
                name: "Netherlands",
                tags: &[],
                endpoints: &[
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Doh,
                        address: "https://doh.nl.ahadns.net/dns-query",
                        bootstrap_ip: "5.2.75.75",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Dot,
                        address: "tls://dot.nl.ahadns.net",
                        bootstrap_ip: "5.2.75.75",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "5.2.75.75",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "2a04:52c0:101:75::75",
                        bootstrap_ip: "",
                        is_ipv6: true,
                    },
                ],
            },
            DnsPresetVariant {
                name: "Los Angeles",
                tags: &[],
                endpoints: &[
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Doh,
                        address: "https://doh.la.ahadns.net/dns-query",
                        bootstrap_ip: "45.67.219.208",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Dot,
                        address: "tls://dot.la.ahadns.net",
                        bootstrap_ip: "45.67.219.208",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "45.67.219.208",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "2a04:bdc7:100:70::70",
                        bootstrap_ip: "",
                        is_ipv6: true,
                    },
                ],
            },
        ],
    },
    DnsPresetProvider {
        id: "applied_privacy_dns",
        name: "Applied Privacy DNS",
        category: DnsPresetCategory::Regional,
        popular: false,
        china: false,
        region: "AT",
        keywords: "austria at europe eu",
        variants: &[DnsPresetVariant {
            name: "",
            tags: &[DnsFilterTag::Privacy],
            endpoints: &[
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Doh,
                    address: "https://doh.applied-privacy.net/query",
                    bootstrap_ip: "",
                    is_ipv6: false,
                },
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Dot,
                    address: "tls://dot1.applied-privacy.net",
                    bootstrap_ip: "",
                    is_ipv6: false,
                },
            ],
        }],
    },
    DnsPresetProvider {
        id: "astracat_dns",
        name: "ASTRACAT DNS",
        category: DnsPresetCategory::Personal,
        popular: false,
        china: false,
        region: "Global",
        keywords: "global anycast worldwide",
        variants: &[DnsPresetVariant {
            name: "",
            tags: &[],
            endpoints: &[
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Doh,
                    address: "https://frd4wvnobp.cloudflare-gateway.com/dns-query",
                    bootstrap_ip: "85.209.2.112",
                    is_ipv6: false,
                },
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Dot,
                    address: "tls://frd4wvnobp.cloudflare-gateway.com",
                    bootstrap_ip: "85.209.2.112",
                    is_ipv6: false,
                },
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Udp,
                    address: "85.209.2.112",
                    bootstrap_ip: "",
                    is_ipv6: false,
                },
            ],
        }],
    },
    DnsPresetProvider {
        id: "bebasdns_by_bebasid",
        name: "BebasDNS by BebasID",
        category: DnsPresetCategory::Anycast,
        popular: false,
        china: false,
        region: "Global",
        keywords: "global anycast worldwide",
        variants: &[
            DnsPresetVariant {
                name: "Default",
                tags: &[],
                endpoints: &[
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Doh,
                        address: "https://dns.bebasid.com/dns-query",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Dot,
                        address: "tls://dns.bebasid.com",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                ],
            },
            DnsPresetVariant {
                name: "Unfiltered",
                tags: &[DnsFilterTag::Unfiltered],
                endpoints: &[
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Doh,
                        address: "https://dns.bebasid.com/unfiltered",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Dot,
                        address: "tls://unfiltered.dns.bebasid.com",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                ],
            },
            DnsPresetVariant {
                name: "Security",
                tags: &[DnsFilterTag::Security],
                endpoints: &[
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Doh,
                        address: "https://antivirus.bebasid.com/dns-query",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Dot,
                        address: "tls://antivirus.bebasid.com",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                ],
            },
            DnsPresetVariant {
                name: "Family",
                tags: &[DnsFilterTag::Family],
                endpoints: &[
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Doh,
                        address: "https://internetsehat.bebasid.com/dns-query",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Dot,
                        address: "tls://internetsehat.bebasid.com",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                ],
            },
            DnsPresetVariant {
                name: "Family & Ad Blocking",
                tags: &[DnsFilterTag::AdBlock, DnsFilterTag::Family],
                endpoints: &[
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Doh,
                        address: "https://internetsehat.bebasid.com/adblock",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Dot,
                        address: "tls://family-adblock.bebasid.com",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                ],
            },
            DnsPresetVariant {
                name: "OISD Filter",
                tags: &[DnsFilterTag::AdBlock],
                endpoints: &[
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Doh,
                        address: "https://dns.bebasid.com/dns-oisd",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Dot,
                        address: "tls://oisd.dns.bebasid.com",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                ],
            },
            DnsPresetVariant {
                name: "HaGeZi Multi Normal Filter",
                tags: &[DnsFilterTag::Unfiltered, DnsFilterTag::AdBlock],
                endpoints: &[
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Doh,
                        address: "https://dns.bebasid.com/dns-hagezi",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Dot,
                        address: "tls://hagezi.dns.bebasid.com",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                ],
            },
        ],
    },
    DnsPresetProvider {
        id: "blackmagicc_dns",
        name: "BlackMagicc DNS",
        category: DnsPresetCategory::Personal,
        popular: false,
        china: false,
        region: "Global",
        keywords: "global anycast worldwide",
        variants: &[DnsPresetVariant {
            name: "",
            tags: &[],
            endpoints: &[
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Udp,
                    address: "103.70.12.129",
                    bootstrap_ip: "",
                    is_ipv6: false,
                },
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Udp,
                    address: "2001:df4:4c0:1::399:1",
                    bootstrap_ip: "",
                    is_ipv6: true,
                },
            ],
        }],
    },
    DnsPresetProvider {
        id: "bytedance_public_dns",
        name: "ByteDance Public DNS",
        category: DnsPresetCategory::Regional,
        popular: false,
        china: true,
        region: "CN",
        keywords: "china mainland cn volcengine trafficroute bytedance",
        variants: &[DnsPresetVariant {
            name: "",
            tags: &[],
            endpoints: &[
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Udp,
                    address: "180.184.1.1",
                    bootstrap_ip: "",
                    is_ipv6: false,
                },
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Udp,
                    address: "180.184.2.2",
                    bootstrap_ip: "",
                    is_ipv6: false,
                },
            ],
        }],
    },
    DnsPresetProvider {
        id: "caliph_dns",
        name: "Caliph DNS",
        category: DnsPresetCategory::Anycast,
        popular: false,
        china: false,
        region: "Global",
        keywords: "global anycast worldwide",
        variants: &[DnsPresetVariant {
            name: "",
            tags: &[],
            endpoints: &[
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Doh,
                    address: "https://dns.caliph.dev/dns-query",
                    bootstrap_ip: "160.19.167.150",
                    is_ipv6: false,
                },
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Doq,
                    address: "quic://dns.caliph.dev",
                    bootstrap_ip: "160.19.167.150",
                    is_ipv6: false,
                },
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Dot,
                    address: "tls://dns.caliph.dev",
                    bootstrap_ip: "160.19.167.150",
                    is_ipv6: false,
                },
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Udp,
                    address: "160.19.167.150",
                    bootstrap_ip: "",
                    is_ipv6: false,
                },
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Udp,
                    address: "2001:df7:5300:3::51e",
                    bootstrap_ip: "",
                    is_ipv6: true,
                },
            ],
        }],
    },
    DnsPresetProvider {
        id: "cert_ee",
        name: "CERT-EE",
        category: DnsPresetCategory::Regional,
        popular: false,
        china: false,
        region: "EE",
        keywords: "estonia ee europe eu",
        variants: &[DnsPresetVariant {
            name: "",
            tags: &[],
            endpoints: &[
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Doh,
                    address: "https://dns.cert.ee/dns-query",
                    bootstrap_ip: "",
                    is_ipv6: false,
                },
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Dot,
                    address: "tls://dns.cert.ee",
                    bootstrap_ip: "",
                    is_ipv6: false,
                },
            ],
        }],
    },
    DnsPresetProvider {
        id: "cira_canadian_shield_dns",
        name: "CIRA Canadian Shield DNS",
        category: DnsPresetCategory::Regional,
        popular: false,
        china: false,
        region: "CA",
        keywords: "canada ca north america",
        variants: &[
            DnsPresetVariant {
                name: "Private",
                tags: &[DnsFilterTag::Security, DnsFilterTag::Privacy],
                endpoints: &[
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Doh,
                        address: "https://private.canadianshield.cira.ca/dns-query",
                        bootstrap_ip: "149.112.121.10",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Dot,
                        address: "tls://private.canadianshield.cira.ca",
                        bootstrap_ip: "149.112.121.10",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "149.112.121.10",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "149.112.122.10",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "2620:10A:80BB::10",
                        bootstrap_ip: "",
                        is_ipv6: true,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "2620:10A:80BC::10",
                        bootstrap_ip: "",
                        is_ipv6: true,
                    },
                ],
            },
            DnsPresetVariant {
                name: "Protected",
                tags: &[DnsFilterTag::Security],
                endpoints: &[
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Doh,
                        address: "https://protected.canadianshield.cira.ca/dns-query",
                        bootstrap_ip: "149.112.121.20",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Dot,
                        address: "tls://protected.canadianshield.cira.ca",
                        bootstrap_ip: "149.112.121.20",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "149.112.121.20",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "149.112.122.20",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "2620:10A:80BB::20",
                        bootstrap_ip: "",
                        is_ipv6: true,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "2620:10A:80BC::20",
                        bootstrap_ip: "",
                        is_ipv6: true,
                    },
                ],
            },
            DnsPresetVariant {
                name: "Family",
                tags: &[DnsFilterTag::Family, DnsFilterTag::Security],
                endpoints: &[
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Doh,
                        address: "https://family.canadianshield.cira.ca/dns-query",
                        bootstrap_ip: "149.112.121.30",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Dot,
                        address: "tls://family.canadianshield.cira.ca",
                        bootstrap_ip: "149.112.121.30",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "149.112.121.30",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "149.112.122.30",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "2620:10A:80BB::30",
                        bootstrap_ip: "",
                        is_ipv6: true,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "2620:10A:80BC::30",
                        bootstrap_ip: "",
                        is_ipv6: true,
                    },
                ],
            },
        ],
    },
    DnsPresetProvider {
        id: "cleanbrowsing",
        name: "CleanBrowsing",
        category: DnsPresetCategory::Anycast,
        popular: false,
        china: false,
        region: "Global",
        keywords: "global anycast worldwide",
        variants: &[
            DnsPresetVariant {
                name: "Family Filter",
                tags: &[DnsFilterTag::Family],
                endpoints: &[
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Doh,
                        address: "https://doh.cleanbrowsing.org/doh/family-filter/",
                        bootstrap_ip: "185.228.168.168",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Dot,
                        address: "tls://family-filter-dns.cleanbrowsing.org",
                        bootstrap_ip: "185.228.168.168",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "185.228.168.168",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "185.228.169.168",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "2a0d:2a00:1::",
                        bootstrap_ip: "",
                        is_ipv6: true,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "2a0d:2a00:2::",
                        bootstrap_ip: "",
                        is_ipv6: true,
                    },
                ],
            },
            DnsPresetVariant {
                name: "Adult Filter",
                tags: &[DnsFilterTag::Family],
                endpoints: &[
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Doh,
                        address: "https://doh.cleanbrowsing.org/doh/adult-filter/",
                        bootstrap_ip: "185.228.168.10",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Dot,
                        address: "tls://adult-filter-dns.cleanbrowsing.org",
                        bootstrap_ip: "185.228.168.10",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "185.228.168.10",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "185.228.169.11",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "2a0d:2a00:1::1",
                        bootstrap_ip: "",
                        is_ipv6: true,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "2a0d:2a00:2::1",
                        bootstrap_ip: "",
                        is_ipv6: true,
                    },
                ],
            },
            DnsPresetVariant {
                name: "Security Filter",
                tags: &[DnsFilterTag::Security],
                endpoints: &[
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Doh,
                        address: "https://doh.cleanbrowsing.org/doh/security-filter/",
                        bootstrap_ip: "185.228.168.9",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Dot,
                        address: "tls://security-filter-dns.cleanbrowsing.org",
                        bootstrap_ip: "185.228.168.9",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "185.228.168.9",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "185.228.169.9",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "2a0d:2a00:1::2",
                        bootstrap_ip: "",
                        is_ipv6: true,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "2a0d:2a00:2::2",
                        bootstrap_ip: "",
                        is_ipv6: true,
                    },
                ],
            },
        ],
    },
    DnsPresetProvider {
        id: "comodo_secure_dns",
        name: "Comodo Secure DNS",
        category: DnsPresetCategory::Anycast,
        popular: false,
        china: false,
        region: "Global",
        keywords: "global anycast worldwide",
        variants: &[DnsPresetVariant {
            name: "",
            tags: &[],
            endpoints: &[
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Udp,
                    address: "8.26.56.26",
                    bootstrap_ip: "",
                    is_ipv6: false,
                },
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Udp,
                    address: "8.20.247.20",
                    bootstrap_ip: "",
                    is_ipv6: false,
                },
            ],
        }],
    },
    DnsPresetProvider {
        id: "comss_one_dns",
        name: "Comss.one DNS",
        category: DnsPresetCategory::Regional,
        popular: false,
        china: false,
        region: "RU",
        keywords: "russia ru",
        variants: &[
            DnsPresetVariant {
                name: "Geo-blocking bypass",
                tags: &[],
                endpoints: &[
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Doh,
                        address: "https://dns.comss.one/dns-query",
                        bootstrap_ip: "83.220.169.155",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Doq,
                        address: "quic://dns.comss.one",
                        bootstrap_ip: "83.220.169.155",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Dot,
                        address: "tls://dns.comss.one",
                        bootstrap_ip: "83.220.169.155",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "83.220.169.155",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "212.109.195.93",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                ],
            },
            DnsPresetVariant {
                name: "Geo-blocking bypass with ad filtering",
                tags: &[DnsFilterTag::AdBlock],
                endpoints: &[
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Doh,
                        address: "https://router.comss.one/dns-query",
                        bootstrap_ip: "195.133.25.16",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Doq,
                        address: "quic://router.comss.one",
                        bootstrap_ip: "195.133.25.16",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Dot,
                        address: "tls://router.comss.one",
                        bootstrap_ip: "195.133.25.16",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "195.133.25.16",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                ],
            },
        ],
    },
    DnsPresetProvider {
        id: "cz_nic_odvr",
        name: "CZ.NIC ODVR",
        category: DnsPresetCategory::Regional,
        popular: false,
        china: false,
        region: "CZ",
        keywords: "czech cz europe eu",
        variants: &[DnsPresetVariant {
            name: "",
            tags: &[],
            endpoints: &[
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Doh,
                    address: "https://odvr.nic.cz/doh",
                    bootstrap_ip: "193.17.47.1",
                    is_ipv6: false,
                },
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Dot,
                    address: "tls://odvr.nic.cz",
                    bootstrap_ip: "193.17.47.1",
                    is_ipv6: false,
                },
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Udp,
                    address: "193.17.47.1",
                    bootstrap_ip: "",
                    is_ipv6: false,
                },
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Udp,
                    address: "185.43.135.1",
                    bootstrap_ip: "",
                    is_ipv6: false,
                },
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Udp,
                    address: "2001:148f:ffff::1",
                    bootstrap_ip: "",
                    is_ipv6: true,
                },
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Udp,
                    address: "2001:148f:fffe::1",
                    bootstrap_ip: "",
                    is_ipv6: true,
                },
            ],
        }],
    },
    DnsPresetProvider {
        id: "decloudus_dns",
        name: "DeCloudUs DNS",
        category: DnsPresetCategory::Anycast,
        popular: false,
        china: false,
        region: "Global",
        keywords: "global anycast worldwide",
        variants: &[DnsPresetVariant {
            name: "",
            tags: &[],
            endpoints: &[
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Doh,
                    address: "https://dns.decloudus.com/dns-query",
                    bootstrap_ip: "",
                    is_ipv6: false,
                },
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Dot,
                    address: "tls://dns.decloudus.com",
                    bootstrap_ip: "",
                    is_ipv6: false,
                },
            ],
        }],
    },
    DnsPresetProvider {
        id: "digitale_gesellschaft_dns",
        name: "Digitale Gesellschaft DNS",
        category: DnsPresetCategory::Regional,
        popular: false,
        china: false,
        region: "CH",
        keywords: "switzerland swiss ch europe eu",
        variants: &[DnsPresetVariant {
            name: "",
            tags: &[],
            endpoints: &[
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Doh,
                    address: "https://dns.digitale-gesellschaft.ch/dns-query",
                    bootstrap_ip: "185.95.218.42",
                    is_ipv6: false,
                },
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Dot,
                    address: "tls://dns.digitale-gesellschaft.ch",
                    bootstrap_ip: "185.95.218.43",
                    is_ipv6: false,
                },
            ],
        }],
    },
    DnsPresetProvider {
        id: "dns_for_family",
        name: "DNS for Family",
        category: DnsPresetCategory::Regional,
        popular: false,
        china: false,
        region: "DE",
        keywords: "germany de europe eu",
        variants: &[DnsPresetVariant {
            name: "",
            tags: &[DnsFilterTag::Family],
            endpoints: &[
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Doh,
                    address: "https://dns-doh.dnsforfamily.com/dns-query",
                    bootstrap_ip: "94.130.180.225",
                    is_ipv6: false,
                },
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Dot,
                    address: "tls://dns-dot.dnsforfamily.com",
                    bootstrap_ip: "94.130.180.225",
                    is_ipv6: false,
                },
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Udp,
                    address: "94.130.180.225",
                    bootstrap_ip: "",
                    is_ipv6: false,
                },
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Udp,
                    address: "78.47.64.161",
                    bootstrap_ip: "",
                    is_ipv6: false,
                },
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Udp,
                    address: "2a01:4f8:1c0c:40db::1",
                    bootstrap_ip: "",
                    is_ipv6: true,
                },
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Udp,
                    address: "2a01:4f8:1c17:4df8::1",
                    bootstrap_ip: "",
                    is_ipv6: true,
                },
            ],
        }],
    },
    DnsPresetProvider {
        id: "dns_forge",
        name: "DNS Forge",
        category: DnsPresetCategory::Personal,
        popular: false,
        china: false,
        region: "DE",
        keywords: "germany de europe eu",
        variants: &[DnsPresetVariant {
            name: "",
            tags: &[],
            endpoints: &[
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Doh,
                    address: "https://dnsforge.de/dns-query",
                    bootstrap_ip: "176.9.93.198",
                    is_ipv6: false,
                },
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Dot,
                    address: "tls://dnsforge.de",
                    bootstrap_ip: "176.9.93.198",
                    is_ipv6: false,
                },
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Udp,
                    address: "176.9.93.198",
                    bootstrap_ip: "",
                    is_ipv6: false,
                },
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Udp,
                    address: "176.9.1.117",
                    bootstrap_ip: "",
                    is_ipv6: false,
                },
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Udp,
                    address: "2a01:4f8:151:34aa::198",
                    bootstrap_ip: "",
                    is_ipv6: true,
                },
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Udp,
                    address: "2a01:4f8:141:316d::117",
                    bootstrap_ip: "",
                    is_ipv6: true,
                },
            ],
        }],
    },
    DnsPresetProvider {
        id: "dns_privacy",
        name: "DNS Privacy",
        category: DnsPresetCategory::Anycast,
        popular: false,
        china: false,
        region: "Global",
        keywords: "global anycast worldwide",
        variants: &[
            DnsPresetVariant {
                name: "Stubby Developers",
                tags: &[DnsFilterTag::Privacy],
                endpoints: &[
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Dot,
                        address: "tls://getdnsapi.net",
                        bootstrap_ip: "185.49.141.37",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Dot,
                        address: "tls://dnsovertls.sinodun.com",
                        bootstrap_ip: "145.100.185.15",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Dot,
                        address: "tls://dnsovertls1.sinodun.com",
                        bootstrap_ip: "145.100.185.16",
                        is_ipv6: false,
                    },
                ],
            },
            DnsPresetVariant {
                name: "No-Logs Community Servers",
                tags: &[DnsFilterTag::Privacy],
                endpoints: &[
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Dot,
                        address: "tls://unicast.censurfridns.dk",
                        bootstrap_ip: "89.233.43.71",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Dot,
                        address: "tls://anycast.censurfridns.dk",
                        bootstrap_ip: "91.239.100.100",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Dot,
                        address: "tls://dns.cmrg.net",
                        bootstrap_ip: "199.58.81.218",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Dot,
                        address: "tls://dns.larsdebruin.net",
                        bootstrap_ip: "51.15.70.167",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Dot,
                        address: "tls://dns-tls.bitwiseshift.net",
                        bootstrap_ip: "81.187.221.24",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Dot,
                        address: "tls://ns1.dnsprivacy.at",
                        bootstrap_ip: "94.130.110.185",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Dot,
                        address: "tls://ns2.dnsprivacy.at",
                        bootstrap_ip: "94.130.110.178",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Dot,
                        address: "tls://dns.bitgeek.in",
                        bootstrap_ip: "139.59.51.46",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Dot,
                        address: "tls://dns.neutopia.org",
                        bootstrap_ip: "89.234.186.112",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Dot,
                        address: "tls://privacydns.go6lab.si",
                        bootstrap_ip: "2001:67c:27e4::35",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Dot,
                        address: "tls://dot.securedns.eu",
                        bootstrap_ip: "146.185.167.43",
                        is_ipv6: false,
                    },
                ],
            },
            DnsPresetVariant {
                name: "Minimal-Logging Servers",
                tags: &[DnsFilterTag::Privacy],
                endpoints: &[
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Dot,
                        address: "tls://dnsotls.lab.nic.cl",
                        bootstrap_ip: "200.1.123.46",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Dot,
                        address: "tls://tls-dns-u.odvr.dns-oarc.net",
                        bootstrap_ip: "184.105.193.78",
                        is_ipv6: false,
                    },
                ],
            },
        ],
    },
    DnsPresetProvider {
        id: "dns4eu",
        name: "DNS4EU",
        category: DnsPresetCategory::Regional,
        popular: false,
        china: false,
        region: "EU",
        keywords: "europe eu",
        variants: &[
            DnsPresetVariant {
                name: "Protective resolution",
                tags: &[DnsFilterTag::Security],
                endpoints: &[
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Doh,
                        address: "https://protective.joindns4.eu/dns-query",
                        bootstrap_ip: "86.54.11.1",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Dot,
                        address: "tls://protective.joindns4.eu",
                        bootstrap_ip: "86.54.11.1",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "86.54.11.1",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "86.54.11.201",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "2a13:1001::86:54:11:1",
                        bootstrap_ip: "",
                        is_ipv6: true,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "2a13:1001::86:54:11:201",
                        bootstrap_ip: "",
                        is_ipv6: true,
                    },
                ],
            },
            DnsPresetVariant {
                name: "Protective resolution with child protection",
                tags: &[DnsFilterTag::Family, DnsFilterTag::Security],
                endpoints: &[
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Doh,
                        address: "https://child.joindns4.eu/dns-query",
                        bootstrap_ip: "86.54.11.12",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Dot,
                        address: "tls://child.joindns4.eu",
                        bootstrap_ip: "86.54.11.12",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "86.54.11.12",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "86.54.11.212",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "2a13:1001::86:54:11:12",
                        bootstrap_ip: "",
                        is_ipv6: true,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "2a13:1001::86:54:11:212",
                        bootstrap_ip: "",
                        is_ipv6: true,
                    },
                ],
            },
            DnsPresetVariant {
                name: "Protective resolution with ad blocking",
                tags: &[DnsFilterTag::AdBlock, DnsFilterTag::Security],
                endpoints: &[
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Doh,
                        address: "https://noads.joindns4.eu/dns-query",
                        bootstrap_ip: "86.54.11.13",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Dot,
                        address: "tls://noads.joindns4.eu",
                        bootstrap_ip: "86.54.11.13",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "86.54.11.13",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "86.54.11.213",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "2a13:1001::86:54:11:13",
                        bootstrap_ip: "",
                        is_ipv6: true,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "2a13:1001::86:54:11:213",
                        bootstrap_ip: "",
                        is_ipv6: true,
                    },
                ],
            },
            DnsPresetVariant {
                name: "Protective resolution with child protection and ad blocking",
                tags: &[
                    DnsFilterTag::AdBlock,
                    DnsFilterTag::Family,
                    DnsFilterTag::Security,
                ],
                endpoints: &[
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Doh,
                        address: "https://child-noads.joindns4.eu/dns-query",
                        bootstrap_ip: "86.54.11.11",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Dot,
                        address: "tls://child-noads.joindns4.eu",
                        bootstrap_ip: "86.54.11.11",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "86.54.11.11",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "86.54.11.211",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "2a13:1001::86:54:11:11",
                        bootstrap_ip: "",
                        is_ipv6: true,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "2a13:1001::86:54:11:211",
                        bootstrap_ip: "",
                        is_ipv6: true,
                    },
                ],
            },
            DnsPresetVariant {
                name: "Unfiltered resolution",
                tags: &[DnsFilterTag::Unfiltered],
                endpoints: &[
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Doh,
                        address: "https://unfiltered.joindns4.eu/dns-query",
                        bootstrap_ip: "86.54.11.100",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Dot,
                        address: "tls://unfiltered.joindns4.eu",
                        bootstrap_ip: "86.54.11.100",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "86.54.11.100",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "86.54.11.200",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "2a13:1001::86:54:11:100",
                        bootstrap_ip: "",
                        is_ipv6: true,
                    },
                ],
            },
        ],
    },
    DnsPresetProvider {
        id: "dnsguard",
        name: "DNSGuard",
        category: DnsPresetCategory::Personal,
        popular: false,
        china: false,
        region: "Global",
        keywords: "global anycast worldwide",
        variants: &[DnsPresetVariant {
            name: "",
            tags: &[],
            endpoints: &[
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Doh,
                    address: "https://dns.dnsguard.pub/dns-query",
                    bootstrap_ip: "62.192.153.242",
                    is_ipv6: false,
                },
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Doq,
                    address: "quic://dns.dnsguard.pub",
                    bootstrap_ip: "62.192.153.242",
                    is_ipv6: false,
                },
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Dot,
                    address: "tls://dns.dnsguard.pub",
                    bootstrap_ip: "62.192.153.242",
                    is_ipv6: false,
                },
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Udp,
                    address: "62.192.153.242",
                    bootstrap_ip: "",
                    is_ipv6: false,
                },
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Udp,
                    address: "62.192.153.243",
                    bootstrap_ip: "",
                    is_ipv6: false,
                },
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Udp,
                    address: "2a0c:4ac1:29::2",
                    bootstrap_ip: "",
                    is_ipv6: true,
                },
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Udp,
                    address: "2a0c:4ac1:29::3",
                    bootstrap_ip: "",
                    is_ipv6: true,
                },
            ],
        }],
    },
    DnsPresetProvider {
        id: "dnswatchgo",
        name: "DNSWatchGO",
        category: DnsPresetCategory::Anycast,
        popular: false,
        china: false,
        region: "Global",
        keywords: "global anycast worldwide",
        variants: &[DnsPresetVariant {
            name: "",
            tags: &[],
            endpoints: &[
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Udp,
                    address: "54.174.40.213",
                    bootstrap_ip: "",
                    is_ipv6: false,
                },
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Udp,
                    address: "52.3.100.184",
                    bootstrap_ip: "",
                    is_ipv6: false,
                },
            ],
        }],
    },
    DnsPresetProvider {
        id: "dremaxx_dns",
        name: "Dremaxx DNS",
        category: DnsPresetCategory::Personal,
        popular: false,
        china: false,
        region: "Global",
        keywords: "global anycast worldwide",
        variants: &[
            DnsPresetVariant {
                name: "Unfiltered",
                tags: &[DnsFilterTag::Unfiltered],
                endpoints: &[
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Doh,
                        address: "https://open.dns.dremaxx.com/dns-query",
                        bootstrap_ip: "185.44.82.158",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Doh3,
                        address: "h3://open.dns.dremaxx.com/dns-query",
                        bootstrap_ip: "185.44.82.158",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Dot,
                        address: "tls://open.dns.dremaxx.com",
                        bootstrap_ip: "185.44.82.158",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "185.44.82.158",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "194.28.99.248",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "185.121.169.47",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "2a0c:9a40:e100::53",
                        bootstrap_ip: "",
                        is_ipv6: true,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "2a0c:9a40:e101::53",
                        bootstrap_ip: "",
                        is_ipv6: true,
                    },
                ],
            },
            DnsPresetVariant {
                name: "Adult content blocking",
                tags: &[DnsFilterTag::Family],
                endpoints: &[
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Doh,
                        address: "https://family.dns.dremaxx.com/dns-query",
                        bootstrap_ip: "185.44.82.150",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Doh3,
                        address: "h3://family.dns.dremaxx.com/dns-query",
                        bootstrap_ip: "185.44.82.150",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Dot,
                        address: "tls://family.dns.dremaxx.com",
                        bootstrap_ip: "185.44.82.150",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "185.44.82.150",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "62.3.50.42",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "185.121.169.45",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "2a0c:9a40:e100::f53",
                        bootstrap_ip: "",
                        is_ipv6: true,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "2a0c:9a40:e101::f53",
                        bootstrap_ip: "",
                        is_ipv6: true,
                    },
                ],
            },
        ],
    },
    DnsPresetProvider {
        id: "dyn_dns",
        name: "Dyn DNS",
        category: DnsPresetCategory::Anycast,
        popular: false,
        china: false,
        region: "Global",
        keywords: "global anycast worldwide",
        variants: &[DnsPresetVariant {
            name: "",
            tags: &[],
            endpoints: &[
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Udp,
                    address: "216.146.35.35",
                    bootstrap_ip: "",
                    is_ipv6: false,
                },
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Udp,
                    address: "216.146.36.36",
                    bootstrap_ip: "",
                    is_ipv6: false,
                },
            ],
        }],
    },
    DnsPresetProvider {
        id: "ffmuc_dns",
        name: "FFMUC DNS",
        category: DnsPresetCategory::Personal,
        popular: false,
        china: false,
        region: "DE",
        keywords: "germany de europe eu",
        variants: &[DnsPresetVariant {
            name: "",
            tags: &[],
            endpoints: &[
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Doh,
                    address: "https://doh.ffmuc.net/dns-query",
                    bootstrap_ip: "",
                    is_ipv6: false,
                },
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Doh3,
                    address: "h3://doh.ffmuc.net/dns-query",
                    bootstrap_ip: "",
                    is_ipv6: false,
                },
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Doq,
                    address: "quic://doq.ffmuc.net",
                    bootstrap_ip: "",
                    is_ipv6: false,
                },
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Dot,
                    address: "tls://dot.ffmuc.net",
                    bootstrap_ip: "",
                    is_ipv6: false,
                },
            ],
        }],
    },
    DnsPresetProvider {
        id: "freenom_world",
        name: "Freenom World",
        category: DnsPresetCategory::Anycast,
        popular: false,
        china: false,
        region: "Global",
        keywords: "global anycast worldwide",
        variants: &[DnsPresetVariant {
            name: "",
            tags: &[],
            endpoints: &[
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Udp,
                    address: "80.80.80.80",
                    bootstrap_ip: "",
                    is_ipv6: false,
                },
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Udp,
                    address: "80.80.81.81",
                    bootstrap_ip: "",
                    is_ipv6: false,
                },
            ],
        }],
    },
    DnsPresetProvider {
        id: "hagezi_dns",
        name: "HaGeZi DNS",
        category: DnsPresetCategory::Personal,
        popular: false,
        china: false,
        region: "DE/FI",
        keywords: "germany finland de fi europe eu",
        variants: &[
            DnsPresetVariant {
                name: "Germany, Falkenstein",
                tags: &[DnsFilterTag::AdBlock],
                endpoints: &[
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Doh,
                        address: "https://root.hagezi.org/dns-query",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Doq,
                        address: "quic://root.hagezi.org",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Dot,
                        address: "tls://root.hagezi.org",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                ],
            },
            DnsPresetVariant {
                name: "Germany, Nuremberg",
                tags: &[DnsFilterTag::AdBlock],
                endpoints: &[
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Doh,
                        address: "https://wurzn.hagezi.org/dns-query",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Doq,
                        address: "quic://wurzn.hagezi.org",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Dot,
                        address: "tls://wurzn.hagezi.org",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                ],
            },
            DnsPresetVariant {
                name: "Finland, Helsinki",
                tags: &[DnsFilterTag::AdBlock],
                endpoints: &[
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Doh,
                        address: "https://juuri.hagezi.org/dns-query",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Doq,
                        address: "quic://juuri.hagezi.org",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Dot,
                        address: "tls://juuri.hagezi.org",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                ],
            },
        ],
    },
    DnsPresetProvider {
        id: "hurricane_electric_public_recursor",
        name: "Hurricane Electric Public Recursor",
        category: DnsPresetCategory::Anycast,
        popular: false,
        china: false,
        region: "Global",
        keywords: "global anycast worldwide",
        variants: &[DnsPresetVariant {
            name: "",
            tags: &[DnsFilterTag::AdBlock],
            endpoints: &[
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Doh,
                    address: "https://ordns.he.net/dns-query",
                    bootstrap_ip: "74.82.42.42",
                    is_ipv6: false,
                },
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Dot,
                    address: "tls://ordns.he.net",
                    bootstrap_ip: "74.82.42.42",
                    is_ipv6: false,
                },
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Udp,
                    address: "74.82.42.42",
                    bootstrap_ip: "",
                    is_ipv6: false,
                },
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Udp,
                    address: "2001:470:20::2",
                    bootstrap_ip: "",
                    is_ipv6: true,
                },
            ],
        }],
    },
    DnsPresetProvider {
        id: "ibksturm_dns",
        name: "ibksturm DNS",
        category: DnsPresetCategory::Personal,
        popular: false,
        china: false,
        region: "CH",
        keywords: "switzerland swiss ch europe eu",
        variants: &[DnsPresetVariant {
            name: "",
            tags: &[],
            endpoints: &[
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Doh,
                    address: "https://ibksturm.synology.me/dns-query",
                    bootstrap_ip: "213.196.191.96",
                    is_ipv6: false,
                },
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Doq,
                    address: "quic://ibksturm.synology.me",
                    bootstrap_ip: "213.196.191.96",
                    is_ipv6: false,
                },
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Dot,
                    address: "tls://ibksturm.synology.me",
                    bootstrap_ip: "213.196.191.96",
                    is_ipv6: false,
                },
            ],
        }],
    },
    DnsPresetProvider {
        id: "iij_jp_dns",
        name: "IIJ.JP DNS",
        category: DnsPresetCategory::Regional,
        popular: false,
        china: false,
        region: "JP",
        keywords: "japan jp asia",
        variants: &[DnsPresetVariant {
            name: "",
            tags: &[],
            endpoints: &[
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Doh,
                    address: "https://public.dns.iij.jp/dns-query",
                    bootstrap_ip: "",
                    is_ipv6: false,
                },
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Dot,
                    address: "tls://public.dns.iij.jp",
                    bootstrap_ip: "",
                    is_ipv6: false,
                },
            ],
        }],
    },
    DnsPresetProvider {
        id: "jupitrdns",
        name: "JupitrDNS",
        category: DnsPresetCategory::Regional,
        popular: false,
        china: false,
        region: "SG",
        keywords: "singapore sg asia",
        variants: &[DnsPresetVariant {
            name: "",
            tags: &[],
            endpoints: &[
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Doh,
                    address: "https://dns.jupitrdns.com/dns-query",
                    bootstrap_ip: "155.248.232.226",
                    is_ipv6: false,
                },
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Doq,
                    address: "quic://dns.jupitrdns.com",
                    bootstrap_ip: "155.248.232.226",
                    is_ipv6: false,
                },
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Dot,
                    address: "tls://dns.jupitrdns.com",
                    bootstrap_ip: "155.248.232.226",
                    is_ipv6: false,
                },
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Udp,
                    address: "155.248.232.226",
                    bootstrap_ip: "",
                    is_ipv6: false,
                },
            ],
        }],
    },
    DnsPresetProvider {
        id: "libredns",
        name: "LibreDNS",
        category: DnsPresetCategory::Regional,
        popular: false,
        china: false,
        region: "GR",
        keywords: "greece gr europe eu",
        variants: &[DnsPresetVariant {
            name: "",
            tags: &[DnsFilterTag::Privacy],
            endpoints: &[
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Doh,
                    address: "https://doh.libredns.gr/dns-query",
                    bootstrap_ip: "88.198.92.222",
                    is_ipv6: false,
                },
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Doh,
                    address: "https://doh.libredns.gr/ads",
                    bootstrap_ip: "88.198.92.222",
                    is_ipv6: false,
                },
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Dot,
                    address: "tls://dot.libredns.gr",
                    bootstrap_ip: "116.202.176.26",
                    is_ipv6: false,
                },
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Udp,
                    address: "88.198.92.222",
                    bootstrap_ip: "",
                    is_ipv6: false,
                },
            ],
        }],
    },
    DnsPresetProvider {
        id: "marbled_fennec",
        name: "Marbled Fennec",
        category: DnsPresetCategory::Personal,
        popular: false,
        china: false,
        region: "Global",
        keywords: "global anycast worldwide",
        variants: &[DnsPresetVariant {
            name: "",
            tags: &[],
            endpoints: &[
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Doh,
                    address: "https://dns.marbledfennec.net/dns-query",
                    bootstrap_ip: "",
                    is_ipv6: false,
                },
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Dot,
                    address: "tls://dns.marbledfennec.net",
                    bootstrap_ip: "",
                    is_ipv6: false,
                },
            ],
        }],
    },
    DnsPresetProvider {
        id: "nawala_childprotection_dns",
        name: "Nawala Childprotection DNS",
        category: DnsPresetCategory::Anycast,
        popular: false,
        china: false,
        region: "Global",
        keywords: "global anycast worldwide",
        variants: &[DnsPresetVariant {
            name: "",
            tags: &[DnsFilterTag::Family],
            endpoints: &[
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Udp,
                    address: "180.131.144.144",
                    bootstrap_ip: "",
                    is_ipv6: false,
                },
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Udp,
                    address: "180.131.145.145",
                    bootstrap_ip: "",
                    is_ipv6: false,
                },
            ],
        }],
    },
    DnsPresetProvider {
        id: "neustar_recursive_dns",
        name: "Neustar Recursive DNS",
        category: DnsPresetCategory::Anycast,
        popular: false,
        china: false,
        region: "Global",
        keywords: "global anycast worldwide",
        variants: &[
            DnsPresetVariant {
                name: "Reliability & Performance 1",
                tags: &[],
                endpoints: &[
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "156.154.70.1",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "156.154.71.1",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "2610:a1:1018::1",
                        bootstrap_ip: "",
                        is_ipv6: true,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "2610:a1:1019::1",
                        bootstrap_ip: "",
                        is_ipv6: true,
                    },
                ],
            },
            DnsPresetVariant {
                name: "Reliability & Performance 2",
                tags: &[],
                endpoints: &[
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "156.154.70.5",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "156.154.71.5",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "2610:a1:1018::5",
                        bootstrap_ip: "",
                        is_ipv6: true,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "2610:a1:1019::5",
                        bootstrap_ip: "",
                        is_ipv6: true,
                    },
                ],
            },
            DnsPresetVariant {
                name: "Threat Protection",
                tags: &[DnsFilterTag::Security],
                endpoints: &[
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "156.154.70.2",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "156.154.71.2",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "2610:a1:1018::2",
                        bootstrap_ip: "",
                        is_ipv6: true,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "2610:a1:1019::2",
                        bootstrap_ip: "",
                        is_ipv6: true,
                    },
                ],
            },
            DnsPresetVariant {
                name: "Family Protection",
                tags: &[DnsFilterTag::Family],
                endpoints: &[
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "156.154.70.3",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "156.154.71.3",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "2610:a1:1018::3",
                        bootstrap_ip: "",
                        is_ipv6: true,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "2610:a1:1019::3",
                        bootstrap_ip: "",
                        is_ipv6: true,
                    },
                ],
            },
            DnsPresetVariant {
                name: "Business Security",
                tags: &[DnsFilterTag::Security],
                endpoints: &[
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "156.154.70.4",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "156.154.71.4",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "2610:a1:1018::4",
                        bootstrap_ip: "",
                        is_ipv6: true,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "2610:a1:1019::4",
                        bootstrap_ip: "",
                        is_ipv6: true,
                    },
                ],
            },
        ],
    },
    DnsPresetProvider {
        id: "nwps_fi_dns",
        name: "NWPS.fi DNS",
        category: DnsPresetCategory::Personal,
        popular: false,
        china: false,
        region: "FI",
        keywords: "finland fi europe eu",
        variants: &[
            DnsPresetVariant {
                name: "Standard",
                tags: &[DnsFilterTag::Unfiltered],
                endpoints: &[
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Doh,
                        address: "https://public.ns.nwps.fi/dns-query",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Dot,
                        address: "tls://public.ns.nwps.fi",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                ],
            },
            DnsPresetVariant {
                name: "Kids",
                tags: &[DnsFilterTag::Family],
                endpoints: &[
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Doh,
                        address: "https://kids.ns.nwps.fi/dns-query",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Dot,
                        address: "tls://kids.ns.nwps.fi",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                ],
            },
        ],
    },
    DnsPresetProvider {
        id: "onedns",
        name: "OneDNS",
        category: DnsPresetCategory::Regional,
        popular: false,
        china: true,
        region: "CN",
        keywords: "china mainland cn threatbook onedns",
        variants: &[
            DnsPresetVariant {
                name: "Pure Edition",
                tags: &[DnsFilterTag::Unfiltered],
                endpoints: &[
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Doh,
                        address: "https://doh-pure.onedns.net/dns-query",
                        bootstrap_ip: "117.50.10.10",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Dot,
                        address: "tls://dot-pure.onedns.net",
                        bootstrap_ip: "117.50.10.10",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "117.50.10.10",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "52.80.52.52",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "2400:7fc0:849e:200::8",
                        bootstrap_ip: "",
                        is_ipv6: true,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "2404:c2c0:85d8:901::8",
                        bootstrap_ip: "",
                        is_ipv6: true,
                    },
                ],
            },
            DnsPresetVariant {
                name: "Block Edition",
                tags: &[DnsFilterTag::AdBlock],
                endpoints: &[
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Doh,
                        address: "https://doh.onedns.net/dns-query",
                        bootstrap_ip: "52.80.66.66",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Dot,
                        address: "tls://dot.onedns.net",
                        bootstrap_ip: "52.80.66.66",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "52.80.66.66",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "117.50.22.22",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "2400:7fc0:849e:200::4",
                        bootstrap_ip: "",
                        is_ipv6: true,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "2404:c2c0:85d8:901::4",
                        bootstrap_ip: "",
                        is_ipv6: true,
                    },
                ],
            },
            DnsPresetVariant {
                name: "Family Edition",
                tags: &[DnsFilterTag::Family],
                endpoints: &[
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "117.50.60.30",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "52.80.60.30",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                ],
            },
        ],
    },
    DnsPresetProvider {
        id: "openbld_net_dns",
        name: "OpenBLD.net DNS",
        category: DnsPresetCategory::Anycast,
        popular: false,
        china: false,
        region: "Global",
        keywords: "global anycast worldwide",
        variants: &[
            DnsPresetVariant {
                name: "Adaptive Filtering (ADA)",
                tags: &[DnsFilterTag::AdBlock],
                endpoints: &[
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Doh,
                        address: "https://ada.openbld.net/dns-query",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Dot,
                        address: "tls://ada.openbld.net",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                ],
            },
            DnsPresetVariant {
                name: "Strict Filtering (RIC)",
                tags: &[DnsFilterTag::AdBlock],
                endpoints: &[
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Doh,
                        address: "https://ric.openbld.net/dns-query",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Dot,
                        address: "tls://ric.openbld.net",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                ],
            },
        ],
    },
    DnsPresetProvider {
        id: "opennic_dns",
        name: "OpenNIC DNS",
        category: DnsPresetCategory::Regional,
        popular: false,
        china: false,
        region: "EU",
        keywords: "europe eu",
        variants: &[DnsPresetVariant {
            name: "",
            tags: &[],
            endpoints: &[
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Udp,
                    address: "217.160.70.42",
                    bootstrap_ip: "",
                    is_ipv6: false,
                },
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Udp,
                    address: "2001:8d8:1801:86e7::1",
                    bootstrap_ip: "",
                    is_ipv6: true,
                },
            ],
        }],
    },
    DnsPresetProvider {
        id: "oszx_dns",
        name: "OSZX DNS",
        category: DnsPresetCategory::Personal,
        popular: false,
        china: false,
        region: "Global",
        keywords: "global anycast worldwide",
        variants: &[
            DnsPresetVariant {
                name: "OSZX DNS",
                tags: &[],
                endpoints: &[
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Doh,
                        address: "https://dns.oszx.co/dns-query",
                        bootstrap_ip: "51.38.83.141",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Dot,
                        address: "tls://dns.oszx.co",
                        bootstrap_ip: "51.38.83.141",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "51.38.83.141",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "2001:41d0:801:2000::d64",
                        bootstrap_ip: "",
                        is_ipv6: true,
                    },
                ],
            },
            DnsPresetVariant {
                name: "PumpleX",
                tags: &[],
                endpoints: &[
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Doh,
                        address: "https://dns.pumplex.com/dns-query",
                        bootstrap_ip: "51.38.82.198",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Dot,
                        address: "tls://dns.pumplex.com",
                        bootstrap_ip: "51.38.82.198",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "51.38.82.198",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "2001:41d0:801:2000::1b28",
                        bootstrap_ip: "",
                        is_ipv6: true,
                    },
                ],
            },
        ],
    },
    DnsPresetProvider {
        id: "privacy_first_dns",
        name: "Privacy-First DNS",
        category: DnsPresetCategory::Personal,
        popular: false,
        china: false,
        region: "SG/JP",
        keywords: "singapore japan sg jp asia",
        variants: &[
            DnsPresetVariant {
                name: "Singapore DNS Server",
                tags: &[DnsFilterTag::Privacy],
                endpoints: &[
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Doh,
                        address: "https://doh.tiarap.org/dns-query",
                        bootstrap_ip: "174.138.21.128",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Doh,
                        address: "https://doh.tiar.app/dns-query",
                        bootstrap_ip: "174.138.21.128",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Doq,
                        address: "quic://doh.tiar.app",
                        bootstrap_ip: "174.138.21.128",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Dot,
                        address: "tls://dot.tiar.app",
                        bootstrap_ip: "174.138.21.128",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "174.138.21.128",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "2400:6180:0:d0::5f6e:4001",
                        bootstrap_ip: "",
                        is_ipv6: true,
                    },
                ],
            },
            DnsPresetVariant {
                name: "Japan DNS Server",
                tags: &[DnsFilterTag::Privacy],
                endpoints: &[
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Doh,
                        address: "https://jp.tiarap.org/dns-query",
                        bootstrap_ip: "172.104.93.80",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Doh,
                        address: "https://jp.tiar.app/dns-query",
                        bootstrap_ip: "172.104.93.80",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Dot,
                        address: "tls://jp.tiar.app",
                        bootstrap_ip: "172.104.93.80",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "172.104.93.80",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "2400:8902::f03c:91ff:feda:c514",
                        bootstrap_ip: "",
                        is_ipv6: true,
                    },
                ],
            },
        ],
    },
    DnsPresetProvider {
        id: "quad101",
        name: "Quad101",
        category: DnsPresetCategory::Regional,
        popular: false,
        china: true,
        region: "TW",
        keywords: "taiwan tw twnic quad101",
        variants: &[DnsPresetVariant {
            name: "",
            tags: &[],
            endpoints: &[
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Dot,
                    address: "tls://101.101.101.101",
                    bootstrap_ip: "101.101.101.101",
                    is_ipv6: false,
                },
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Udp,
                    address: "101.101.101.101",
                    bootstrap_ip: "",
                    is_ipv6: false,
                },
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Udp,
                    address: "101.102.103.104",
                    bootstrap_ip: "",
                    is_ipv6: false,
                },
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Udp,
                    address: "2001:de4::101",
                    bootstrap_ip: "",
                    is_ipv6: true,
                },
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Udp,
                    address: "2001:de4::102",
                    bootstrap_ip: "",
                    is_ipv6: true,
                },
            ],
        }],
    },
    DnsPresetProvider {
        id: "rethinkdns",
        name: "RethinkDNS",
        category: DnsPresetCategory::Anycast,
        popular: false,
        china: false,
        region: "Global",
        keywords: "global anycast worldwide",
        variants: &[DnsPresetVariant {
            name: "Unfiltered",
            tags: &[DnsFilterTag::Unfiltered],
            endpoints: &[
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Doh,
                    address: "https://basic.rethinkdns.com/",
                    bootstrap_ip: "",
                    is_ipv6: false,
                },
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Dot,
                    address: "tls://max.rethinkdns.com",
                    bootstrap_ip: "",
                    is_ipv6: false,
                },
            ],
        }],
    },
    DnsPresetProvider {
        id: "safe_dns",
        name: "Safe DNS",
        category: DnsPresetCategory::Anycast,
        popular: false,
        china: false,
        region: "Global",
        keywords: "global anycast worldwide",
        variants: &[DnsPresetVariant {
            name: "",
            tags: &[DnsFilterTag::Security],
            endpoints: &[
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Udp,
                    address: "195.46.39.39",
                    bootstrap_ip: "",
                    is_ipv6: false,
                },
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Udp,
                    address: "195.46.39.40",
                    bootstrap_ip: "",
                    is_ipv6: false,
                },
            ],
        }],
    },
    DnsPresetProvider {
        id: "safe_surfer",
        name: "Safe Surfer",
        category: DnsPresetCategory::Anycast,
        popular: false,
        china: false,
        region: "Global",
        keywords: "global anycast worldwide",
        variants: &[DnsPresetVariant {
            name: "",
            tags: &[DnsFilterTag::Security],
            endpoints: &[
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Udp,
                    address: "104.155.237.225",
                    bootstrap_ip: "",
                    is_ipv6: false,
                },
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Udp,
                    address: "104.197.28.121",
                    bootstrap_ip: "",
                    is_ipv6: false,
                },
            ],
        }],
    },
    DnsPresetProvider {
        id: "seby_dns",
        name: "Seby DNS",
        category: DnsPresetCategory::Personal,
        popular: false,
        china: false,
        region: "AU",
        keywords: "australia au",
        variants: &[DnsPresetVariant {
            name: "DNS Server 1",
            tags: &[],
            endpoints: &[
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Dot,
                    address: "tls://dot.seby.io",
                    bootstrap_ip: "45.76.113.31",
                    is_ipv6: false,
                },
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Udp,
                    address: "45.76.113.31",
                    bootstrap_ip: "",
                    is_ipv6: false,
                },
            ],
        }],
    },
    DnsPresetProvider {
        id: "skydns_ru",
        name: "SkyDNS RU",
        category: DnsPresetCategory::Regional,
        popular: false,
        china: false,
        region: "RU",
        keywords: "russia ru",
        variants: &[DnsPresetVariant {
            name: "",
            tags: &[],
            endpoints: &[DnsPresetEndpoint {
                protocol: DnsProtocol::Udp,
                address: "193.58.251.251",
                bootstrap_ip: "",
                is_ipv6: false,
            }],
        }],
    },
    DnsPresetProvider {
        id: "surfshark_dns",
        name: "Surfshark DNS",
        category: DnsPresetCategory::Anycast,
        popular: false,
        china: false,
        region: "Global",
        keywords: "global anycast worldwide",
        variants: &[DnsPresetVariant {
            name: "",
            tags: &[DnsFilterTag::Privacy],
            endpoints: &[
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Doh,
                    address: "https://dns.surfsharkdns.com/dns-query",
                    bootstrap_ip: "194.169.169.169",
                    is_ipv6: false,
                },
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Doq,
                    address: "quic://dns.surfsharkdns.com",
                    bootstrap_ip: "194.169.169.169",
                    is_ipv6: false,
                },
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Dot,
                    address: "tls://dns.surfsharkdns.com",
                    bootstrap_ip: "194.169.169.169",
                    is_ipv6: false,
                },
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Udp,
                    address: "194.169.169.169",
                    bootstrap_ip: "",
                    is_ipv6: false,
                },
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Udp,
                    address: "2a09:a707:169::",
                    bootstrap_ip: "",
                    is_ipv6: true,
                },
            ],
        }],
    },
    DnsPresetProvider {
        id: "switch_dns",
        name: "SWITCH DNS",
        category: DnsPresetCategory::Regional,
        popular: false,
        china: false,
        region: "CH",
        keywords: "switzerland swiss ch europe eu",
        variants: &[DnsPresetVariant {
            name: "",
            tags: &[],
            endpoints: &[
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Doh,
                    address: "https://dns.switch.ch/dns-query",
                    bootstrap_ip: "130.59.31.248",
                    is_ipv6: false,
                },
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Dot,
                    address: "tls://dns.switch.ch",
                    bootstrap_ip: "130.59.31.248",
                    is_ipv6: false,
                },
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Udp,
                    address: "130.59.31.248",
                    bootstrap_ip: "",
                    is_ipv6: false,
                },
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Udp,
                    address: "2001:620:0:ff::2",
                    bootstrap_ip: "",
                    is_ipv6: true,
                },
            ],
        }],
    },
    DnsPresetProvider {
        id: "uk_dns_privacy_project",
        name: "UK DNS Privacy Project",
        category: DnsPresetCategory::Regional,
        popular: false,
        china: false,
        region: "UK",
        keywords: "uk united kingdom britain europe",
        variants: &[DnsPresetVariant {
            name: "",
            tags: &[DnsFilterTag::Privacy],
            endpoints: &[
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Doh,
                    address: "https://resolver.dnsprivacy.org.uk/dns-query",
                    bootstrap_ip: "209.250.227.42",
                    is_ipv6: false,
                },
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Dot,
                    address: "tls://resolver.dnsprivacy.org.uk",
                    bootstrap_ip: "209.250.227.42",
                    is_ipv6: false,
                },
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Udp,
                    address: "209.250.227.42",
                    bootstrap_ip: "",
                    is_ipv6: false,
                },
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Udp,
                    address: "64.176.190.82",
                    bootstrap_ip: "",
                    is_ipv6: false,
                },
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Udp,
                    address: "2001:19f0:7400:13c7:5400:05ff:fe40:d1ad",
                    bootstrap_ip: "",
                    is_ipv6: true,
                },
            ],
        }],
    },
    DnsPresetProvider {
        id: "v_recipes_dns_former_0ms_dev",
        name: "v.recipes DNS (former 0ms.dev)",
        category: DnsPresetCategory::Anycast,
        popular: false,
        china: false,
        region: "Global",
        keywords: "global anycast worldwide",
        variants: &[DnsPresetVariant {
            name: "",
            tags: &[],
            endpoints: &[DnsPresetEndpoint {
                protocol: DnsProtocol::Doh,
                address: "https://v.recipes/dns-query",
                bootstrap_ip: "",
                is_ipv6: false,
            }],
        }],
    },
    DnsPresetProvider {
        id: "verisign_public_dns",
        name: "Verisign Public DNS",
        category: DnsPresetCategory::Anycast,
        popular: false,
        china: false,
        region: "Global",
        keywords: "global anycast worldwide",
        variants: &[DnsPresetVariant {
            name: "",
            tags: &[],
            endpoints: &[
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Udp,
                    address: "64.6.64.6",
                    bootstrap_ip: "",
                    is_ipv6: false,
                },
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Udp,
                    address: "64.6.65.6",
                    bootstrap_ip: "",
                    is_ipv6: false,
                },
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Udp,
                    address: "2620:74:1b::1:1",
                    bootstrap_ip: "",
                    is_ipv6: true,
                },
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Udp,
                    address: "2620:74:1c::2:2",
                    bootstrap_ip: "",
                    is_ipv6: true,
                },
            ],
        }],
    },
    DnsPresetProvider {
        id: "wikimedia_dns",
        name: "Wikimedia DNS",
        category: DnsPresetCategory::Anycast,
        popular: false,
        china: false,
        region: "Global",
        keywords: "global anycast worldwide wikipedia wikimedia no-logs",
        variants: &[DnsPresetVariant {
            name: "",
            tags: &[DnsFilterTag::Privacy],
            endpoints: &[
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Doh,
                    address: "https://wikimedia-dns.org/dns-query",
                    bootstrap_ip: "185.71.138.138",
                    is_ipv6: false,
                },
                DnsPresetEndpoint {
                    protocol: DnsProtocol::Dot,
                    address: "tls://wikimedia-dns.org",
                    bootstrap_ip: "185.71.138.138",
                    is_ipv6: false,
                },
            ],
        }],
    },
    DnsPresetProvider {
        id: "xstl_dns",
        name: "Xstl DNS",
        category: DnsPresetCategory::Regional,
        popular: false,
        china: false,
        region: "KR",
        keywords: "korea south korea kr asia",
        variants: &[
            DnsPresetVariant {
                name: "SK Broadband",
                tags: &[],
                endpoints: &[
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Doh,
                        address: "https://dns.seia.io/dns-query",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Dot,
                        address: "tls://dns.seia.io",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                ],
            },
            DnsPresetVariant {
                name: "Oracle Cloud South Korea",
                tags: &[],
                endpoints: &[
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Doh,
                        address: "https://secondary.dns.seia.io/dns-query",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Dot,
                        address: "tls://secondary.dns.seia.io",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                ],
            },
        ],
    },
    DnsPresetProvider {
        id: "yandex_dns",
        name: "Yandex DNS",
        category: DnsPresetCategory::Regional,
        popular: false,
        china: false,
        region: "RU",
        keywords: "russia ru",
        variants: &[
            DnsPresetVariant {
                name: "Basic",
                tags: &[DnsFilterTag::Unfiltered],
                endpoints: &[
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Doh,
                        address: "https://common.dot.dns.yandex.net/dns-query",
                        bootstrap_ip: "77.88.8.8",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Dot,
                        address: "tls://common.dot.dns.yandex.net",
                        bootstrap_ip: "77.88.8.8",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "77.88.8.8",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "77.88.8.1",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "2a02:6b8::feed:0ff",
                        bootstrap_ip: "",
                        is_ipv6: true,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "2a02:6b8:0:1::feed:0ff",
                        bootstrap_ip: "",
                        is_ipv6: true,
                    },
                ],
            },
            DnsPresetVariant {
                name: "Safe",
                tags: &[DnsFilterTag::Security],
                endpoints: &[
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Doh,
                        address: "https://safe.dot.dns.yandex.net/dns-query",
                        bootstrap_ip: "77.88.8.88",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Dot,
                        address: "tls://safe.dot.dns.yandex.net",
                        bootstrap_ip: "77.88.8.88",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "77.88.8.88",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "77.88.8.2",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "2a02:6b8::feed:bad",
                        bootstrap_ip: "",
                        is_ipv6: true,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "2a02:6b8:0:1::feed:bad",
                        bootstrap_ip: "",
                        is_ipv6: true,
                    },
                ],
            },
            DnsPresetVariant {
                name: "Family",
                tags: &[DnsFilterTag::Family],
                endpoints: &[
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Doh,
                        address: "https://family.dot.dns.yandex.net/dns-query",
                        bootstrap_ip: "77.88.8.3",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Dot,
                        address: "tls://family.dot.dns.yandex.net",
                        bootstrap_ip: "77.88.8.3",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "77.88.8.3",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "77.88.8.7",
                        bootstrap_ip: "",
                        is_ipv6: false,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "2a02:6b8::feed:a11",
                        bootstrap_ip: "",
                        is_ipv6: true,
                    },
                    DnsPresetEndpoint {
                        protocol: DnsProtocol::Udp,
                        address: "2a02:6b8:0:1::feed:a11",
                        bootstrap_ip: "",
                        is_ipv6: true,
                    },
                ],
            },
        ],
    },
];

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;
    use crate::dns::parse_dns_server;
    use crate::model::DnsServer;

    #[test]
    fn all_catalog_preset_endpoints_parse_cleanly_and_match_protocol() {
        let mut seen_ids = HashSet::new();
        let mut endpoint_count = 0usize;

        for provider in DNS_PRESET_PROVIDERS {
            assert!(
                seen_ids.insert(provider.id),
                "duplicate DNS preset provider id: {}",
                provider.id
            );
            assert!(
                !provider.variants.is_empty(),
                "provider {} must have at least one variant",
                provider.id
            );
            for variant in provider.variants {
                assert!(
                    !variant.endpoints.is_empty(),
                    "variant {}:{} must have at least one endpoint",
                    provider.id,
                    variant.name
                );
                for ep in variant.endpoints {
                    assert!(
                        !ep.address.contains("sm2.doh.pub"),
                        "SM2-only endpoint must be excluded: {}",
                        ep.address
                    );
                    let parsed =
                        parse_dns_server(&DnsServer::with_bootstrap(ep.address, ep.bootstrap_ip))
                            .unwrap_or_else(|err| {
                                panic!(
                                    "catalog endpoint {} ({}) failed to parse: {err}",
                                    ep.address, provider.name
                                )
                            });
                    assert_eq!(
                        parsed.protocol, ep.protocol,
                        "protocol mismatch for {} ({})",
                        ep.address, provider.name
                    );
                    endpoint_count += 1;
                }
            }
        }

        assert_eq!(DNS_PRESET_PROVIDERS.len(), 67);
        assert!(
            endpoint_count >= 450,
            "expected >= 450 endpoints, got {endpoint_count}"
        );
    }

    #[test]
    fn category_counts_and_protocol_filters_work() {
        assert_eq!(
            count_providers_in_category(DnsPresetFilterCategory::All, DnsPresetProtocolFilter::All),
            DNS_PRESET_PROVIDERS.len()
        );
        assert_eq!(
            count_providers_in_category(
                DnsPresetFilterCategory::Popular,
                DnsPresetProtocolFilter::All
            ),
            10
        );
        assert_eq!(
            count_providers_in_category(
                DnsPresetFilterCategory::China,
                DnsPresetProtocolFilter::All
            ),
            8
        );
        assert_eq!(
            count_providers_in_category(
                DnsPresetFilterCategory::Anycast,
                DnsPresetProtocolFilter::All
            ),
            31
        );
        assert_eq!(
            count_providers_in_category(
                DnsPresetFilterCategory::Regional,
                DnsPresetProtocolFilter::All
            ),
            21
        );
        assert_eq!(
            count_providers_in_category(
                DnsPresetFilterCategory::Personal,
                DnsPresetProtocolFilter::All
            ),
            15
        );

        let doq_only = filter_preset_providers(
            DnsPresetFilterCategory::All,
            DnsPresetProtocolFilter::Doq,
            "",
        );
        assert!(!doq_only.is_empty());
        for p in &doq_only {
            for v in &p.variants {
                assert!(v.endpoints.iter().all(|e| e.protocol == DnsProtocol::Doq));
            }
        }
    }

    #[test]
    fn query_searches_across_all_categories() {
        // Even when filtered to Popular, searching a regional/personal provider finds it.
        let found = filter_preset_providers(
            DnsPresetFilterCategory::Popular,
            DnsPresetProtocolFilter::All,
            "quad101",
        );
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].provider.name, "Quad101");

        // Searching by IP finds the matching endpoint.
        let by_ip = filter_preset_providers(
            DnsPresetFilterCategory::Personal,
            DnsPresetProtocolFilter::All,
            "223.5.5.5",
        );
        assert!(by_ip.iter().any(|p| p.provider.name == "Ali DNS"));
    }
}
