//! HTTP/3 端到端测试：进程内的 quinn + h3 服务器（自签证书、后量子优先），
//! 验证请求 / 响应、时间轴、真实协商出的 QUIC-TLS 参数、连接复用、跳转、解压与 Cookie。

use std::sync::Arc;

use bytes::{Buf, Bytes};
use rcgen::{CertificateParams, KeyPair};

use super::*;
use crate::model::{ClientKey, KeyValue, Method, RawFormat, RequestDraft, RequestOptions};

/// 起一个 HTTP/3 服务器，返回端口。路由：
/// - `/hello`：200 `hello h3`
/// - `/echo`：原样回显请求体
/// - `/redirect`：302 → `/hello`
/// - `/gzip`：gzip 压缩的 `compressed!`
/// - `/set-cookie`：设置 `a=1`；`/cookie`：回显请求的 Cookie 头
async fn h3_server() -> u16 {
    let key = KeyPair::generate().unwrap();
    let cert = CertificateParams::new(vec!["localhost".to_string()])
        .unwrap()
        .self_signed(&key)
        .unwrap();
    let mut provider = rustls::crypto::aws_lc_rs::default_provider();
    provider
        .kx_groups
        .retain(|g| !crate::http::is_post_quantum_group(&format!("{:?}", g.name())));
    provider
        .kx_groups
        .insert(0, rustls::crypto::aws_lc_rs::kx_group::X25519MLKEM768);
    let mut tls = rustls::ServerConfig::builder_with_provider(Arc::new(provider))
        .with_protocol_versions(&[&rustls::version::TLS13])
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![cert.der().clone()],
            rustls::pki_types::PrivateKeyDer::Pkcs8(key.serialize_der().into()),
        )
        .unwrap();
    tls.alpn_protocols = vec![b"h3".to_vec()];
    let quic = quinn::crypto::rustls::QuicServerConfig::try_from(tls).unwrap();
    let config = quinn::ServerConfig::with_crypto(Arc::new(quic));
    let endpoint = quinn::Endpoint::server(config, "127.0.0.1:0".parse().unwrap()).unwrap();
    let port = endpoint.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Some(incoming) = endpoint.accept().await {
            tokio::spawn(async move {
                let Ok(conn) = incoming.await else {
                    return;
                };
                let Ok(mut h3) =
                    h3::server::Connection::<_, Bytes>::new(h3_quinn::Connection::new(conn)).await
                else {
                    return;
                };
                while let Ok(Some(resolver)) = h3.accept().await {
                    tokio::spawn(async move {
                        let Ok((req, mut stream)) = resolver.resolve_request().await else {
                            return;
                        };
                        let mut body = Vec::new();
                        while let Ok(Some(mut chunk)) = stream.recv_data().await {
                            body.extend_from_slice(&chunk.copy_to_bytes(chunk.remaining()));
                        }
                        let mut resp = http::Response::builder().status(200);
                        let payload: Bytes = match req.uri().path() {
                            "/hello" => {
                                resp = resp
                                    .header("strict-transport-security", "max-age=31536000")
                                    .header("server-timing", "app;dur=5");
                                "hello h3".into()
                            }
                            "/echo" => body.into(),
                            "/redirect" => {
                                resp = resp.status(302).header("location", "/hello");
                                Bytes::new()
                            }
                            "/gzip" => {
                                use tokio::io::AsyncReadExt;
                                let mut out = Vec::new();
                                async_compression::tokio::bufread::GzipEncoder::new(
                                    &b"compressed!"[..],
                                )
                                .read_to_end(&mut out)
                                .await
                                .unwrap();
                                resp = resp.header("content-encoding", "gzip");
                                out.into()
                            }
                            "/set-cookie" => {
                                resp = resp.header("set-cookie", "a=1; Path=/");
                                Bytes::new()
                            }
                            "/cookie" => req
                                .headers()
                                .get("cookie")
                                .map(|v| Bytes::copy_from_slice(v.as_bytes()))
                                .unwrap_or_default(),
                            _ => {
                                resp = resp.status(404);
                                Bytes::new()
                            }
                        };
                        let resp = resp
                            .header("content-length", payload.len())
                            .body(())
                            .unwrap();
                        if stream.send_response(resp).await.is_err() {
                            return;
                        }
                        if !payload.is_empty() {
                            let _ = stream.send_data(payload).await;
                        }
                        let _ = stream.finish().await;
                    });
                }
            });
        }
    });
    port
}

