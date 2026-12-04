//! 常见与实用 HTTP 请求头预设目录：按调试场景分类，支持关键词检索与一键填入 Headers 表。
//!
//! 刻意排除三类头：
//! - 纯响应头（`Set-Cookie`、`ETag`、`Server`、`X-Accel-Buffering` 等）；
//! - 传输层由 hyper / reqwest 接管并在发送时被剔除的头（`Host`、`Content-Length`、`Transfer-Encoding`）；
//! - 已废弃或极少用于接口调试的历史协议头。

use gpui_kit::SharedString;

use crate::i18n::tr;

/// 请求头分类；`ALL` 的顺序即界面上分类筛选条的展示顺序。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeaderCategory {
    Content,
    Streaming,
    Caching,
    Auth,
    Browser,
    Proxy,
    Tracing,
}

impl HeaderCategory {
    pub const ALL: [HeaderCategory; 7] = [
        HeaderCategory::Content,
        HeaderCategory::Streaming,
        HeaderCategory::Caching,
        HeaderCategory::Auth,
        HeaderCategory::Browser,
        HeaderCategory::Proxy,
        HeaderCategory::Tracing,
    ];

    pub fn label(self) -> SharedString {
        match self {
            HeaderCategory::Content => tr!("headers_presets.cat_content"),
            HeaderCategory::Streaming => tr!("headers_presets.cat_streaming"),
            HeaderCategory::Caching => tr!("headers_presets.cat_caching"),
            HeaderCategory::Auth => tr!("headers_presets.cat_auth"),
            HeaderCategory::Browser => tr!("headers_presets.cat_browser"),
            HeaderCategory::Proxy => tr!("headers_presets.cat_proxy"),
            HeaderCategory::Tracing => tr!("headers_presets.cat_tracing"),
        }
    }
}

/// 一条可一键填入的请求头预设。
#[derive(Debug, Clone, Copy)]
pub struct HeaderPreset {
    /// 稳定标识：用作元素 id。
    pub id: &'static str,
    pub category: HeaderCategory,
    /// HTTP 请求头名（标准大小写写法）。
    pub name: &'static str,
    /// 点选后预填的典型值（可含 `{{$randomUUID}}` 等 GetCat 动态变量）。
    pub value: &'static str,
    /// 用途说明的 i18n key（放在 `headers_presets.desc.*` 下）。
    desc_key: &'static str,
    /// 额外的检索关键词（小写英文 / 场景别名，如 `sse`、`304`、`cors`、`ip`）。
    keywords: &'static str,
}

impl HeaderPreset {
    pub fn description(&self) -> SharedString {
        rust_i18n::t!(self.desc_key).into_owned().into()
    }
}

#[cfg(test)]
pub fn all() -> &'static [HeaderPreset] {
    PRESETS
}

/// 按分类与搜索词过滤预设：多个空白分隔的词需同时命中（不区分大小写），
/// 匹配范围覆盖请求头名、示例值、当前语言说明以及场景关键词。
pub fn filter(category: Option<HeaderCategory>, query: &str) -> Vec<&'static HeaderPreset> {
    let tokens: Vec<String> = query
        .split_whitespace()
        .map(|s| s.to_ascii_lowercase())
        .collect();
    PRESETS
        .iter()
        .filter(|preset| category.is_none_or(|cat| preset.category == cat))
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
        .collect()
}

