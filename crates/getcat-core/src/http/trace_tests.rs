//! 连接追踪的端到端测试：本地 rustls 服务器 + wiremock，验证时间轴各阶段、连接复用判定、
//! 真实协商出的 TLS 参数（版本 / 套件 / 密钥交换组 / 后量子）以及请求选项的效果。

use std::sync::Arc;

use rcgen::{CertificateParams, KeyPair};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::*;
use crate::model::{ClientKey, Method, RequestDraft, RequestOptions, TlsVersionPref};

/// 本地 HTTPS 服务器（自签证书，HTTP/1.1 keep-alive）。`versions` 限定服务端支持的 TLS 版本。
async fn tls_server(versions: &[&'static rustls::SupportedProtocolVersion]) -> u16 {
    let key = KeyPair::generate().unwrap();
    let cert = CertificateParams::new(vec!["localhost".to_string()])
        .unwrap()
        .self_signed(&key)
        .unwrap();
    // 服务端同样优先后量子（Cloudflare / Google 等的行为）：rustls 服务端按自己的顺序挑组
    let mut provider = rustls::crypto::aws_lc_rs::default_provider();
    provider
        .kx_groups
        .retain(|g| !crate::http::is_post_quantum_group(&format!("{:?}", g.name())));
    provider
        .kx_groups
        .insert(0, rustls::crypto::aws_lc_rs::kx_group::X25519MLKEM768);
    let provider = Arc::new(provider);
    let config = rustls::ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(versions)
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![cert.der().clone()],
            rustls::pki_types::PrivateKeyDer::Pkcs8(key.serialize_der().into()),
        )
        .unwrap();
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((tcp, _)) = listener.accept().await {
            let acceptor = acceptor.clone();
            tokio::spawn(async move {
                let Ok(mut tls) = acceptor.accept(tcp).await else {
                    return;
                };
                // 简单的 keep-alive：读到一个完整请求头就回一个响应，直到对端关闭
                let mut buf = Vec::new();
                let mut chunk = [0u8; 4096];
                loop {
                    let Ok(n) = tls.read(&mut chunk).await else {
                        return;
                    };
                    if n == 0 {
                        return;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                    while let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        buf.drain(..end + 4);
                        if tls
                            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nhello")
                            .await
                            .is_err()
                        {
                            return;
                        }
                    }
                }
            });
        }
    });
    port
}

fn settings() -> RequestSettings {
    RequestSettings {
        // 自签证书
        verify_tls: false,
        ..RequestSettings::default()
    }
}

async fn get(client: &Client, url: String) -> Result<HttpResponse, RequestError> {
    let draft = RequestDraft {
        method: Method::Get,
        url,
        ..Default::default()
    };
    execute(client, prepare(&draft).unwrap(), None).await
}

fn key(f: impl FnOnce(&mut RequestOptions)) -> ClientKey {
    let mut opts = RequestOptions::default();
    f(&mut opts);
    opts.client_key()
}

fn kinds(t: &Timeline) -> Vec<PhaseKind> {
    t.phases.iter().map(|p| p.kind).collect()
}

#[tokio::test]
async fn https_new_connection_records_every_phase_and_real_tls_parameters() {
    let port = tls_server(&[&rustls::version::TLS13, &rustls::version::TLS12]).await;
    let clients = build_clients_with(&settings());
    let client = clients.get(ClientKey::default());
    let resp = get(&client, format!("https://localhost:{port}/"))
        .await
        .unwrap();
    assert_eq!(resp.meta.status, 200);

    let t = resp.meta.timeline.as_deref().expect("timeline");
    assert_eq!(
        kinds(t),
        vec![
            PhaseKind::Prepare,
            PhaseKind::Dns,
            PhaseKind::Connect,
            PhaseKind::Tls,
            PhaseKind::Wait,
            PhaseKind::Download
        ]
    );
    assert!(t.finished);
    assert!(!t.reused());
    // 阶段首尾相接、不超过总时长
    for p in &t.phases {
        assert!(
            p.start + p.duration <= t.total,
            "{p:?} exceeds {:?}",
            t.total
        );
    }

    let conn = resp.meta.connection.as_deref().expect("connection info");
    // localhost 可能先解析到 ::1；只要求端口对得上
    let remote = conn.remote_addr.as_deref().expect("remote addr");
    assert!(remote.ends_with(&format!(":{port}")), "{remote}");
    assert!(conn.final_url.starts_with("https://localhost:"));
    let tls = conn.tls.as_ref().expect("tls details");
    assert_eq!(tls.version, "TLS 1.3");
    assert!(
        tls.cipher_suite.starts_with("TLS13_"),
        "{}",
        tls.cipher_suite
    );
    // aws-lc-rs 两端默认都把 X25519MLKEM768 放在首位
    assert_eq!(tls.key_exchange, "X25519MLKEM768");
    assert!(tls.post_quantum);
    assert!(!tls.from_earlier_handshake);
}