fn settings() -> RequestSettings {
    RequestSettings {
        verify_tls: false,
        ..RequestSettings::default()
    }
}

fn h3_key(f: impl FnOnce(&mut RequestOptions)) -> ClientKey {
    let mut opts = RequestOptions {
        http_version: HttpVersionPref::Http3,
        ..Default::default()
    };
    f(&mut opts);
    opts.client_key()
}

async fn send(client: &Client, draft: RequestDraft) -> Result<HttpResponse, RequestError> {
    execute(client, prepare(&draft).unwrap(), None).await
}

fn get(url: String) -> RequestDraft {
    RequestDraft {
        method: Method::Get,
        url,
        ..Default::default()
    }
}

fn text(resp: &HttpResponse) -> String {
    String::from_utf8(resp.body.memory().unwrap().to_vec()).unwrap()
}

#[tokio::test]
async fn get_over_http3_with_timeline_and_quic_tls_parameters() {
    let port = h3_server().await;
    let clients = build_clients_with(&settings());
    let client = clients.get(h3_key(|_| {}));
    let resp = send(&client, get(format!("https://127.0.0.1:{port}/hello")))
        .await
        .unwrap();
    assert_eq!(resp.meta.status, 200);
    assert_eq!(text(&resp), "hello h3");
    assert_eq!(resp.meta.http_version.as_deref(), Some("HTTP/3"));
    assert!(resp.meta.certificate.is_some(), "证书体检照常");
    let diagnostics = resp.meta.diagnostics.as_deref().unwrap();
    assert_eq!(diagnostics.hsts.status, HstsStatus::IpAddress);
    assert_eq!(diagnostics.hsts.raw.as_deref(), Some("max-age=31536000"));
    assert!(diagnostics.tls_verification_disabled);
    assert_eq!(diagnostics.headers, [("Server-Timing", "app;dur=5".into())]);

    let t = resp.meta.timeline.as_deref().unwrap();
    let kinds: Vec<_> = t.phases.iter().map(|p| p.kind).collect();
    for kind in [
        PhaseKind::Dns,
        PhaseKind::Tls,
        PhaseKind::Wait,
        PhaseKind::Download,
    ] {
        assert!(kinds.contains(&kind), "{kinds:?}");
    }
    assert!(!t.reused());

    let conn = resp.meta.connection.as_deref().unwrap();
    assert!(
        conn.remote_addr
            .as_deref()
            .unwrap()
            .starts_with("127.0.0.1:")
    );
    let tls = conn.tls.as_ref().expect("QUIC 握手参数");
    assert_eq!(tls.version, "TLS 1.3");
    assert_eq!(tls.key_exchange, "X25519MLKEM768");
    assert!(tls.post_quantum);
    assert!(
        tls.cipher_suite.starts_with("TLS13_"),
        "{}",
        tls.cipher_suite
    );
    assert!(!tls.from_earlier_handshake);

    // 第二个请求复用同一条 QUIC 连接：没有握手，TLS 参数来自之前那次
    let again = send(&client, get(format!("https://127.0.0.1:{port}/hello")))
        .await
        .unwrap();
    assert!(again.meta.timeline.as_deref().unwrap().reused());
    let tls = again.meta.connection.unwrap().tls.unwrap();
    assert!(tls.from_earlier_handshake);
    assert_eq!(tls.key_exchange, "X25519MLKEM768");
}

