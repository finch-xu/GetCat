use super::*;
use futures::{SinkExt, StreamExt};
use std::sync::{Arc, Mutex};
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::handshake::server::{Request, Response};
use tokio_tungstenite::tungstenite::protocol::CloseFrame;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;

/// 进程内回显服务器：收到 "close-me" 时以 4001 / "bye" 关闭；记录握手请求头。
#[allow(clippy::result_large_err)] // 回调签名由 tungstenite 规定
async fn echo_server() -> (String, Arc<Mutex<Vec<(String, String)>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let seen2 = seen.clone();
    tokio::spawn(async move {
        while let Ok((tcp, _)) = listener.accept().await {
            let seen = seen2.clone();
            tokio::spawn(async move {
                let cb = |req: &Request, resp: Response| {
                    let mut s = seen.lock().unwrap();
                    for (k, v) in req.headers() {
                        s.push((k.to_string(), v.to_str().unwrap_or("").to_string()));
                    }
                    Ok(resp)
                };
                let mut ws = tokio_tungstenite::accept_hdr_async(tcp, cb).await.unwrap();
                while let Some(Ok(msg)) = ws.next().await {
                    match msg {
                        Message::Text(t) if t.as_str() == "close-me" => {
                            let _ = ws
                                .close(Some(CloseFrame {
                                    code: CloseCode::from(4001),
                                    reason: "bye".into(),
                                }))
                                .await;
                        }
                        Message::Text(_) | Message::Binary(_) => {
                            let _ = ws.send(msg).await;
                        }
                        _ => {}
                    }
                }
            });
        }
    });
    (format!("ws://{addr}/socket"), seen)
}

fn request(url: &str) -> WsRequest {
    WsRequest {
        url: url.to_string(),
        headers: Vec::new(),
        verify_tls: true,
        timeout: Duration::from_secs(5),
    }
}

async fn next(session: &mut WsSession) -> WsEvent {
    tokio::time::timeout(Duration::from_secs(5), session.events.recv())
        .await
        .expect("事件超时")
        .expect("通道已关闭")
}

#[tokio::test]
async fn ws_echo_round_trip() {
    let (url, _) = echo_server().await;
    let mut session = connect(request(&url)).await.unwrap();
    match next(&mut session).await {
        WsEvent::Opened { status, .. } => assert_eq!(status, 101),
        other => panic!("应先收到 Opened：{other:?}"),
    }
    session
        .outgoing
        .send(WsOutgoing::Text("hello".into()))
        .await
        .unwrap();
    let sent = next(&mut session).await;
    let WsEvent::Message(m) = sent else {
        panic!("{sent:?}")
    };
    assert_eq!(m.dir, WsDir::Sent);
    assert_eq!(m.kind, WsKind::Text);
    assert_eq!(m.data, b"hello");
    let recv = next(&mut session).await;
    let WsEvent::Message(m) = recv else {
        panic!("{recv:?}")
    };
    assert_eq!(m.dir, WsDir::Received);
    assert_eq!(m.data, b"hello");

    session
        .outgoing
        .send(WsOutgoing::Binary(vec![0, 159, 146, 150]))
        .await
        .unwrap();
    let _sent = next(&mut session).await;
    let WsEvent::Message(m) = next(&mut session).await else {
        panic!()
    };
    assert_eq!(m.kind, WsKind::Binary);
    assert_eq!(m.data, vec![0, 159, 146, 150]);
}

#[tokio::test]
async fn ws_sends_custom_headers() {
    let (url, seen) = echo_server().await;
    let mut req = request(&url);
    req.headers = vec![
        ("Authorization".into(), "Bearer t0k".into()),
        ("X-Trace".into(), "abc".into()),
    ];
    let mut session = connect(req).await.unwrap();
    assert!(matches!(next(&mut session).await, WsEvent::Opened { .. }));
    let seen = seen.lock().unwrap().clone();
    assert!(seen.contains(&("authorization".into(), "Bearer t0k".into())));
    assert!(seen.contains(&("x-trace".into(), "abc".into())));
}