#[tokio::test]
async fn reused_connection_is_detected_and_reports_the_earlier_handshake() {
    let port = tls_server(&[&rustls::version::TLS13]).await;
    let clients = build_clients_with(&settings());
    let client = clients.get(ClientKey::default());
    let url = format!("https://localhost:{port}/");
    get(&client, url.clone()).await.unwrap();
    let second = get(&client, url).await.unwrap();

    let t = second.meta.timeline.as_deref().unwrap();
    assert!(t.reused(), "{t:?}");
    assert_eq!(
        kinds(t),
        vec![PhaseKind::Prepare, PhaseKind::Wait, PhaseKind::Download]
    );
    let tls = second
        .meta
        .connection
        .as_deref()
        .unwrap()
        .tls
        .as_ref()
        .unwrap();
    assert!(tls.from_earlier_handshake);
    assert_eq!(tls.key_exchange, "X25519MLKEM768");
}

#[tokio::test]
async fn fresh_connection_option_never_reuses() {
    let port = tls_server(&[&rustls::version::TLS13]).await;
    let clients = build_clients_with(&settings());
    let client = clients.get(key(|o| o.fresh_connection = true));
    let url = format!("https://localhost:{port}/");
    get(&client, url.clone()).await.unwrap();
    let second = get(&client, url).await.unwrap();
    let t = second.meta.timeline.as_deref().unwrap();
    assert!(!t.reused());
    assert!(t.sum(PhaseKind::Tls).is_some());
    assert!(
        !second
            .meta
            .connection
            .unwrap()
            .tls
            .unwrap()
            .from_earlier_handshake
    );
}

#[tokio::test]
async fn disabling_post_quantum_falls_back_to_classical_key_exchange() {
    let port = tls_server(&[&rustls::version::TLS13]).await;
    let clients = build_clients_with(&settings());
    let client = clients.get(key(|o| o.disable_post_quantum = true));
    let resp = get(&client, format!("https://localhost:{port}/"))
        .await
        .unwrap();
    let tls = resp.meta.connection.unwrap().tls.unwrap();
    assert!(
        matches!(
            tls.key_exchange.as_str(),
            "X25519" | "secp256r1" | "secp384r1"
        ),
        "expected classical key exchange group, got {}",
        tls.key_exchange
    );
    assert!(!tls.post_quantum);
}

#[tokio::test]
async fn tls12_only_negotiates_tls12() {
    let port = tls_server(&[&rustls::version::TLS13, &rustls::version::TLS12]).await;
    let clients = build_clients_with(&settings());
    let client = clients.get(key(|o| o.tls_version = TlsVersionPref::Tls12));
    let resp = get(&client, format!("https://localhost:{port}/"))
        .await
        .unwrap();
    let tls = resp.meta.connection.unwrap().tls.unwrap();
    assert_eq!(tls.version, "TLS 1.2");
    assert!(
        tls.cipher_suite.starts_with("TLS_ECDHE_"),
        "{}",
        tls.cipher_suite
    );
    // 有 TLS 阶段：1.2 没有 ClientHello 里的 key share，握手起点靠随机数源
    let t = resp.meta.timeline.unwrap();
    assert!(t.sum(PhaseKind::Tls).is_some(), "{t:?}");
}

