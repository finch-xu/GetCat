use std::time::Duration;

use http::HeaderMap;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use wiremock::matchers::{body_json, header, method, path, query_param};
use wiremock::{Mock, MockServer as WireMockServer, ResponseTemplate};

use crate::capture_proxy::{
    CaptureProxy, CaptureProxyConfig, build_request_draft, collect_clean_headers,
};
use crate::model::{BodyKind, KeyValue, Method, RawFormat};
use crate::url::build_url;

#[test]
fn collect_clean_headers_strips_proxy_and_hop_by_hop_headers() {
    let mut headers = HeaderMap::new();
    headers.insert("host", "example.com".parse().unwrap());
    headers.insert("authorization", "Bearer tok".parse().unwrap());
    headers.insert("proxy-authorization", "Basic secret".parse().unwrap());
    headers.insert("proxy-connection", "keep-alive".parse().unwrap());
    headers.insert("connection", "keep-alive, x-custom-hop".parse().unwrap());
    headers.insert("x-custom-hop", "drop-me".parse().unwrap());
    headers.insert("x-keep", "yes".parse().unwrap());

    let cleaned = collect_clean_headers(&headers, false);
    assert!(
        cleaned
            .iter()
            .any(|(k, v)| k.eq_ignore_ascii_case("authorization") && v == "Bearer tok")
    );
    assert!(
        cleaned
            .iter()
            .any(|(k, v)| k.eq_ignore_ascii_case("x-keep") && v == "yes")
    );
    for forbidden in [
        "host",
        "proxy-authorization",
        "proxy-connection",
        "connection",
        "x-custom-hop",
    ] {
        assert!(
            !cleaned
                .iter()
                .any(|(k, _)| k.eq_ignore_ascii_case(forbidden)),
            "header {forbidden} should have been stripped: {cleaned:?}"
        );
    }
}

#[test]
fn build_request_draft_splits_query_and_detects_body_kinds() {
    let headers = vec![
        (
            "Content-Type".to_string(),
            "application/json; charset=utf-8".to_string(),
        ),
        ("X-Trace".to_string(), "abc".to_string()),
        ("Proxy-Authorization".to_string(), "Basic leak".to_string()),
        ("Content-Length".to_string(), "14".to_string()),
    ];
    let draft = build_request_draft(
        "POST",
        "http://api.test/v1/items?page=2&tag=rust",
        &headers,
        br#"{"name":"cat"}"#,
    );

    assert_eq!(draft.method, Method::Post);
    assert_eq!(draft.url, "http://api.test/v1/items");
    assert_eq!(
        draft.params,
        vec![KeyValue::new("page", "2"), KeyValue::new("tag", "rust")]
    );
    assert_eq!(
        build_url(&draft).unwrap().as_str(),
        "http://api.test/v1/items?page=2&tag=rust"
    );
    assert!(
        !draft
            .headers
            .iter()
            .any(|h| h.key.to_ascii_lowercase().starts_with("proxy-"))
    );
    assert!(
        !draft
            .headers
            .iter()
            .any(|h| h.key.eq_ignore_ascii_case("content-length"))
    );
    assert_eq!(
        draft.body,
        BodyKind::Raw {
            format: RawFormat::Json,
            text: r#"{"name":"cat"}"#.to_string(),
        }
    );

    let form_headers = vec![(
        "Content-Type".to_string(),
        "application/x-www-form-urlencoded".to_string(),
    )];
    let form_draft = build_request_draft(
        "POST",
        "http://api.test/login",
        &form_headers,
        b"u=alice&p=s3cr3t",
    );
    assert_eq!(
        form_draft.body,
        BodyKind::FormUrlEncoded {
            fields: vec![KeyValue::new("u", "alice"), KeyValue::new("p", "s3cr3t")]
        }
    );
}