#[tokio::test]
async fn http3_options_disable_post_quantum_and_fresh_connections() {
    let port = h3_server().await;
    let clients = build_clients_with(&settings());
    let client = clients.get(h3_key(|o| {
        o.disable_post_quantum = true;
        o.fresh_connection = true;
    }));
    for _ in 0..2 {
        let resp = send(&client, get(format!("https://127.0.0.1:{port}/hello")))
            .await
            .unwrap();
        assert!(
            !resp.meta.timeline.as_deref().unwrap().reused(),
            "每次新建连接"
        );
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
}

#[tokio::test]
async fn http3_posts_bodies_follows_redirects_and_decompresses() {
    let port = h3_server().await;
    let clients = build_clients_with(&settings());
    let client = clients.get(h3_key(|_| {}));

    let echo = RequestDraft {
        method: Method::Post,
        url: format!("https://127.0.0.1:{port}/echo"),
        body: crate::model::BodyKind::Raw {
            format: RawFormat::Json,
            text: r#"{"cat":true}"#.into(),
        },
        ..Default::default()
    };
    let resp = send(&client, echo).await.unwrap();
    assert_eq!(text(&resp), r#"{"cat":true}"#);

    let resp = send(&client, get(format!("https://127.0.0.1:{port}/redirect")))
        .await
        .unwrap();
    assert_eq!(resp.meta.status, 200);
    assert_eq!(text(&resp), "hello h3");
    let t = resp.meta.timeline.as_deref().unwrap();
    assert_eq!(t.hops.len(), 2);
    assert_eq!(t.hops[0].status, Some(302));
    assert!(resp.meta.connection.unwrap().final_url.ends_with("/hello"));

    let resp = send(&client, get(format!("https://127.0.0.1:{port}/gzip")))
        .await
        .unwrap();
    assert_eq!(text(&resp), "compressed!");
    assert!(
        !resp
            .meta
            .headers
            .iter()
            .any(|(k, _)| k.eq_ignore_ascii_case("content-encoding")),
        "解压后去掉 Content-Encoding"
    );
}

#[tokio::test]
async fn http3_uses_the_shared_cookie_jar() {
    let port = h3_server().await;
    let jar = crate::cookies::SharedJar::default();
    let clients = build_clients_with_jar(&settings(), Some(&jar));
    let client = clients.get(h3_key(|_| {}));
    send(&client, get(format!("https://127.0.0.1:{port}/set-cookie")))
        .await
        .unwrap();
    let resp = send(&client, get(format!("https://127.0.0.1:{port}/cookie")))
        .await
        .unwrap();
    assert_eq!(text(&resp), "a=1");

    // 请求自己写了 Cookie 头时以它为准
    let mut draft = get(format!("https://127.0.0.1:{port}/cookie"));
    draft.headers = vec![KeyValue::new("Cookie", "mine=2")];
    assert_eq!(text(&send(&client, draft).await.unwrap()), "mine=2");
}

#[tokio::test]
async fn http3_rejects_what_it_cannot_do() {
    let clients = build_clients_with(&settings());
    // 明文 http 没有 QUIC
    let err = send(
        &clients.get(h3_key(|_| {})),
        get("http://127.0.0.1:1/".to_string()),
    )
    .await
    .unwrap_err();
    assert!(matches!(err, RequestError::Unsupported(_)), "{err:?}");

    // QUIC 只有 TLS 1.3
    let err = send(
        &clients.get(h3_key(|o| o.tls_version = TlsVersionPref::Tls12)),
        get("https://127.0.0.1:1/".to_string()),
    )
    .await
    .unwrap_err();
    assert!(matches!(err, RequestError::Tls(_)), "{err:?}");

    // 走代理的请求不能用 HTTP/3
    let proxied = RequestSettings {
        proxy: ProxySettings {
            mode: ProxyMode::Manual,
            url: "http://127.0.0.1:8888".into(),
            no_proxy: String::new(),
        },
        ..settings()
    };
    let err = send(
        &build_clients_with(&proxied).get(h3_key(|_| {})),
        get("https://example.com/".to_string()),
    )
    .await
    .unwrap_err();
    assert!(matches!(err, RequestError::Unsupported(_)), "{err:?}");
}

#[tokio::test]
async fn h3_retry_after_cancel_reuses_client() {
    let port = h3_server().await;
    let clients = build_clients_with(&settings());
    let client = clients.get(h3_key(|_| {}));
    let draft = get(format!("https://127.0.0.1:{port}/hello"));
    // Keep the first dial pending until its caller cancels it.
    let lock = super::tls_config::QUIC_SINK.handshake.lock().await;
    let mut leader = Box::pin(send(&client, draft.clone()));
    let mut follower = Box::pin(send(&client, draft.clone()));
    assert!(futures::poll!(&mut leader).is_pending());
    assert!(futures::poll!(&mut follower).is_pending());
    drop(leader);
    drop(lock);

    let retry = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        tokio::join!(follower, send(&client, draft))
    })
    .await
    .expect("both an existing waiter and a new request should recover");
    assert_eq!(retry.0.unwrap().meta.status, 200);
    assert_eq!(retry.1.unwrap().meta.status, 200);
}