#[tokio::test]
async fn version_mismatch_fails_in_the_tls_phase() {
    let port = tls_server(&[&rustls::version::TLS13]).await;
    let clients = build_clients_with(&settings());
    let client = clients.get(key(|o| o.tls_version = TlsVersionPref::Tls12));
    let (tx, mut rx) = mpsc::channel(256);
    let draft = RequestDraft {
        method: Method::Get,
        url: format!("https://localhost:{port}/"),
        ..Default::default()
    };
    let err = execute(&client, prepare(&draft).unwrap(), Some(tx))
        .await
        .unwrap_err();
    assert!(matches!(err, RequestError::Tls(_)), "{err:?}");
    let mut last = None;
    while let Ok(ev) = rx.try_recv() {
        if let StreamEvent::Timeline(t) = ev {
            last = Some(t);
        }
    }
    let last = last.expect("timeline events");
    assert!(last.finished);
    assert_eq!(last.failed_at, Some(PhaseKind::Tls), "{last:?}");
}

#[tokio::test]
async fn plain_http_has_no_tls_phase_and_redirects_become_hops() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/from"))
        .respond_with(
            ResponseTemplate::new(302).insert_header("location", format!("{}/to", server.uri())),
        )
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/to"))
        .respond_with(ResponseTemplate::new(200).set_body_string("ok"))
        .mount(&server)
        .await;
    let clients = build_clients_with(&RequestSettings::default());
    let client = clients.get(ClientKey::default());
    let resp = get(&client, format!("{}/from", server.uri()))
        .await
        .unwrap();
    assert_eq!(resp.meta.status, 200);
    let t = resp.meta.timeline.as_deref().unwrap();
    assert!(t.sum(PhaseKind::Tls).is_none());
    assert_eq!(t.hops.len(), 2, "{t:?}");
    assert_eq!(t.hops[0].status, Some(302));
    assert_eq!(t.hops[1].status, Some(200));
    assert!(t.hops[1].url.ends_with("/to"));
    // 第二跳同一主机：连接复用
    assert!(t.hops[1].reused);
    let conn = resp.meta.connection.as_deref().unwrap();
    assert!(conn.final_url.ends_with("/to"));
    assert!(conn.tls.is_none());
    assert!(conn.remote_addr.is_some());
}

#[tokio::test]
async fn live_timeline_events_are_published() {
    let port = tls_server(&[&rustls::version::TLS13]).await;
    let clients = build_clients_with(&settings());
    let client = clients.get(ClientKey::default());
    let (tx, mut rx) = mpsc::channel(256);
    let draft = RequestDraft {
        method: Method::Get,
        url: format!("https://localhost:{port}/"),
        ..Default::default()
    };
    execute(&client, prepare(&draft).unwrap(), Some(tx))
        .await
        .unwrap();
    let mut snapshots = Vec::new();
    while let Ok(ev) = rx.try_recv() {
        if let StreamEvent::Timeline(t) = ev {
            snapshots.push(t);
        }
    }
    assert!(snapshots.len() >= 4, "{}", snapshots.len());
    // 阶段只增不减，最后一份是完成态
    assert!(
        snapshots
            .windows(2)
            .all(|w| w[0].phases.len() <= w[1].phases.len())
    );
    assert!(snapshots.last().unwrap().finished);
}

#[tokio::test]
async fn security_probe_reports_server_capabilities() {
    // 只支持 TLS 1.3、优先后量子、不协商 ALPN 的服务器
    let port = tls_server(&[&rustls::version::TLS13]).await;
    let url = url::Url::parse(&format!("https://localhost:{port}/")).unwrap();
    let direct = crate::model::ProxySettings {
        mode: crate::model::ProxyMode::None,
        ..Default::default()
    };
    let report = probe_tls(&url, &direct).await.unwrap();
    assert_eq!(report.target, format!("localhost:{port}"));
    assert!(
        matches!(report.tls12, ProbeOutcome::Unsupported(_)),
        "{:?}",
        report.tls12
    );
    assert!(
        matches!(&report.tls13, ProbeOutcome::Supported(s) if s.starts_with("TLS13_")),
        "{:?}",
        report.tls13
    );
    assert_eq!(
        report.post_quantum,
        ProbeOutcome::Supported("X25519MLKEM768".into())
    );
    assert!(!report.http2.is_supported(), "{:?}", report.http2);

    // 走代理的请求不探测
    let proxied = crate::model::ProxySettings {
        mode: crate::model::ProxyMode::Manual,
        url: "http://127.0.0.1:9".into(),
        no_proxy: String::new(),
    };
    assert_eq!(probe_tls(&url, &proxied).await, Err(ProbeError::Proxied));
}

