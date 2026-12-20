//! Common and practical header presets catalog, grouped by debugging scenario with keyword
//! search and one-click upsert into the Headers table across HTTP, WebSocket, and MCP tabs.
//!
//! Three groups of headers are intentionally excluded from the catalog:
//! - Response-only headers (`Set-Cookie`, `ETag`, `Server`, `X-Accel-Buffering`, etc.);
//! - Transport-managed HTTP headers stripped or overwritten by hyper/reqwest (`Host`,
//!   `Content-Length`, `Transfer-Encoding`);
//! - Protocol-managed handshake/envelope headers when inapplicable to the active tab kind
//!   (e.g., `McpClient` manages `Content-Type`, `Accept`, `MCP-Protocol-Version`, `Mcp-Method`,
//!   `Mcp-Name`, `Mcp-Session-Id`; tungstenite manages `Connection`, `Upgrade`,
//!   `Sec-WebSocket-Key`, `Sec-WebSocket-Version`).

use getcat_core::model::RequestKind;
use gpui_kit::SharedString;

use crate::i18n::tr;

/// Header preset categories; `ALL` defines the default HTTP display order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeaderCategory {
    Content,
    Streaming,
    Caching,
    Auth,
    Browser,
    Proxy,
    Tracing,
    WebSocket,
    Mcp,
}

impl HeaderCategory {
    pub const ALL: [HeaderCategory; 9] = [
        HeaderCategory::Content,
        HeaderCategory::Streaming,
        HeaderCategory::Caching,
        HeaderCategory::Auth,
        HeaderCategory::Browser,
        HeaderCategory::Proxy,
        HeaderCategory::Tracing,
        HeaderCategory::WebSocket,
        HeaderCategory::Mcp,
    ];

    /// Display order tailored to the active request kind so the matching protocol category sits
    /// first in both the chip bar and the grouped "All" list.
    pub fn ordered_for(kind: RequestKind) -> [HeaderCategory; 9] {
        match kind {
            RequestKind::Http
            | RequestKind::Diagnostics
            | RequestKind::Grpc
            | RequestKind::SocketIo
            | RequestKind::Mqtt
            | RequestKind::StunTurn
            | RequestKind::WebRtc
            | RequestKind::S3
            | RequestKind::WebDav => Self::ALL,
            RequestKind::WebSocket => [
                HeaderCategory::WebSocket,
                HeaderCategory::Auth,
                HeaderCategory::Browser,
                HeaderCategory::Proxy,
                HeaderCategory::Tracing,
                HeaderCategory::Streaming,
                HeaderCategory::Content,
                HeaderCategory::Caching,
                HeaderCategory::Mcp,
            ],
            RequestKind::Mcp => [
                HeaderCategory::Mcp,
                HeaderCategory::Auth,
                HeaderCategory::Browser,
                HeaderCategory::Tracing,
                HeaderCategory::Proxy,
                HeaderCategory::Streaming,
                HeaderCategory::Content,
                HeaderCategory::Caching,
                HeaderCategory::WebSocket,
            ],
        }
    }

    pub fn label(self) -> SharedString {
        match self {
            HeaderCategory::Content => tr!("headers_presets.cat_content"),
            HeaderCategory::Streaming => tr!("headers_presets.cat_streaming"),
            HeaderCategory::Caching => tr!("headers_presets.cat_caching"),
            HeaderCategory::Auth => tr!("headers_presets.cat_auth"),
            HeaderCategory::Browser => tr!("headers_presets.cat_browser"),
            HeaderCategory::Proxy => tr!("headers_presets.cat_proxy"),
            HeaderCategory::Tracing => tr!("headers_presets.cat_tracing"),
            HeaderCategory::WebSocket => tr!("headers_presets.cat_websocket"),
            HeaderCategory::Mcp => tr!("headers_presets.cat_mcp"),
        }
    }
}

/// One clickable header preset.
#[derive(Debug, Clone, Copy)]
pub struct HeaderPreset {
    /// Stable identifier used as the UI element id.
    pub id: &'static str,
    /// Primary category used when grouping presets under "All".
    pub category: HeaderCategory,
    /// Extra categories that should also surface this preset when filtered directly.
    also_in: &'static [HeaderCategory],
    /// Canonical header name.
    pub name: &'static str,
    /// Typical value filled on click (may contain dynamic variables such as `{{$randomUUID}}`).
    pub value: &'static str,
    /// i18n key under `headers_presets.desc.*`.
    desc_key: &'static str,
    /// Extra lowercase search aliases (e.g. `sse`, `304`, `cors`, `ws`, `mcp`).
    keywords: &'static str,
}