#[tokio::test]
async fn ws_close_reports_code() {
    let (url, _) = echo_server().await;
    let mut session = connect(request(&url)).await.unwrap();
    let _opened = next(&mut session).await;
    session
        .outgoing
        .send(WsOutgoing::Text("close-me".into()))
        .await
        .unwrap();
    let _sent = next(&mut session).await;
    match next(&mut session).await {
        WsEvent::Closed { code, reason } => {
            assert_eq!(code, Some(4001));
            assert_eq!(reason, "bye");
        }
        other => panic!("应收到 Closed：{other:?}"),
    }
    // 关闭后后台任务结束，事件通道随之关闭
    let end = tokio::time::timeout(Duration::from_secs(5), session.events.recv())
        .await
        .unwrap();
    assert!(end.is_none());
}

#[tokio::test]
async fn ws_client_close_ends_session() {
    let (url, _) = echo_server().await;
    let mut session = connect(request(&url)).await.unwrap();
    let _opened = next(&mut session).await;
    session.outgoing.send(WsOutgoing::Close).await.unwrap();
    match next(&mut session).await {
        WsEvent::Closed { code, .. } => assert_eq!(code, Some(1000)),
        other => panic!("应收到 Closed：{other:?}"),
    }
}

#[tokio::test]
async fn ws_connect_error_is_reported() {
    // 没有监听的端口
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    let err = connect(request(&format!("ws://127.0.0.1:{port}/")))
        .await
        .unwrap_err();
    assert!(matches!(err, WsError::Connect(_)), "{err:?}");

    // 普通 HTTP 服务回 404：握手失败带状态码
    let server = wiremock::MockServer::start().await;
    let url = server.uri().replacen("http://", "ws://", 1);
    let err = connect(request(&url)).await.unwrap_err();
    assert!(matches!(err, WsError::Http { status: 404 }), "{err:?}");

    // 非 ws 协议
    let err = connect(request("http://example.com/")).await.unwrap_err();
    assert!(matches!(err, WsError::InvalidUrl(_)), "{err:?}");
}

/// 自签证书的 wss 回显服务器（只回一条消息）
async fn wss_server() -> u16 {
    let key = rcgen::KeyPair::generate().unwrap();
    let cert = rcgen::CertificateParams::new(vec!["localhost".to_string()])
        .unwrap()
        .self_signed(&key)
        .unwrap();
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let config = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![cert.der().clone()],
            rustls::pki_types::PrivateKeyDer::Pkcs8(key.serialize_der().into()),
        )
        .unwrap();
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((tcp, _)) = listener.accept().await {
            let acceptor = acceptor.clone();
            tokio::spawn(async move {
                let Ok(tls) = acceptor.accept(tcp).await else {
                    return;
                };
                let Ok(mut ws) = tokio_tungstenite::accept_async(tls).await else {
                    return;
                };
                if let Some(Ok(msg)) = ws.next().await {
                    let _ = ws.send(msg).await;
                }
            });
        }
    });
    port
}

#[tokio::test]
async fn wss_verify_setting_controls_self_signed() {
    let port = wss_server().await;
    let url = format!("wss://localhost:{port}/");
    // 默认校验：自签证书被拒
    let err = connect(request(&url)).await.unwrap_err();
    assert!(matches!(err, WsError::Connect(_)), "{err:?}");
    // 关闭校验：可连接并收发
    let mut req = request(&url);
    req.verify_tls = false;
    let mut session = connect(req).await.unwrap();
    assert!(matches!(next(&mut session).await, WsEvent::Opened { .. }));
    session
        .outgoing
        .send(WsOutgoing::Text("tls".into()))
        .await
        .unwrap();
    let _sent = next(&mut session).await;
    let WsEvent::Message(m) = next(&mut session).await else {
        panic!()
    };
    assert_eq!(m.data, b"tls");
}