#[tokio::test]
async fn security_probe_detects_missing_post_quantum_support() {
    // 服务端只有经典组：只提供 ML-KEM 的那次握手必然失败
    let key = KeyPair::generate().unwrap();
    let cert = CertificateParams::new(vec!["localhost".to_string()])
        .unwrap()
        .self_signed(&key)
        .unwrap();
    let mut provider = rustls::crypto::aws_lc_rs::default_provider();
    provider
        .kx_groups
        .retain(|g| !is_post_quantum_group(&format!("{:?}", g.name())));
    let config = rustls::ServerConfig::builder_with_provider(Arc::new(provider))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![cert.der().clone()],
            rustls::pki_types::PrivateKeyDer::Pkcs8(key.serialize_der().into()),
        )
        .unwrap();
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((tcp, _)) = listener.accept().await {
            let acceptor = acceptor.clone();
            tokio::spawn(async move {
                let _ = acceptor.accept(tcp).await;
            });
        }
    });
    let url = url::Url::parse(&format!("https://localhost:{port}/")).unwrap();
    let direct = crate::model::ProxySettings {
        mode: crate::model::ProxyMode::None,
        ..Default::default()
    };
    let report = probe_tls(&url, &direct).await.unwrap();
    assert!(report.tls12.is_supported());
    assert!(report.tls13.is_supported());
    assert!(
        matches!(report.post_quantum, ProbeOutcome::Unsupported(_)),
        "{:?}",
        report.post_quantum
    );
}

async fn spawn_local_udp_dns(ip: [u8; 4], ttl: u32) -> std::net::SocketAddr {
    let sock = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let addr = sock.local_addr().unwrap();
    tokio::spawn(async move {
        let mut buf = [0u8; 1024];
        loop {
            let Ok((n, peer)) = sock.recv_from(&mut buf).await else {
                break;
            };
            let mut resp = Vec::new();
            resp.extend_from_slice(&buf[0..2]);
            resp.extend_from_slice(&0x8180u16.to_be_bytes());
            resp.extend_from_slice(&1u16.to_be_bytes());
            resp.extend_from_slice(&1u16.to_be_bytes());
            resp.extend_from_slice(&0u16.to_be_bytes());
            resp.extend_from_slice(&0u16.to_be_bytes());
            let mut pos = 12;
            while pos < n && buf[pos] != 0 {
                pos += 1 + usize::from(buf[pos]);
            }
            let q_end = (pos + 5).min(n);
            resp.extend_from_slice(&buf[12..q_end]);
            resp.extend_from_slice(&[0xc0, 12]);
            resp.extend_from_slice(&1u16.to_be_bytes());
            resp.extend_from_slice(&1u16.to_be_bytes());
            resp.extend_from_slice(&ttl.to_be_bytes());
            resp.extend_from_slice(&4u16.to_be_bytes());
            resp.extend_from_slice(&ip);
            let _ = sock.send_to(&resp, peer).await;
        }
    });
    addr
}

