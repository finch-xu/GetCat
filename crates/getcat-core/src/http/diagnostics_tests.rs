use super::{HstsStatus, ResponseDiagnostics};
use reqwest::header::{HeaderMap, HeaderValue, STRICT_TRANSPORT_SECURITY};
use url::Url;

#[test]
fn hsts_distinguishes_declarations_from_missing_and_invalid_values() {
    let cases = [
        (
            Some(r#"MAX-AGE = "31536000"; includeSubDomains; preload; extension="a;b""#),
            HstsStatus::Declared {
                max_age: 31_536_000,
                include_subdomains: true,
                preload: true,
            },
        ),
        (
            Some("max-age=1"),
            HstsStatus::Declared {
                max_age: 1,
                include_subdomains: false,
                preload: false,
            },
        ),
        (Some("max-age=0; includeSubDomains"), HstsStatus::Clear),
        (None, HstsStatus::Missing),
        (Some(""), HstsStatus::Invalid),
        (Some("includeSubDomains"), HstsStatus::Invalid),
        (Some("max-age=-1"), HstsStatus::Invalid),
        (Some("max-age=+1"), HstsStatus::Invalid),
        (Some("max-age=1; MAX-AGE=2"), HstsStatus::Invalid),
        (
            Some("max-age=1; includeSubDomains=yes"),
            HstsStatus::Invalid,
        ),
        (
            Some(r#"max-age=1; extension="unterminated"#),
            HstsStatus::Invalid,
        ),
    ];
    let url = Url::parse("https://example.test/").unwrap();
    for (raw, status) in cases {
        let mut headers = HeaderMap::new();
        if let Some(raw) = raw {
            headers.insert(STRICT_TRANSPORT_SECURITY, HeaderValue::from_static(raw));
        }
        let info = ResponseDiagnostics::from_headers(&url, &headers, true);
        assert_eq!(info.hsts.status, status, "{raw:?}");
        assert_eq!(info.hsts.raw.as_deref(), raw);
    }
}

#[test]
fn hsts_accepts_opaque_quoted_extension_values() {
    let mut headers = HeaderMap::new();
    headers.insert(
        STRICT_TRANSPORT_SECURITY,
        HeaderValue::from_bytes(b"max-age=10; extension=\"\xff\"").unwrap(),
    );
    let url = Url::parse("https://example.test/").unwrap();
    let info = ResponseDiagnostics::from_headers(&url, &headers, true);
    assert_eq!(
        info.hsts.status,
        HstsStatus::Declared {
            max_age: 10,
            include_subdomains: false,
            preload: false,
        }
    );
}

#[test]
fn hsts_uses_the_first_field_and_reports_transport_context() {
    let mut headers = HeaderMap::new();
    headers.append(
        STRICT_TRANSPORT_SECURITY,
        HeaderValue::from_static("max-age=0"),
    );
    headers.append(
        STRICT_TRANSPORT_SECURITY,
        HeaderValue::from_static("max-age=100"),
    );
    for (url, status, unverified) in [
        ("https://example.test/", HstsStatus::Clear, true),
        ("http://example.test/", HstsStatus::Insecure, false),
        ("https://[::1]/", HstsStatus::IpAddress, true),
    ] {
        let info = ResponseDiagnostics::from_headers(&Url::parse(url).unwrap(), &headers, false);
        assert_eq!(info.hsts.status, status);
        assert_eq!(info.hsts.raw.as_deref(), Some("max-age=0"));
        assert!(info.hsts.multiple_headers);
        assert_eq!(info.tls_verification_disabled, unverified);
    }
}

#[test]
fn diagnostics_preserve_repeated_header_values_and_limit_the_summary_to_selected_fields() {
    let mut headers = HeaderMap::new();
    headers.append(
        "server-timing",
        HeaderValue::from_static(r#"db;desc="Query, read";dur=2"#),
    );
    headers.append("server-timing", HeaderValue::from_static("app;dur=5"));
    headers.insert("cache-status", HeaderValue::from_static("edge; hit"));
    headers.insert("retry-after", HeaderValue::from_static("120"));
    headers.insert("x-request-id", HeaderValue::from_static("request-123"));
    headers.insert("set-cookie", HeaderValue::from_static("session=secret"));
    let info = ResponseDiagnostics::from_headers(
        &Url::parse("https://example.test").unwrap(),
        &headers,
        true,
    );
    assert_eq!(
        info.headers,
        [
            ("Cache-Status", "edge; hit".to_string()),
            (
                "Server-Timing",
                r#"db;desc="Query, read";dur=2"#.to_string()
            ),
            ("Server-Timing", "app;dur=5".to_string()),
            ("X-Request-ID", "request-123".to_string()),
            ("Retry-After", "120".to_string()),
        ]
    );
}

#[tokio::test]
async fn response_diagnostics_use_only_the_final_response_across_hosts() {
    use wiremock::matchers::path;
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let first = MockServer::start().await;
    let target = MockServer::start().await;
    let target_url = format!("{}/final", target.uri()).replace("127.0.0.1", "localhost");
    Mock::given(path("/start"))
        .respond_with(
            ResponseTemplate::new(302)
                .insert_header("location", target_url.as_str())
                .insert_header("strict-transport-security", "max-age=86300")
                .insert_header("x-request-id", "redirect"),
        )
        .expect(1)
        .mount(&first)
        .await;
    Mock::given(path("/final"))
        .respond_with(
            ResponseTemplate::new(429)
                .insert_header("strict-transport-security", "max-age=0")
                .insert_header("x-request-id", "final")
                .insert_header("retry-after", "120"),
        )
        .expect(1)
        .mount(&target)
        .await;
    let client = super::build_client_with(&crate::model::RequestSettings {
        proxy: crate::model::ProxySettings {
            mode: crate::model::ProxyMode::None,
            ..Default::default()
        },
        ..Default::default()
    });
    let request = super::prepare(&crate::model::RequestDraft {
        url: format!("{}/start", first.uri()),
        ..Default::default()
    })
    .unwrap();
    let response = super::execute(&client, request, None).await.unwrap();
    let diagnostics = response.meta.diagnostics.unwrap();
    assert_eq!(response.meta.status, 429);
    assert_eq!(response.meta.connection.unwrap().final_url, target_url);
    assert_eq!(diagnostics.hsts.status, HstsStatus::Insecure);
    assert_eq!(diagnostics.hsts.raw.as_deref(), Some("max-age=0"));
    assert_eq!(
        diagnostics.headers,
        [
            ("X-Request-ID", "final".to_string()),
            ("Retry-After", "120".to_string()),
        ]
    );
}