#[tokio::test]
async fn capture_proxy_forwards_http_to_wiremock_and_emits_request_draft() {
    let origin = WireMockServer::start().await;

    Mock::given(method("POST"))
        .and(path("/api/widgets"))
        .and(query_param("env", "staging"))
        .and(header("x-api-key", "secret-123"))
        .and(body_json(serde_json::json!({ "name": "sprocket" })))
        .respond_with(
            ResponseTemplate::new(201)
                .insert_header("X-Origin", "wiremock-ok")
                .set_body_json(serde_json::json!({ "created": true, "id": 7 })),
        )
        .expect(1)
        .mount(&origin)
        .await;

    let (proxy, mut events) = CaptureProxy::start(CaptureProxyConfig {
        port: 0,
        ..CaptureProxyConfig::default()
    })
    .await
    .expect("capture proxy should bind ephemeral port");

    let client = reqwest::Client::builder()
        .proxy(reqwest::Proxy::http(proxy.proxy_url()).expect("valid proxy url"))
        .build()
        .expect("proxy client");

    let target = format!("{}/api/widgets?env=staging", origin.uri());
    let resp = client
        .post(&target)
        .header("X-Api-Key", "secret-123")
        .header("Proxy-Authorization", "Basic dXNlcjpwYXNz")
        .header("Content-Type", "application/json")
        .body(r#"{"name":"sprocket"}"#)
        .send()
        .await
        .expect("proxied POST should succeed");

    assert_eq!(resp.status(), 201);
    assert_eq!(
        resp.headers().get("x-origin").and_then(|v| v.to_str().ok()),
        Some("wiremock-ok")
    );
    let resp_bytes = resp.bytes().await.expect("origin bytes");
    let resp_json: serde_json::Value =
        serde_json::from_slice(&resp_bytes).expect("origin json body");
    assert_eq!(resp_json, serde_json::json!({ "created": true, "id": 7 }));

    // Verify no Proxy-* headers leaked to the origin server
    let received = origin.received_requests().await.expect("received requests");
    assert_eq!(received.len(), 1);
    for (name, _) in &received[0].headers {
        assert!(
            !name.as_str().to_ascii_lowercase().starts_with("proxy-"),
            "hop-by-hop header {name} must not be forwarded to origin"
        );
    }

    let exchange = tokio::time::timeout(Duration::from_secs(2), events.recv())
        .await
        .expect("captured event timeout")
        .expect("captured event channel open");

    assert!(!exchange.is_connect_tunnel);
    assert_eq!(exchange.method, "POST");
    assert_eq!(exchange.url, target);
    assert_eq!(exchange.status, 201);
    assert!(exchange.request_body_preview.contains("sprocket"));
    assert!(exchange.response_body_preview.contains("\"created\":true"));
    assert!(
        exchange
            .response_headers
            .iter()
            .any(|(k, v)| k.eq_ignore_ascii_case("x-origin") && v == "wiremock-ok")
    );

    let draft = exchange
        .into_exchange()
        .draft
        .expect("HTTP exchange should synthesize RequestDraft");
    assert_eq!(draft.method, Method::Post);
    assert_eq!(draft.url, format!("{}/api/widgets", origin.uri()));
    assert_eq!(draft.params, vec![KeyValue::new("env", "staging")]);
    assert!(
        draft
            .headers
            .iter()
            .any(|h| h.key.eq_ignore_ascii_case("x-api-key") && h.value == "secret-123")
    );
    assert!(
        !draft
            .headers
            .iter()
            .any(|h| h.key.to_ascii_lowercase().starts_with("proxy-")),
        "Proxy-* headers must be stripped from captured RequestDraft"
    );
    assert_eq!(
        draft.body,
        BodyKind::Raw {
            format: RawFormat::Json,
            text: r#"{"name":"sprocket"}"#.to_string(),
        }
    );

    proxy.shutdown().await;
}

#[tokio::test]
async fn capture_proxy_tunnels_connect_bidirectionally_and_emits_metadata() {
    // Local TCP echo server standing in for an upstream TLS/TCP target
    let echo_listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind echo server");
    let echo_addr = echo_listener.local_addr().expect("echo local addr");

    let echo_task = tokio::spawn(async move {
        if let Ok((mut socket, _)) = echo_listener.accept().await {
            let mut buf = [0u8; 1024];
            while let Ok(n) = socket.read(&mut buf).await {
                if n == 0 {
                    break;
                }
                if socket.write_all(&buf[..n]).await.is_err() {
                    break;
                }
            }
        }
    });

    let (proxy, mut events) = CaptureProxy::start(CaptureProxyConfig {
        port: 0,
        ..CaptureProxyConfig::default()
    })
    .await
    .expect("start capture proxy");

    let stream = TcpStream::connect(proxy.addr())
        .await
        .expect("connect to capture proxy");
    let mut reader = BufReader::new(stream);

    let connect_req = format!(
        "CONNECT {echo_addr} HTTP/1.1\r\nHost: {echo_addr}\r\nProxy-Authorization: Basic secret\r\n\r\n"
    );
    reader
        .get_mut()
        .write_all(connect_req.as_bytes())
        .await
        .expect("write CONNECT");

    // Read HTTP 200 Connection Established response headers
    let mut status_line = String::new();
    reader
        .read_line(&mut status_line)
        .await
        .expect("read status line");
    assert!(
        status_line.starts_with("HTTP/1.1 200"),
        "expected 200 OK for CONNECT, got: {status_line}"
    );
    loop {
        let mut line = String::new();
        reader.read_line(&mut line).await.expect("read header line");
        if line == "\r\n" || line.is_empty() {
            break;
        }
    }

    // Tunnel raw bytes through the established CONNECT channel and verify echo
    let payload = b"hello through connect tunnel\n";
    reader
        .get_mut()
        .write_all(payload)
        .await
        .expect("write tunneled payload");

    let mut echoed = vec![0u8; payload.len()];
    reader
        .read_exact(&mut echoed)
        .await
        .expect("read echoed payload");
    assert_eq!(echoed, payload);

    // Close tunnel cleanly so copy_bidirectional completes and emits CapturedExchange
    drop(reader);

    let exchange = tokio::time::timeout(Duration::from_secs(2), events.recv())
        .await
        .expect("CONNECT event timeout")
        .expect("CONNECT event channel open");

    assert!(exchange.is_connect_tunnel);
    assert_eq!(exchange.method, "CONNECT");
    assert_eq!(exchange.url, echo_addr.to_string());
    assert_eq!(exchange.status, 200);
    assert!(exchange.draft.is_none());

    let _ = echo_task.await;
    proxy.shutdown().await;
}

#[tokio::test]
async fn capture_proxy_streams_large_body_with_capped_preview_and_handles_unreachable_upstream() {
    let origin = WireMockServer::start().await;
    let large_payload = "x".repeat(4096);
    Mock::given(method("GET"))
        .and(path("/big"))
        .respond_with(ResponseTemplate::new(200).set_body_string(large_payload.clone()))
        .mount(&origin)
        .await;

    let (proxy, mut events) = CaptureProxy::start(CaptureProxyConfig {
        port: 0,
        max_preview_bytes: 128,
        ..CaptureProxyConfig::default()
    })
    .await
    .expect("start capture proxy");

    let client = reqwest::Client::builder()
        .proxy(reqwest::Proxy::http(proxy.proxy_url()).unwrap())
        .build()
        .unwrap();

    // 1. Large body streams completely to client while preview is capped to 128 bytes
    let resp = client
        .get(format!("{}/big", origin.uri()))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let body = resp.text().await.unwrap();
    assert_eq!(body.len(), large_payload.len());

    let ev1 = tokio::time::timeout(Duration::from_secs(2), events.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(ev1.status, 200);
    assert_eq!(ev1.response_body_preview.len(), 128);

    // 2. Unreachable upstream returns 502 and still emits CapturedExchange with RequestDraft
    let dead_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let dead_addr = dead_listener.local_addr().unwrap();
    drop(dead_listener);

    let err_resp = client
        .get(format!("http://{dead_addr}/unreachable"))
        .send()
        .await
        .unwrap();
    assert_eq!(err_resp.status(), 502);

    let ev2 = tokio::time::timeout(Duration::from_secs(2), events.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(ev2.status, 502);
    assert!(!ev2.is_connect_tunnel);
    assert!(ev2.draft.is_some());

    proxy.shutdown().await;
}

#[tokio::test]
async fn capture_proxy_shutdown_reaps_keepalive_tunnel_and_allows_rapid_restart() {
    // Upstream echo server that stays open indefinitely until closed.
    let tunnel_target = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let target_addr = tunnel_target.local_addr().unwrap();
    let _target_task = tokio::spawn(async move {
        while let Ok((mut s, _)) = tunnel_target.accept().await {
            tokio::spawn(async move {
                let mut buf = [0u8; 256];
                let _ = s.read(&mut buf).await;
                tokio::time::sleep(Duration::from_secs(30)).await;
            });
        }
    });

    let origin = WireMockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/keep"))
        .respond_with(ResponseTemplate::new(200).set_body_string("ok"))
        .mount(&origin)
        .await;

    let (proxy, _events) = CaptureProxy::start(CaptureProxyConfig {
        port: 0,
        shutdown_grace: Duration::from_millis(120),
        ..CaptureProxyConfig::default()
    })
    .await
    .unwrap();
    let proxy_addr = proxy.addr();

    // 1. Open an HTTP/1.1 keep-alive connection and leave it idle.
    let mut keep_alive = TcpStream::connect(proxy_addr).await.unwrap();
    let req_raw = format!(
        "GET {}/keep HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: keep-alive\r\n\r\n",
        origin.uri()
    );
    keep_alive.write_all(req_raw.as_bytes()).await.unwrap();
    let mut reader = BufReader::new(keep_alive);
    let mut status_line = String::new();
    reader.read_line(&mut status_line).await.unwrap();
    assert!(status_line.contains("200"), "{status_line}");

    // 2. Open an active CONNECT tunnel and keep it open.
    let mut tunnel = TcpStream::connect(proxy_addr).await.unwrap();
    let connect_req = format!("CONNECT {target_addr} HTTP/1.1\r\nHost: {target_addr}\r\n\r\n");
    tunnel.write_all(connect_req.as_bytes()).await.unwrap();
    let mut resp_buf = [0u8; 128];
    let n = tunnel.read(&mut resp_buf).await.unwrap();
    assert!(String::from_utf8_lossy(&resp_buf[..n]).contains("200"));
    assert!(proxy.active_tasks() >= 2);

    // Shutdown must reap both the idle keep-alive connection and active tunnel promptly.
    let started = std::time::Instant::now();
    proxy.shutdown().await;
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "shutdown should finish within grace window"
    );

    // Rapid restart on the exact same port succeeds cleanly.
    let (proxy2, _events2) = CaptureProxy::start(CaptureProxyConfig {
        port: proxy_addr.port(),
        shutdown_grace: Duration::from_millis(100),
        ..CaptureProxyConfig::default()
    })
    .await
    .unwrap();
    proxy2.shutdown().await;
}

#[tokio::test]
async fn capture_proxy_omits_oversized_or_binary_drafts_and_counts_dropped_events() {
    let origin = WireMockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/upload"))
        .respond_with(ResponseTemplate::new(200).set_body_string("stored"))
        .mount(&origin)
        .await;

    let (proxy, mut events) = CaptureProxy::start(CaptureProxyConfig {
        port: 0,
        max_draft_body_bytes: 64,
        event_channel_capacity: 2,
        shutdown_grace: Duration::from_millis(100),
        ..CaptureProxyConfig::default()
    })
    .await
    .unwrap();

    let client = reqwest::Client::builder()
        .proxy(reqwest::Proxy::http(proxy.proxy_url()).unwrap())
        .build()
        .unwrap();

    // Oversized text body (> 64 bytes) omits draft and marks draft_body_omitted = true.
    let big_body = "x".repeat(256);
    let r1 = client
        .post(format!("{}/upload", origin.uri()))
        .body(big_body.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(r1.status(), 200);
    let ev1 = tokio::time::timeout(Duration::from_secs(2), events.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(ev1.draft.is_none());
    assert!(ev1.draft_body_omitted);
    assert_eq!(ev1.request_body_bytes, 256);

    // Binary payload also omits draft without corrupting bytes via from_utf8_lossy.
    let r2 = client
        .post(format!("{}/upload", origin.uri()))
        .header("Content-Type", "application/octet-stream")
        .body(vec![0u8, 0xff, 0xfe, 0x01])
        .send()
        .await
        .unwrap();
    assert_eq!(r2.status(), 200);
    let ev2 = tokio::time::timeout(Duration::from_secs(2), events.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(ev2.draft.is_none());
    assert!(ev2.draft_body_omitted);
    assert_eq!(ev2.request_body_bytes, 4);

    // Flood without reading `events`: forwarding must never block and dropped_events must count.
    for _ in 0..8 {
        let r = client
            .post(format!("{}/upload", origin.uri()))
            .body("hi")
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
    }
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(
        proxy.dropped_events() > 0,
        "bounded channel must drop overflow events without blocking forwarding"
    );

    proxy.shutdown().await;
}

#[tokio::test]
async fn capture_queue_bounds_bytes_before_count_and_releases_capacity() {
    let origin = WireMockServer::builder()
        .disable_request_recording()
        .start()
        .await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&origin)
        .await;
    let (proxy, mut events) = CaptureProxy::start(CaptureProxyConfig {
        port: 0,
        ..Default::default()
    })
    .await
    .unwrap();
    let client = reqwest::Client::builder()
        .proxy(reqwest::Proxy::http(proxy.proxy_url()).unwrap())
        .build()
        .unwrap();
    let send = || {
        client
            .post(origin.uri())
            .body("x".repeat(512 * 1024))
            .send()
    };
    for _ in 0..40 {
        send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .bytes()
            .await
            .unwrap();
    }
    let mut bytes = 0;
    while let Ok(ev) = events.try_recv() {
        bytes += ev.estimated_bytes();
    }
    assert!(
        bytes > 0 && bytes <= super::MAX_QUEUED_BYTES,
        "queued {bytes} bytes"
    );
    assert!(proxy.dropped_events() > 0);
    send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .bytes()
        .await
        .unwrap();
    assert!(
        tokio::time::timeout(Duration::from_secs(2), events.recv())
            .await
            .unwrap()
            .is_some()
    );
    proxy.shutdown().await;
}
