use std::borrow::Cow;
use std::collections::HashSet;

use reqwest::header::{HeaderMap, HeaderName, STRICT_TRANSPORT_SECURITY};
use url::{Host, Url};

const DIAGNOSTIC_HEADERS: &[(&str, &str)] = &[
    ("cache-status", "Cache-Status"),
    ("age", "Age"),
    ("cache-control", "Cache-Control"),
    ("via", "Via"),
    ("server-timing", "Server-Timing"),
    ("x-request-id", "X-Request-ID"),
    ("retry-after", "Retry-After"),
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResponseDiagnostics {
    pub hsts: HstsInfo,
    pub tls_verification_disabled: bool,
    /// Selected response declarations, in display order. Repeated fields keep separate values.
    pub headers: Vec<(&'static str, String)>,
}

impl ResponseDiagnostics {
    pub(crate) fn from_headers(url: &Url, headers: &HeaderMap, verify_tls: bool) -> Self {
        let hsts = HstsInfo::from_headers(url, headers);
        let tls_verification_disabled = url.scheme() == "https" && !verify_tls;
        let headers = DIAGNOSTIC_HEADERS
            .iter()
            .flat_map(|&(name, label)| {
                headers.get_all(name).iter().map(move |value| {
                    (
                        label,
                        String::from_utf8_lossy(value.as_bytes()).into_owned(),
                    )
                })
            })
            .collect();
        Self {
            hsts,
            tls_verification_disabled,
            headers,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HstsInfo {
    pub status: HstsStatus,
    /// The first field is the one a conforming user agent considers (RFC 6797 §8.1).
    pub raw: Option<String>,
    pub multiple_headers: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HstsStatus {
    Missing,
    Insecure,
    IpAddress,
    Invalid,
    Clear,
    Declared {
        max_age: u64,
        include_subdomains: bool,
        preload: bool,
    },
}

impl HstsInfo {
    fn from_headers(url: &Url, headers: &HeaderMap) -> Self {
        let mut values = headers.get_all(STRICT_TRANSPORT_SECURITY).iter();
        let Some(first) = values.next() else {
            return Self {
                status: HstsStatus::Missing,
                raw: None,
                multiple_headers: false,
            };
        };
        // Quoted extension values can contain opaque bytes. Only ASCII tokens and
        // digits carry HSTS semantics, so lossy display decoding preserves those.
        let raw = String::from_utf8_lossy(first.as_bytes());
        let status = if url.scheme() != "https" {
            HstsStatus::Insecure
        } else if matches!(url.host(), Some(Host::Ipv4(_) | Host::Ipv6(_))) {
            HstsStatus::IpAddress
        } else {
            parse_hsts(&raw).unwrap_or(HstsStatus::Invalid)
        };
        Self {
            status,
            raw: Some(raw.into_owned()),
            multiple_headers: values.next().is_some(),
        }
    }
}

fn parse_hsts(header: &str) -> Option<HstsStatus> {
    let mut quoted = false;
    let mut escaped = false;
    let directives = header.split(|ch| match ch {
        _ if std::mem::take(&mut escaped) => false,
        '\\' if quoted => {
            escaped = true;
            false
        }
        '"' => {
            quoted = !quoted;
            false
        }
        ';' => !quoted,
        _ => false,
    });
    let mut seen = HashSet::new();
    let mut max_age = None;
    let mut include_subdomains = false;
    let mut preload = false;
    const OWS: [char; 2] = [' ', '\t'];
    for directive in directives
        .map(|part| part.trim_matches(OWS))
        .filter(|part| !part.is_empty())
    {
        let (name, value) = match directive.split_once('=') {
            Some((name, value)) => (
                name.trim_matches(OWS),
                Some(directive_value(value.trim_matches(OWS))?),
            ),
            None => (directive, None),
        };
        let name = HeaderName::from_bytes(name.as_bytes()).ok()?;
        match name.as_str() {
            "max-age" => {
                let value = value?;
                if value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit()) {
                    return None;
                }
                max_age = Some(value.parse().unwrap_or(u64::MAX));
            }
            "includesubdomains" => {
                if value.is_some() {
                    return None;
                }
                include_subdomains = true;
            }
            "preload" => preload = value.is_none(),
            _ => {}
        }
        if !seen.insert(name) {
            return None;
        }
    }

    match max_age? {
        0 => Some(HstsStatus::Clear),
        max_age => Some(HstsStatus::Declared {
            max_age,
            include_subdomains,
            preload,
        }),
    }
}

fn directive_value(value: &str) -> Option<Cow<'_, str>> {
    if let Some(quoted) = value.strip_prefix('"') {
        let quoted = quoted.strip_suffix('"')?;
        if !quoted.contains(['"', '\\']) {
            return Some(Cow::Borrowed(quoted));
        }
        let mut unescaped = String::with_capacity(quoted.len());
        let mut chars = quoted.chars();
        while let Some(ch) = chars.next() {
            match ch {
                '\\' => unescaped.push(chars.next()?),
                '"' => return None,
                _ => unescaped.push(ch),
            }
        }
        Some(Cow::Owned(unescaped))
    } else {
        // Header names and unquoted directive values use the same HTTP token grammar.
        HeaderName::from_bytes(value.as_bytes()).ok()?;
        Some(Cow::Borrowed(value))
    }
}