impl HeaderPreset {
    pub fn description(&self) -> SharedString {
        crate::i18n::into_shared(rust_i18n::t!(self.desc_key))
    }

    pub fn matches_category(&self, category: HeaderCategory) -> bool {
        self.category == category || self.also_in.contains(&category)
    }
}

/// Returns true if the header is automatically controlled or ignored by the transport/client
/// for `kind` and should therefore be omitted from recommendations in that tab.
pub fn is_managed_header(kind: RequestKind, name: &str) -> bool {
    match kind {
        RequestKind::Http
        | RequestKind::Diagnostics
        | RequestKind::Mqtt
        | RequestKind::StunTurn
        | RequestKind::WebRtc
        | RequestKind::S3
        | RequestKind::WebDav => false,
        RequestKind::Grpc => [
            "content-type",
            "te",
            "content-length",
            "host",
            "grpc-encoding",
            "grpc-accept-encoding",
        ]
        .iter()
        .any(|h| name.eq_ignore_ascii_case(h)),
        RequestKind::WebSocket | RequestKind::SocketIo => [
            "connection",
            "upgrade",
            "sec-websocket-key",
            "sec-websocket-version",
        ]
        .iter()
        .any(|h| name.eq_ignore_ascii_case(h)),
        RequestKind::Mcp => [
            "content-type",
            "accept",
            "mcp-protocol-version",
            "mcp-method",
            "mcp-name",
            "mcp-session-id",
        ]
        .iter()
        .any(|h| name.eq_ignore_ascii_case(h)),
    }
}

#[cfg(test)]
pub fn all() -> &'static [HeaderPreset] {
    PRESETS
}

/// Filter presets by active request kind, optional category, and whitespace-separated query
/// tokens (case-insensitive AND match across header name, value, localized description, and
/// keywords). When a specific category is selected, presets whose primary category matches are
/// listed before cross-referenced `also_in` presets.
pub fn filter(
    kind: RequestKind,
    category: Option<HeaderCategory>,
    query: &str,
) -> Vec<&'static HeaderPreset> {
    let tokens: Vec<String> = query
        .split_whitespace()
        .map(|s| s.to_ascii_lowercase())
        .collect();
    let mut matched: Vec<&'static HeaderPreset> = PRESETS
        .iter()
        .filter(|preset| !is_managed_header(kind, preset.name))
        .filter(|preset| category.is_none_or(|cat| preset.matches_category(cat)))
        .filter(|preset| {
            if tokens.is_empty() {
                return true;
            }
            let name = preset.name.to_ascii_lowercase();
            let value = preset.value.to_ascii_lowercase();
            let desc = preset.description().to_lowercase();
            let kw = preset.keywords;
            tokens.iter().all(|tok| {
                name.contains(tok) || value.contains(tok) || desc.contains(tok) || kw.contains(tok)
            })
        })
        .collect();
    if let Some(cat) = category {
        // Keep primary-category items above cross-referenced ones while preserving table order.
        matched.sort_by_key(|preset| usize::from(preset.category != cat));
    }
    matched
}

