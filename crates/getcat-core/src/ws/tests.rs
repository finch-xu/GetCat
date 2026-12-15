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

#[test]
fn ws_request_from_draft_injects_auth_and_headers() {
    use crate::model::{AuthConfig, KeyValue, RequestDraft};
    let draft = RequestDraft {
        url: "wss://chat.example.com/live".into(),
        params: vec![KeyValue::new("room", "1")],
        headers: vec![KeyValue::new("X-Client", "getcat")],
        auth: AuthConfig::Bearer {
            token: "abc".into(),
        },
        ..Default::default()
    };
    let req = request_from_draft(&draft, false, Duration::from_secs(3)).unwrap();
    assert_eq!(req.url, "wss://chat.example.com/live?room=1");
    assert!(req.headers.contains(&("X-Client".into(), "getcat".into())));
    assert!(
        req.headers
            .contains(&("Authorization".into(), "Bearer abc".into()))
    );
    assert!(!req.verify_tls);
    assert_eq!(req.timeout, Duration::from_secs(3));

    // 请求体不参与握手：带着非法 GraphQL 变量的草稿也能连
    let draft = RequestDraft {
        url: "ws://localhost:1/".into(),
        body: crate::model::BodyKind::GraphQl {
            query: "{a}".into(),
            variables: "not json".into(),
            operation_name: String::new(),
        },
        ..Default::default()
    };
    assert!(request_from_draft(&draft, true, Duration::from_secs(1)).is_ok());
}

#[test]
fn is_websocket_url_detects_scheme() {
    assert!(is_websocket_url("ws://a"));
    assert!(is_websocket_url("  WSS://a/b"));
    assert!(!is_websocket_url("https://a"));
    assert!(!is_websocket_url("{{base}}/ws"));
    assert!(is_websocket_url("ws://"));
    assert!(!is_websocket_url("wé"));
}

/// 握手后什么都不做、也不回 Close 的服务器；连接结束时发信号
async fn silent_server() -> (String, tokio::sync::oneshot::Receiver<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (tx, rx) = tokio::sync::oneshot::channel();
    tokio::spawn(async move {
        let (tcp, _) = listener.accept().await.unwrap();
        let mut ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
        // 只读不写：收到 Close 也不回应（不再 poll 就不会自动回 Close）
        while let Some(Ok(msg)) = ws.next().await {
            if msg.is_close() {
                // 挂住，直到对端断开 TCP
                let mut raw = ws.into_inner();
                let mut buf = [0u8; 64];
                use tokio::io::AsyncReadExt;
                while raw.read(&mut buf).await.map(|n| n > 0).unwrap_or(false) {}
                break;
            }
        }
        let _ = tx.send(());
    });
    (format!("ws://{addr}/"), rx)
}

#[tokio::test]
async fn ws_dropping_events_closes_connection() {
    let (url, closed) = silent_server().await;
    let session = connect(request(&url)).await.unwrap();
    let WsSession { outgoing, events } = session;
    drop(events);
    tokio::time::timeout(Duration::from_secs(5), closed)
        .await
        .expect("丢弃事件接收端后连接应被关闭")
        .unwrap();
    drop(outgoing);
}

#[tokio::test]
async fn ws_close_gives_up_on_silent_server() {
    let (url, closed) = silent_server().await;
    let mut session = connect(request(&url)).await.unwrap();
    let _opened = next(&mut session).await;
    session.outgoing.send(WsOutgoing::Close).await.unwrap();
    match tokio::time::timeout(Duration::from_secs(8), session.events.recv())
        .await
        .expect("关闭应在宽限期后结束")
    {
        Some(WsEvent::Closed { code, .. }) => assert_eq!(code, None),
        other => panic!("{other:?}"),
    }
    tokio::time::timeout(Duration::from_secs(5), closed)
        .await
        .unwrap()
        .unwrap();
}