#[tokio::test]
async fn custom_dns_populates_connection_info_and_carries_forward_on_reuse() {
    use crate::dns::DnsSource;
    use crate::model::{
        DnsIpStrategy, DnsMode, DnsProtocol, DnsServer, DnsSettings, DnsStrategy, ProxyMode,
        ProxySettings,
    };

    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/ping"))
        .respond_with(ResponseTemplate::new(200).set_body_string("pong"))
        .mount(&server)
        .await;
    let http_port = server.address().port();
    let dns_addr = spawn_local_udp_dns([127, 0, 0, 1], 90).await;

    let settings = RequestSettings {
        proxy: ProxySettings {
            mode: ProxyMode::None,
            ..Default::default()
        },
        dns: DnsSettings {
            mode: DnsMode::Custom,
            servers: vec![DnsServer::new(format!("udp://{dns_addr}"))],
            strategy: DnsStrategy::Sequential,
            ip_strategy: DnsIpStrategy::Ipv4Only,
            timeout_ms: 2000,
            cache_enabled: true,
        },
        ..Default::default()
    };
    let clients = build_clients_with(&settings);
    let client = clients.get(ClientKey::default());

    let url = format!("http://custom-dns.getcat.test:{http_port}/ping");
    let first = get(&client, url.clone()).await.unwrap();
    assert_eq!(first.meta.status, 200);
    let first_dns = first
        .meta
        .connection
        .as_deref()
        .and_then(|c| c.dns.as_ref())
        .expect("custom DNS details recorded");
    assert_eq!(first_dns.query_host, "custom-dns.getcat.test");
    assert!(!first_dns.from_earlier_connection);
    assert!(!first_dns.from_cache);
    assert_eq!(first_dns.ttl_secs, Some(90));
    assert_eq!(first_dns.resolved_ips, vec!["127.0.0.1".to_string()]);
    match &first_dns.source {
        DnsSource::Custom {
            server,
            server_ip,
            protocol,
            failed_attempts,
        } => {
            assert_eq!(*protocol, DnsProtocol::Udp);
            assert!(server.contains(&dns_addr.to_string()), "{server}");
            assert_eq!(server_ip.as_deref(), Some(dns_addr.to_string().as_str()));
            assert!(failed_attempts.is_empty());
        }
        other => panic!("expected Custom source, got {other:?}"),
    }

    // Second request reuses the keep-alive connection and carries forward DNS metadata.
    let second = get(&client, url).await.unwrap();
    assert_eq!(second.meta.status, 200);
    assert!(second.meta.timeline.as_deref().unwrap().reused());
    let second_dns = second
        .meta
        .connection
        .as_deref()
        .and_then(|c| c.dns.as_ref())
        .expect("reused connection carries earlier DNS details");
    assert!(second_dns.from_earlier_connection);
    assert_eq!(second_dns.query_host, "custom-dns.getcat.test");
}

#[tokio::test]
async fn per_request_dns_override_isolates_client_pool_and_direct_ip_reports_direct() {
    use crate::dns::DnsSource;
    use crate::model::{
        DnsIpStrategy, DnsProtocol, DnsServer, DnsStrategy, ProxyMode, ProxySettings,
        RequestDnsOverride,
    };

    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/ok"))
        .respond_with(ResponseTemplate::new(200).set_body_string("ok"))
        .mount(&server)
        .await;
    let http_port = server.address().port();
    let dns_addr = spawn_local_udp_dns([127, 0, 0, 1], 45).await;

    let settings = RequestSettings {
        proxy: ProxySettings {
            mode: ProxyMode::None,
            ..Default::default()
        },
        ..Default::default()
    };
    let clients = build_clients_with(&settings);

    // Direct IP literal reports DirectIp.
    let default_client = clients.get(ClientKey::default());
    let direct_resp = get(&default_client, format!("http://127.0.0.1:{http_port}/ok"))
        .await
        .unwrap();
    let direct_dns = direct_resp
        .meta
        .connection
        .as_deref()
        .and_then(|c| c.dns.as_ref())
        .expect("direct IP dns metadata");
    assert_eq!(direct_dns.source, DnsSource::DirectIp);

    // Per-request custom DNS override builds an isolated client using the custom server.
    let custom_key = key(|o| {
        o.dns = RequestDnsOverride::Custom {
            servers: vec![DnsServer::new(format!("udp://{dns_addr}"))],
            strategy: DnsStrategy::Sequential,
            ip_strategy: DnsIpStrategy::Ipv4Only,
            timeout_ms: 2000,
            cache_enabled: false,
        };
    });
    let override_client = clients.get(custom_key);
    let resp = get(
        &override_client,
        format!("http://override.getcat.test:{http_port}/ok"),
    )
    .await
    .unwrap();
    assert_eq!(resp.meta.status, 200);
    let dns = resp
        .meta
        .connection
        .as_deref()
        .and_then(|c| c.dns.as_ref())
        .expect("override dns metadata");
    assert!(matches!(
        dns.source,
        DnsSource::Custom {
            protocol: DnsProtocol::Udp,
            ..
        }
    ));
}