static PRESETS: &[HeaderPreset] = &[
    // ── Content negotiation & formats ──────────────────────────────
    HeaderPreset {
        id: "accept-json",
        category: HeaderCategory::Content,
        also_in: &[],
        name: "Accept",
        value: "application/json",
        desc_key: "headers_presets.desc.accept_json",
        keywords: "json response negotiate format",
    },
    HeaderPreset {
        id: "accept-sse",
        category: HeaderCategory::Content,
        also_in: &[],
        name: "Accept",
        value: "text/event-stream",
        desc_key: "headers_presets.desc.accept_sse",
        keywords: "sse stream event-stream llm streaming",
    },
    HeaderPreset {
        id: "accept-xml",
        category: HeaderCategory::Content,
        also_in: &[],
        name: "Accept",
        value: "application/xml",
        desc_key: "headers_presets.desc.accept_xml",
        keywords: "xml soap response format",
    },
    HeaderPreset {
        id: "content-type-json",
        category: HeaderCategory::Content,
        also_in: &[],
        name: "Content-Type",
        value: "application/json",
        desc_key: "headers_presets.desc.content_type_json",
        keywords: "json body mime payload",
    },
    HeaderPreset {
        id: "content-type-form",
        category: HeaderCategory::Content,
        also_in: &[],
        name: "Content-Type",
        value: "application/x-www-form-urlencoded",
        desc_key: "headers_presets.desc.content_type_form",
        keywords: "form urlencoded body mime",
    },
    HeaderPreset {
        id: "content-type-text",
        category: HeaderCategory::Content,
        also_in: &[],
        name: "Content-Type",
        value: "text/plain; charset=utf-8",
        desc_key: "headers_presets.desc.content_type_text",
        keywords: "text plain utf8 body mime",
    },
    HeaderPreset {
        id: "accept-language",
        category: HeaderCategory::Content,
        also_in: &[],
        name: "Accept-Language",
        value: "zh-CN,zh;q=0.9,en;q=0.8",
        desc_key: "headers_presets.desc.accept_language",
        keywords: "locale i18n lang language",
    },
    HeaderPreset {
        id: "accept-encoding-identity",
        category: HeaderCategory::Content,
        also_in: &[],
        name: "Accept-Encoding",
        value: "identity",
        desc_key: "headers_presets.desc.accept_encoding_identity",
        keywords: "sse uncompressed raw no-gzip buffer streaming",
    },
    HeaderPreset {
        id: "accept-encoding-compressed",
        category: HeaderCategory::Content,
        also_in: &[],
        name: "Accept-Encoding",
        value: "gzip, br, zstd",
        desc_key: "headers_presets.desc.accept_encoding_compressed",
        keywords: "gzip brotli zstd compress",
    },
    // ── Streaming & connections ────────────────────────────────────
    HeaderPreset {
        id: "last-event-id",
        category: HeaderCategory::Streaming,
        also_in: &[HeaderCategory::Mcp],
        name: "Last-Event-ID",
        value: "1",
        desc_key: "headers_presets.desc.last_event_id",
        keywords: "sse resume reconnect event-stream cursor mcp",
    },
    HeaderPreset {
        id: "connection-close",
        category: HeaderCategory::Streaming,
        also_in: &[],
        name: "Connection",
        value: "close",
        desc_key: "headers_presets.desc.connection_close",
        keywords: "keep-alive socket pool disconnect",
    },
    HeaderPreset {
        id: "keep-alive",
        category: HeaderCategory::Streaming,
        also_in: &[],
        name: "Keep-Alive",
        value: "timeout=5, max=100",
        desc_key: "headers_presets.desc.keep_alive",
        keywords: "persistent connection timeout reuse",
    },
    HeaderPreset {
        id: "expect-continue",
        category: HeaderCategory::Streaming,
        also_in: &[],
        name: "Expect",
        value: "100-continue",
        desc_key: "headers_presets.desc.expect_continue",
        keywords: "upload large body 100 continue",
    },
    // ── Caching & conditional requests ─────────────────────────────
    HeaderPreset {
        id: "cache-control-no-cache",
        category: HeaderCategory::Caching,
        also_in: &[],
        name: "Cache-Control",
        value: "no-cache",
        desc_key: "headers_presets.desc.cache_control_no_cache",
        keywords: "cache revalidate sse fresh bypass",
    },
    HeaderPreset {
        id: "cache-control-no-store",
        category: HeaderCategory::Caching,
        also_in: &[],
        name: "Cache-Control",
        value: "no-store",
        desc_key: "headers_presets.desc.cache_control_no_store",
        keywords: "cache disable private sensitive",
    },
    HeaderPreset {
        id: "pragma-no-cache",
        category: HeaderCategory::Caching,
        also_in: &[],
        name: "Pragma",
        value: "no-cache",
        desc_key: "headers_presets.desc.pragma_no_cache",
        keywords: "cache legacy http1.0 proxy",
    },
    HeaderPreset {
        id: "if-none-match",
        category: HeaderCategory::Caching,
        also_in: &[],
        name: "If-None-Match",
        value: "\"etag\"",
        desc_key: "headers_presets.desc.if_none_match",
        keywords: "etag 304 conditional cache not-modified",
    },
    HeaderPreset {
        id: "if-match",
        category: HeaderCategory::Caching,
        also_in: &[],
        name: "If-Match",
        value: "\"etag\"",
        desc_key: "headers_presets.desc.if_match",
        keywords: "etag 412 optimistic lock concurrency cas",
    },
    HeaderPreset {
        id: "if-modified-since",
        category: HeaderCategory::Caching,
        also_in: &[],
        name: "If-Modified-Since",
        value: "Wed, 21 Oct 2026 07:28:00 GMT",
        desc_key: "headers_presets.desc.if_modified_since",
        keywords: "304 date conditional cache last-modified",
    },
    HeaderPreset {
        id: "range-bytes",
        category: HeaderCategory::Caching,
        also_in: &[],
        name: "Range",
        value: "bytes=0-1023",
        desc_key: "headers_presets.desc.range_bytes",
        keywords: "206 partial download resume chunk",
    },
    // ── Auth & security ────────────────────────────────────────────
    HeaderPreset {
        id: "authorization-bearer",
        category: HeaderCategory::Auth,
        also_in: &[HeaderCategory::WebSocket, HeaderCategory::Mcp],
        name: "Authorization",
        value: "Bearer YOUR_TOKEN",
        desc_key: "headers_presets.desc.authorization_bearer",
        keywords: "jwt token oauth auth bearer ws mcp",
    },
    HeaderPreset {
        id: "x-api-key",
        category: HeaderCategory::Auth,
        also_in: &[HeaderCategory::WebSocket, HeaderCategory::Mcp],
        name: "X-API-Key",
        value: "YOUR_API_KEY",
        desc_key: "headers_presets.desc.x_api_key",
        keywords: "apikey auth secret key ws mcp",
    },
    HeaderPreset {
        id: "cookie",
        category: HeaderCategory::Auth,
        also_in: &[HeaderCategory::WebSocket],
        name: "Cookie",
        value: "session=value",
        desc_key: "headers_presets.desc.cookie",
        keywords: "session auth cookie jar override ws websocket",
    },
    HeaderPreset {
        id: "x-csrf-token",
        category: HeaderCategory::Auth,
        also_in: &[],
        name: "X-CSRF-Token",
        value: "YOUR_TOKEN",
        desc_key: "headers_presets.desc.x_csrf_token",
        keywords: "csrf security anti-forgery token",
    },
    HeaderPreset {
        id: "x-xsrf-token",
        category: HeaderCategory::Auth,
        also_in: &[],
        name: "X-XSRF-Token",
        value: "YOUR_TOKEN",
        desc_key: "headers_presets.desc.x_xsrf_token",
        keywords: "xsrf csrf axios angular spring security",
    },
    // ── Browser & CORS simulation ──────────────────────────────────
    HeaderPreset {
        id: "origin",
        category: HeaderCategory::Browser,
        also_in: &[HeaderCategory::WebSocket, HeaderCategory::Mcp],
        name: "Origin",
        value: "https://example.com",
        desc_key: "headers_presets.desc.origin",
        keywords: "cors cross-origin browser fetch ws websocket mcp dns-rebinding",
    },
    HeaderPreset {
        id: "referer",
        category: HeaderCategory::Browser,
        also_in: &[],
        name: "Referer",
        value: "https://example.com/",
        desc_key: "headers_presets.desc.referer",
        keywords: "referrer hotlink browser origin",
    },
    HeaderPreset {
        id: "user-agent-chrome",
        category: HeaderCategory::Browser,
        also_in: &[],
        name: "User-Agent",
        value: "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36",
        desc_key: "headers_presets.desc.user_agent_chrome",
        keywords: "ua chrome browser desktop",
    },
    HeaderPreset {
        id: "cors-request-method",
        category: HeaderCategory::Browser,
        also_in: &[],
        name: "Access-Control-Request-Method",
        value: "POST",
        desc_key: "headers_presets.desc.cors_request_method",
        keywords: "cors preflight options method",
    },
    HeaderPreset {
        id: "cors-request-headers",
        category: HeaderCategory::Browser,
        also_in: &[],
        name: "Access-Control-Request-Headers",
        value: "content-type, authorization",
        desc_key: "headers_presets.desc.cors_request_headers",
        keywords: "cors preflight options headers",
    },
    HeaderPreset {
        id: "x-requested-with",
        category: HeaderCategory::Browser,
        also_in: &[],
        name: "X-Requested-With",
        value: "XMLHttpRequest",
        desc_key: "headers_presets.desc.x_requested_with",
        keywords: "ajax xhr jquery browser",
    },
    // ── Proxy & forwarding ─────────────────────────────────────────
    HeaderPreset {
        id: "x-forwarded-for",
        category: HeaderCategory::Proxy,
        also_in: &[HeaderCategory::WebSocket],
        name: "X-Forwarded-For",
        value: "203.0.113.195",
        desc_key: "headers_presets.desc.x_forwarded_for",
        keywords: "xff ip client proxy rate-limit ws",
    },
    HeaderPreset {
        id: "x-real-ip",
        category: HeaderCategory::Proxy,
        also_in: &[],
        name: "X-Real-IP",
        value: "203.0.113.195",
        desc_key: "headers_presets.desc.x_real_ip",
        keywords: "ip nginx client proxy",
    },
    HeaderPreset {
        id: "x-forwarded-proto",
        category: HeaderCategory::Proxy,
        also_in: &[],
        name: "X-Forwarded-Proto",
        value: "https",
        desc_key: "headers_presets.desc.x_forwarded_proto",
        keywords: "scheme https tls proxy",
    },
    HeaderPreset {
        id: "x-forwarded-host",
        category: HeaderCategory::Proxy,
        also_in: &[],
        name: "X-Forwarded-Host",
        value: "api.example.com",
        desc_key: "headers_presets.desc.x_forwarded_host",
        keywords: "host domain virtual-host proxy",
    },
    HeaderPreset {
        id: "forwarded",
        category: HeaderCategory::Proxy,
        also_in: &[],
        name: "Forwarded",
        value: "for=203.0.113.195;proto=https",
        desc_key: "headers_presets.desc.forwarded",
        keywords: "rfc7239 ip proto proxy standard",
    },
    // ── Tracing, idempotency & API control ─────────────────────────
    HeaderPreset {
        id: "x-request-id",
        category: HeaderCategory::Tracing,
        also_in: &[HeaderCategory::WebSocket, HeaderCategory::Mcp],
        name: "X-Request-ID",
        value: "{{$randomUUID}}",
        desc_key: "headers_presets.desc.x_request_id",
        keywords: "trace uuid debug log correlation ws mcp",
    },
    HeaderPreset {
        id: "x-correlation-id",
        category: HeaderCategory::Tracing,
        also_in: &[],
        name: "X-Correlation-ID",
        value: "{{$randomUUID}}",
        desc_key: "headers_presets.desc.x_correlation_id",
        keywords: "trace uuid distributed microservice",
    },
    HeaderPreset {
        id: "traceparent",
        category: HeaderCategory::Tracing,
        also_in: &[HeaderCategory::Mcp],
        name: "traceparent",
        value: "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01",
        desc_key: "headers_presets.desc.traceparent",
        keywords: "w3c otel opentelemetry distributed tracing mcp",
    },
    HeaderPreset {
        id: "idempotency-key",
        category: HeaderCategory::Tracing,
        also_in: &[],
        name: "Idempotency-Key",
        value: "{{$randomUUID}}",
        desc_key: "headers_presets.desc.idempotency_key",
        keywords: "idempotent retry stripe payment uuid",
    },
    HeaderPreset {
        id: "x-http-method-override",
        category: HeaderCategory::Tracing,
        also_in: &[],
        name: "X-HTTP-Method-Override",
        value: "PUT",
        desc_key: "headers_presets.desc.x_http_method_override",
        keywords: "method put patch delete tunnel firewall",
    },
    HeaderPreset {
        id: "prefer",
        category: HeaderCategory::Tracing,
        also_in: &[],
        name: "Prefer",
        value: "return=minimal",
        desc_key: "headers_presets.desc.prefer",
        keywords: "rfc7240 async minimal representation",
    },
    // ── WebSocket handshake ────────────────────────────────────────
    HeaderPreset {
        id: "ws-subprotocol-graphql",
        category: HeaderCategory::WebSocket,
        also_in: &[],
        name: "Sec-WebSocket-Protocol",
        value: "graphql-transport-ws",
        desc_key: "headers_presets.desc.ws_subprotocol_graphql",
        keywords: "ws websocket subprotocol graphql subscription handshake",
    },
    HeaderPreset {
        id: "ws-subprotocol-custom",
        category: HeaderCategory::WebSocket,
        also_in: &[],
        name: "Sec-WebSocket-Protocol",
        value: "json",
        desc_key: "headers_presets.desc.ws_subprotocol_custom",
        keywords: "ws websocket subprotocol negotiate protocol handshake",
    },
    HeaderPreset {
        id: "ws-extensions-deflate",
        category: HeaderCategory::WebSocket,
        also_in: &[],
        name: "Sec-WebSocket-Extensions",
        value: "permessage-deflate",
        desc_key: "headers_presets.desc.ws_extensions_deflate",
        keywords: "ws websocket compression deflate extension handshake",
    },
    // ── MCP gateway & protocol ─────────────────────────────────────
    HeaderPreset {
        id: "mcp-protocol-version",
        category: HeaderCategory::Mcp,
        also_in: &[],
        name: "MCP-Protocol-Version",
        value: "2025-06-18",
        desc_key: "headers_presets.desc.mcp_protocol_version",
        keywords: "mcp protocol version streamable http jsonrpc",
    },
    HeaderPreset {
        id: "mcp-session-id",
        category: HeaderCategory::Mcp,
        also_in: &[],
        name: "Mcp-Session-Id",
        value: "YOUR_SESSION_ID",
        desc_key: "headers_presets.desc.mcp_session_id",
        keywords: "mcp session id streamable http stateful",
    },
    HeaderPreset {
        id: "x-tenant-id",
        category: HeaderCategory::Mcp,
        also_in: &[],
        name: "X-Tenant-ID",
        value: "YOUR_TENANT_ID",
        desc_key: "headers_presets.desc.x_tenant_id",
        keywords: "mcp tenant multi-tenant gateway routing",
    },
    HeaderPreset {
        id: "x-workspace-id",
        category: HeaderCategory::Mcp,
        also_in: &[],
        name: "X-Workspace-ID",
        value: "YOUR_WORKSPACE_ID",
        desc_key: "headers_presets.desc.x_workspace_id",
        keywords: "mcp workspace project gateway context",
    },
    HeaderPreset {
        id: "x-client-id",
        category: HeaderCategory::Mcp,
        also_in: &[],
        name: "X-Client-ID",
        value: "getcat",
        desc_key: "headers_presets.desc.x_client_id",
        keywords: "mcp client identifier app gateway",
    },
];

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn preset_ids_are_unique_and_every_category_is_populated() {
        let mut seen = HashSet::new();
        for p in all() {
            assert!(seen.insert(p.id), "duplicate preset id: {}", p.id);
            assert!(!p.name.is_empty());
            assert!(!p.value.is_empty());
        }
        for kind in [RequestKind::Http, RequestKind::WebSocket, RequestKind::Mcp] {
            let ordered = HeaderCategory::ordered_for(kind);
            assert_eq!(ordered.len(), HeaderCategory::ALL.len());
            for cat in HeaderCategory::ALL {
                assert!(ordered.contains(&cat), "{kind:?} missing category {cat:?}");
                assert!(
                    !filter(kind, Some(cat), "").is_empty(),
                    "{kind:?} category {cat:?} has no presets"
                );
            }
        }
    }

    /// Transport-managed headers stripped by hyper must never appear in the catalog.
    #[test]
    fn presets_exclude_transport_managed_headers_and_are_valid_http_headers() {
        let forbidden = [
            "host",
            "content-length",
            "transfer-encoding",
            "upgrade",
            "sec-websocket-key",
            "sec-websocket-version",
        ];
        for p in all() {
            let lower = p.name.to_ascii_lowercase();
            assert!(
                !forbidden.contains(&lower.as_str()),
                "preset {} must not contain transport-managed header {}",
                p.id,
                p.name
            );
            let expanded_val = p
                .value
                .replace("{{$randomUUID}}", "00000000-0000-4000-8000-000000000000");
            let mut draft = getcat_core::model::RequestDraft {
                url: "https://example.com".into(),
                ..Default::default()
            };
            draft
                .headers
                .push(getcat_core::model::KeyValue::new(p.name, expanded_val));
            getcat_core::http::prepare(&draft)
                .unwrap_or_else(|e| panic!("preset {} failed http::prepare: {e}", p.id));
        }
    }

    #[test]
    fn filter_matches_category_name_value_and_keywords() {
        let _locale = crate::i18n::locale_test_lock();
        assert_eq!(filter(RequestKind::Http, None, "").len(), all().len());

        let sse = filter(RequestKind::Http, None, "sse");
        assert!(sse.iter().any(|p| p.id == "accept-sse"));
        assert!(sse.iter().any(|p| p.id == "last-event-id"));
        assert!(sse.iter().any(|p| p.id == "accept-encoding-identity"));

        let cond = filter(RequestKind::Http, Some(HeaderCategory::Caching), "304");
        assert!(cond.iter().any(|p| p.id == "if-none-match"));
        assert!(cond.iter().all(|p| p.category == HeaderCategory::Caching));

        // Multi-word AND filtering
        let multi = filter(RequestKind::Http, None, "cors preflight");
        assert!(multi.iter().any(|p| p.id == "cors-request-method"));
        assert!(multi.iter().any(|p| p.id == "cors-request-headers"));
        assert!(!multi.iter().any(|p| p.id == "origin"));
    }

    #[test]
    fn websocket_and_mcp_filter_managed_headers_and_aggregate_related_presets() {
        let _locale = crate::i18n::locale_test_lock();

        // WebSocket category surfaces WS-specific headers first, followed by related headers.
        let ws = filter(RequestKind::WebSocket, Some(HeaderCategory::WebSocket), "");
        assert_eq!(ws[0].category, HeaderCategory::WebSocket);
        assert!(ws.iter().any(|p| p.id == "ws-subprotocol-graphql"));
        assert!(ws.iter().any(|p| p.id == "ws-extensions-deflate"));
        assert!(ws.iter().any(|p| p.id == "origin"));
        assert!(ws.iter().any(|p| p.id == "authorization-bearer"));
        // Connection: close must be filtered out in WebSocket tabs so it cannot break Upgrade.
        let ws_all = filter(RequestKind::WebSocket, None, "");
        assert!(!ws_all.iter().any(|p| p.id == "connection-close"));

        // MCP tabs exclude the 6 headers managed automatically by McpClient.
        let mcp_all = filter(RequestKind::Mcp, None, "");
        for managed in [
            "content-type",
            "accept",
            "mcp-protocol-version",
            "mcp-method",
            "mcp-name",
            "mcp-session-id",
        ] {
            assert!(
                !mcp_all.iter().any(|p| p.name.eq_ignore_ascii_case(managed)),
                "MCP tab should filter out client-managed header {managed}"
            );
        }
        // MCP category aggregates gateway headers plus relevant SSE/auth/origin headers.
        let mcp_cat = filter(RequestKind::Mcp, Some(HeaderCategory::Mcp), "");
        assert_eq!(mcp_cat[0].category, HeaderCategory::Mcp);
        assert!(mcp_cat.iter().any(|p| p.id == "x-tenant-id"));
        assert!(mcp_cat.iter().any(|p| p.id == "last-event-id"));
        assert!(mcp_cat.iter().any(|p| p.id == "origin"));
        assert!(mcp_cat.iter().any(|p| p.id == "authorization-bearer"));

        // HTTP tabs still expose MCP protocol headers for manual raw-HTTP debugging.
        let http_mcp = filter(RequestKind::Http, Some(HeaderCategory::Mcp), "");
        assert!(http_mcp.iter().any(|p| p.id == "mcp-protocol-version"));
        assert!(http_mcp.iter().any(|p| p.id == "mcp-session-id"));
    }

    #[test]
    fn all_preset_descriptions_resolve_in_every_supported_locale() {
        let _locale = crate::i18n::locale_test_lock();
        for &locale in crate::i18n::SUPPORTED_LOCALES {
            rust_i18n::set_locale(locale);
            for cat in HeaderCategory::ALL {
                let label = cat.label();
                assert!(
                    !label.starts_with("headers_presets."),
                    "locale {locale} missing category {cat:?} translation: {label}"
                );
            }
            for p in all() {
                let desc = p.description();
                assert!(
                    !desc.starts_with("headers_presets."),
                    "locale {locale} missing preset {} translation: {desc}",
                    p.id
                );
            }
        }
        rust_i18n::set_locale("en");
    }
}