static PRESETS: &[HeaderPreset] = &[
    // ── 内容协商与格式 ─────────────────────────────────────────────
    HeaderPreset {
        id: "accept-json",
        category: HeaderCategory::Content,
        name: "Accept",
        value: "application/json",
        desc_key: "headers_presets.desc.accept_json",
        keywords: "json response negotiate format",
    },
    HeaderPreset {
        id: "accept-sse",
        category: HeaderCategory::Content,
        name: "Accept",
        value: "text/event-stream",
        desc_key: "headers_presets.desc.accept_sse",
        keywords: "sse stream event-stream llm streaming",
    },
    HeaderPreset {
        id: "accept-xml",
        category: HeaderCategory::Content,
        name: "Accept",
        value: "application/xml",
        desc_key: "headers_presets.desc.accept_xml",
        keywords: "xml soap response format",
    },
    HeaderPreset {
        id: "content-type-json",
        category: HeaderCategory::Content,
        name: "Content-Type",
        value: "application/json",
        desc_key: "headers_presets.desc.content_type_json",
        keywords: "json body mime payload",
    },
    HeaderPreset {
        id: "content-type-form",
        category: HeaderCategory::Content,
        name: "Content-Type",
        value: "application/x-www-form-urlencoded",
        desc_key: "headers_presets.desc.content_type_form",
        keywords: "form urlencoded body mime",
    },
    HeaderPreset {
        id: "content-type-text",
        category: HeaderCategory::Content,
        name: "Content-Type",
        value: "text/plain; charset=utf-8",
        desc_key: "headers_presets.desc.content_type_text",
        keywords: "text plain utf8 body mime",
    },
    HeaderPreset {
        id: "accept-language",
        category: HeaderCategory::Content,
        name: "Accept-Language",
        value: "zh-CN,zh;q=0.9,en;q=0.8",
        desc_key: "headers_presets.desc.accept_language",
        keywords: "locale i18n lang language",
    },
    HeaderPreset {
        id: "accept-encoding-identity",
        category: HeaderCategory::Content,
        name: "Accept-Encoding",
        value: "identity",
        desc_key: "headers_presets.desc.accept_encoding_identity",
        keywords: "sse uncompressed raw no-gzip buffer streaming",
    },
    HeaderPreset {
        id: "accept-encoding-compressed",
        category: HeaderCategory::Content,
        name: "Accept-Encoding",
        value: "gzip, br, zstd",
        desc_key: "headers_presets.desc.accept_encoding_compressed",
        keywords: "gzip brotli zstd compress",
    },
    // ── 流式与连接 ─────────────────────────────────────────────────
    HeaderPreset {
        id: "last-event-id",
        category: HeaderCategory::Streaming,
        name: "Last-Event-ID",
        value: "1",
        desc_key: "headers_presets.desc.last_event_id",
        keywords: "sse resume reconnect event-stream cursor",
    },
    HeaderPreset {
        id: "connection-close",
        category: HeaderCategory::Streaming,
        name: "Connection",
        value: "close",
        desc_key: "headers_presets.desc.connection_close",
        keywords: "keep-alive socket pool disconnect",
    },
    HeaderPreset {
        id: "keep-alive",
        category: HeaderCategory::Streaming,
        name: "Keep-Alive",
        value: "timeout=5, max=100",
        desc_key: "headers_presets.desc.keep_alive",
        keywords: "persistent connection timeout reuse",
    },
    HeaderPreset {
        id: "expect-continue",
        category: HeaderCategory::Streaming,
        name: "Expect",
        value: "100-continue",
        desc_key: "headers_presets.desc.expect_continue",
        keywords: "upload large body 100 continue",
    },
    // ── 缓存与条件请求 ─────────────────────────────────────────────
    HeaderPreset {
        id: "cache-control-no-cache",
        category: HeaderCategory::Caching,
        name: "Cache-Control",
        value: "no-cache",
        desc_key: "headers_presets.desc.cache_control_no_cache",
        keywords: "cache revalidate sse fresh bypass",
    },
    HeaderPreset {
        id: "cache-control-no-store",
        category: HeaderCategory::Caching,
        name: "Cache-Control",
        value: "no-store",
        desc_key: "headers_presets.desc.cache_control_no_store",
        keywords: "cache disable private sensitive",
    },
    HeaderPreset {
        id: "pragma-no-cache",
        category: HeaderCategory::Caching,
        name: "Pragma",
        value: "no-cache",
        desc_key: "headers_presets.desc.pragma_no_cache",
        keywords: "cache legacy http1.0 proxy",
    },
    HeaderPreset {
        id: "if-none-match",
        category: HeaderCategory::Caching,
        name: "If-None-Match",
        value: "\"etag\"",
        desc_key: "headers_presets.desc.if_none_match",
        keywords: "etag 304 conditional cache not-modified",
    },
    HeaderPreset {
        id: "if-match",
        category: HeaderCategory::Caching,
        name: "If-Match",
        value: "\"etag\"",
        desc_key: "headers_presets.desc.if_match",
        keywords: "etag 412 optimistic lock concurrency cas",
    },
    HeaderPreset {
        id: "if-modified-since",
        category: HeaderCategory::Caching,
        name: "If-Modified-Since",
        value: "Wed, 21 Oct 2026 07:28:00 GMT",
        desc_key: "headers_presets.desc.if_modified_since",
        keywords: "304 date conditional cache last-modified",
    },
    HeaderPreset {
        id: "range-bytes",
        category: HeaderCategory::Caching,
        name: "Range",
        value: "bytes=0-1023",
        desc_key: "headers_presets.desc.range_bytes",
        keywords: "206 partial download resume chunk",
    },
    // ── 认证与安全 ─────────────────────────────────────────────────
    HeaderPreset {
        id: "authorization-bearer",
        category: HeaderCategory::Auth,
        name: "Authorization",
        value: "Bearer YOUR_TOKEN",
        desc_key: "headers_presets.desc.authorization_bearer",
        keywords: "jwt token oauth auth bearer",
    },
    HeaderPreset {
        id: "x-api-key",
        category: HeaderCategory::Auth,
        name: "X-API-Key",
        value: "YOUR_API_KEY",
        desc_key: "headers_presets.desc.x_api_key",
        keywords: "apikey auth secret key",
    },
    HeaderPreset {
        id: "cookie",
        category: HeaderCategory::Auth,
        name: "Cookie",
        value: "session=value",
        desc_key: "headers_presets.desc.cookie",
        keywords: "session auth cookie jar override",
    },
    HeaderPreset {
        id: "x-csrf-token",
        category: HeaderCategory::Auth,
        name: "X-CSRF-Token",
        value: "YOUR_TOKEN",
        desc_key: "headers_presets.desc.x_csrf_token",
        keywords: "csrf security anti-forgery token",
    },
    HeaderPreset {
        id: "x-xsrf-token",
        category: HeaderCategory::Auth,
        name: "X-XSRF-Token",
        value: "YOUR_TOKEN",
        desc_key: "headers_presets.desc.x_xsrf_token",
        keywords: "xsrf csrf axios angular spring security",
    },
    // ── 浏览器与 CORS 模拟 ─────────────────────────────────────────
    HeaderPreset {
        id: "origin",
        category: HeaderCategory::Browser,
        name: "Origin",
        value: "https://example.com",
        desc_key: "headers_presets.desc.origin",
        keywords: "cors cross-origin browser fetch",
    },
    HeaderPreset {
        id: "referer",
        category: HeaderCategory::Browser,
        name: "Referer",
        value: "https://example.com/",
        desc_key: "headers_presets.desc.referer",
        keywords: "referrer hotlink browser origin",
    },
    HeaderPreset {
        id: "user-agent-chrome",
        category: HeaderCategory::Browser,
        name: "User-Agent",
        value: "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36",
        desc_key: "headers_presets.desc.user_agent_chrome",
        keywords: "ua chrome browser desktop",
    },
    HeaderPreset {
        id: "cors-request-method",
        category: HeaderCategory::Browser,
        name: "Access-Control-Request-Method",
        value: "POST",
        desc_key: "headers_presets.desc.cors_request_method",
        keywords: "cors preflight options method",
    },
    HeaderPreset {
        id: "cors-request-headers",
        category: HeaderCategory::Browser,
        name: "Access-Control-Request-Headers",
        value: "content-type, authorization",
        desc_key: "headers_presets.desc.cors_request_headers",
        keywords: "cors preflight options headers",
    },
    HeaderPreset {
        id: "x-requested-with",
        category: HeaderCategory::Browser,
        name: "X-Requested-With",
        value: "XMLHttpRequest",
        desc_key: "headers_presets.desc.x_requested_with",
        keywords: "ajax xhr jquery browser",
    },
    // ── 代理与来源转发 ─────────────────────────────────────────────
    HeaderPreset {
        id: "x-forwarded-for",
        category: HeaderCategory::Proxy,
        name: "X-Forwarded-For",
        value: "203.0.113.195",
        desc_key: "headers_presets.desc.x_forwarded_for",
        keywords: "xff ip client proxy rate-limit",
    },
    HeaderPreset {
        id: "x-real-ip",
        category: HeaderCategory::Proxy,
        name: "X-Real-IP",
        value: "203.0.113.195",
        desc_key: "headers_presets.desc.x_real_ip",
        keywords: "ip nginx client proxy",
    },
    HeaderPreset {
        id: "x-forwarded-proto",
        category: HeaderCategory::Proxy,
        name: "X-Forwarded-Proto",
        value: "https",
        desc_key: "headers_presets.desc.x_forwarded_proto",
        keywords: "scheme https tls proxy",
    },
    HeaderPreset {
        id: "x-forwarded-host",
        category: HeaderCategory::Proxy,
        name: "X-Forwarded-Host",
        value: "api.example.com",
        desc_key: "headers_presets.desc.x_forwarded_host",
        keywords: "host domain virtual-host proxy",
    },
    HeaderPreset {
        id: "forwarded",
        category: HeaderCategory::Proxy,
        name: "Forwarded",
        value: "for=203.0.113.195;proto=https",
        desc_key: "headers_presets.desc.forwarded",
        keywords: "rfc7239 ip proto proxy standard",
    },
    // ── 追踪、幂等与接口控制 ───────────────────────────────────────
    HeaderPreset {
        id: "x-request-id",
        category: HeaderCategory::Tracing,
        name: "X-Request-ID",
        value: "{{$randomUUID}}",
        desc_key: "headers_presets.desc.x_request_id",
        keywords: "trace uuid debug log correlation",
    },
    HeaderPreset {
        id: "x-correlation-id",
        category: HeaderCategory::Tracing,
        name: "X-Correlation-ID",
        value: "{{$randomUUID}}",
        desc_key: "headers_presets.desc.x_correlation_id",
        keywords: "trace uuid distributed microservice",
    },
    HeaderPreset {
        id: "traceparent",
        category: HeaderCategory::Tracing,
        name: "traceparent",
        value: "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01",
        desc_key: "headers_presets.desc.traceparent",
        keywords: "w3c otel opentelemetry distributed tracing",
    },
    HeaderPreset {
        id: "idempotency-key",
        category: HeaderCategory::Tracing,
        name: "Idempotency-Key",
        value: "{{$randomUUID}}",
        desc_key: "headers_presets.desc.idempotency_key",
        keywords: "idempotent retry stripe payment uuid",
    },
    HeaderPreset {
        id: "x-http-method-override",
        category: HeaderCategory::Tracing,
        name: "X-HTTP-Method-Override",
        value: "PUT",
        desc_key: "headers_presets.desc.x_http_method_override",
        keywords: "method put patch delete tunnel firewall",
    },
    HeaderPreset {
        id: "prefer",
        category: HeaderCategory::Tracing,
        name: "Prefer",
        value: "return=minimal",
        desc_key: "headers_presets.desc.prefer",
        keywords: "rfc7240 async minimal representation",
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
            assert!(seen.insert(p.id), "预设 id 重复：{}", p.id);
            assert!(!p.name.is_empty());
            assert!(!p.value.is_empty());
        }
        for cat in HeaderCategory::ALL {
            assert!(
                all().iter().any(|p| p.category == cat),
                "分类 {cat:?} 没有任何预设"
            );
        }
    }

    /// 传输层由 hyper 接管的头（send_once 会丢弃）不该出现在预设目录里。
    #[test]
    fn presets_exclude_transport_managed_headers_and_are_valid_http_headers() {
        let forbidden = ["host", "content-length", "transfer-encoding"];
        for p in all() {
            let lower = p.name.to_ascii_lowercase();
            assert!(
                !forbidden.contains(&lower.as_str()),
                "预设 {} 不应包含传输层接管头 {}",
                p.id,
                p.name
            );
            // 用 prepare 走一遍正式的 HTTP 头名/头值校验（动态变量替换成合法 ASCII）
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
                .unwrap_or_else(|e| panic!("预设 {} 无法通过 http::prepare 校验：{e}", p.id));
        }
    }

    #[test]
    fn filter_matches_category_name_value_and_keywords() {
        let _locale = crate::i18n::locale_test_lock();
        assert_eq!(filter(None, "").len(), all().len());

        let sse = filter(None, "sse");
        assert!(sse.iter().any(|p| p.id == "accept-sse"));
        assert!(sse.iter().any(|p| p.id == "last-event-id"));
        assert!(sse.iter().any(|p| p.id == "accept-encoding-identity"));

        let cond = filter(Some(HeaderCategory::Caching), "304");
        assert!(cond.iter().any(|p| p.id == "if-none-match"));
        assert!(cond.iter().all(|p| p.category == HeaderCategory::Caching));

        // 多词 AND 过滤
        let multi = filter(None, "cors preflight");
        assert!(multi.iter().any(|p| p.id == "cors-request-method"));
        assert!(multi.iter().any(|p| p.id == "cors-request-headers"));
        assert!(!multi.iter().any(|p| p.id == "origin"));
    }

    #[test]
    fn all_preset_descriptions_resolve_in_every_supported_locale() {
        let _locale = crate::i18n::locale_test_lock();
        for locale in ["en", "zh-CN", "zh-TW", "ja", "fr"] {
            rust_i18n::set_locale(locale);
            for cat in HeaderCategory::ALL {
                let label = cat.label();
                assert!(
                    !label.starts_with("headers_presets."),
                    "locale {locale} 缺少分类 {cat:?} 翻译：{label}"
                );
            }
            for p in all() {
                let desc = p.description();
                assert!(
                    !desc.starts_with("headers_presets."),
                    "locale {locale} 缺少预设 {} 的翻译：{desc}",
                    p.id
                );
            }
        }
        rust_i18n::set_locale("en");
    }
}
