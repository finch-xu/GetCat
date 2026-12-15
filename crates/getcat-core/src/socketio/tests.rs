use std::time::Duration;

use futures::{SinkExt, StreamExt};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_tungstenite::accept_async;
use tokio_tungstenite::tungstenite::Message;

use super::protocol::{
    EngineOpen, EnginePacket, SocketIoPacket, decode_polling_payload, encode_polling_payload,
};
use super::*;

#[test]
fn engine_and_socketio_wire_roundtrip() {
    let open = EnginePacket::Open(EngineOpen {
        sid: "abc123".into(),
        upgrades: vec!["websocket".into()],
        ping_interval: 25_000,
        ping_timeout: 20_000,
    });
    assert_eq!(EnginePacket::decode(&open.encode()).unwrap(), open);

    let v4_poll = encode_polling_payload(
        &[
            open.clone(),
            EnginePacket::Message(
                SocketIoPacket::Event {
                    namespace: "/chat".into(),
                    ack_id: Some(7),
                    event: "msg".into(),
                    args: vec![serde_json::json!({"hi": 1})],
                }
                .encode(),
            ),
        ],
        SocketIoVersion::V4,
    );
    let decoded_v4 = decode_polling_payload(&v4_poll, SocketIoVersion::V4).unwrap();
    assert_eq!(decoded_v4.len(), 2);

    let v3_poll = encode_polling_payload(
        &[open.clone(), EnginePacket::Ping("".into())],
        SocketIoVersion::V3,
    );
    let decoded_v3 = decode_polling_payload(&v3_poll, SocketIoVersion::V3).unwrap();
    assert_eq!(decoded_v3.len(), 2);

    let sio = SocketIoPacket::Event {
        namespace: "/admin".into(),
        ack_id: Some(3),
        event: "alert".into(),
        args: vec![serde_json::json!("ok"), serde_json::json!(42)],
    };
    assert_eq!(SocketIoPacket::decode(&sio.encode()).unwrap(), sio);
}

async fn spawn_mock_socketio_server(require_upgrade: bool) -> std::net::SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    tokio::spawn(async move {
        if require_upgrade {
            // 1. Handle HTTP polling GET first
            let (mut tcp, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 4096];
            let _ = tcp.read(&mut buf).await.unwrap();
            let open = EnginePacket::Open(EngineOpen {
                sid: "poll-sid-1".into(),
                upgrades: vec!["websocket".into()],
                ping_interval: 25_000,
                ping_timeout: 20_000,
            })
            .encode();
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/plain; charset=UTF-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                open.len(),
                open
            );
            tcp.write_all(resp.as_bytes()).await.unwrap();
            drop(tcp);
        }

        // 2. Accept WebSocket upgrade
        let (tcp, _) = listener.accept().await.unwrap();
        let mut ws = accept_async(tcp).await.unwrap();

        if require_upgrade {
            let probe = ws.next().await.unwrap().unwrap();
            assert_eq!(probe.to_text().unwrap(), "2probe");
            ws.send(Message::Text("3probe".into())).await.unwrap();
            let upgrade = ws.next().await.unwrap().unwrap();
            assert_eq!(upgrade.to_text().unwrap(), "5");
        } else {
            let open = EnginePacket::Open(EngineOpen {
                sid: "ws-sid-1".into(),
                upgrades: Vec::new(),
                ping_interval: 25_000,
                ping_timeout: 20_000,
            })
            .encode();
            ws.send(Message::Text(open.into())).await.unwrap();
        }

        // Expect Socket.IO CONNECT
        let conn_msg = ws.next().await.unwrap().unwrap();
        let EnginePacket::Message(sio_raw) =
            EnginePacket::decode(conn_msg.to_text().unwrap()).unwrap()
        else {
            panic!("expected EIO message");
        };
        let SocketIoPacket::Connect { namespace, auth } = SocketIoPacket::decode(&sio_raw).unwrap()
        else {
            panic!("expected SIO connect");
        };
        assert_eq!(namespace, "/chat");
        assert_eq!(auth.unwrap()["token"], "abc");

        let conn_ack = SocketIoPacket::Connect {
            namespace: "/chat".into(),
            auth: Some(serde_json::json!({"sid": "ns-sid-9"})),
        };
        ws.send(Message::Text(
            EnginePacket::Message(conn_ack.encode()).encode().into(),
        ))
        .await
        .unwrap();

        // Send welcome event from server
        let welcome = SocketIoPacket::Event {
            namespace: "/chat".into(),
            ack_id: None,
            event: "welcome".into(),
            args: vec![serde_json::json!({"room": "general"})],
        };
        ws.send(Message::Text(
            EnginePacket::Message(welcome.encode()).encode().into(),
        ))
        .await
        .unwrap();

        // Expect emit with ack -> send ack back
        while let Some(Ok(Message::Text(txt))) = ws.next().await {
            match EnginePacket::decode(&txt) {
                Ok(EnginePacket::Message(raw)) => match SocketIoPacket::decode(&raw) {
                    Ok(SocketIoPacket::Event {
                        namespace,
                        ack_id: Some(id),
                        event,
                        args,
                    }) => {
                        let ack = SocketIoPacket::Ack {
                            namespace,
                            ack_id: id,
                            args: vec![serde_json::json!({"echo": event, "args": args})],
                        };
                        ws.send(Message::Text(
                            EnginePacket::Message(ack.encode()).encode().into(),
                        ))
                        .await
                        .unwrap();
                    }
                    Ok(SocketIoPacket::Disconnect { .. }) => break,
                    _ => {}
                },
                Ok(EnginePacket::Close) => break,
                _ => {}
            }
        }
    });
    addr
}

#[tokio::test]
async fn socketio_ws_only_and_polling_upgrade_both_work() {
    for require_upgrade in [false, true] {
        let addr = spawn_mock_socketio_server(require_upgrade).await;
        let transport = if require_upgrade {
            SocketIoTransport::PollingThenUpgrade
        } else {
            SocketIoTransport::WebSocketOnly
        };
        let mut sess = connect(SocketIoRequest {
            url: format!("http://{addr}"),
            path: "/socket.io".into(),
            namespace: "/chat".into(),
            version: SocketIoVersion::V4,
            transport,
            auth_json: r#"{"token":"abc"}"#.into(),
            headers: Vec::new(),
            verify_tls: false,
            timeout: Duration::from_secs(5),
        })
        .await
        .unwrap();

        let ev0 = sess.events.recv().await.unwrap();
        assert!(matches!(
            &ev0,
            SocketIoEvent::Connected { sid, namespace, .. } if sid == "ns-sid-9" && namespace == "/chat"
        ));

        let ev1 = sess.events.recv().await.unwrap();
        assert!(matches!(
            &ev1,
            SocketIoEvent::Received { event, .. } if event == "welcome"
        ));

        sess.outgoing
            .send(SocketIoCmd::Emit {
                event: "ping".into(),
                args_json: r#"{"n":1}"#.into(),
                expect_ack: true,
            })
            .await
            .unwrap();

        let ev2 = sess.events.recv().await.unwrap();
        assert!(
            matches!(&ev2, SocketIoEvent::Sent { event, ack_id: Some(1), .. } if event == "ping")
        );

        let ev3 = sess.events.recv().await.unwrap();
        assert!(matches!(
            &ev3,
            SocketIoEvent::Ack { id: 1, args_json, .. } if args_json.contains("echo")
        ));

        sess.outgoing.send(SocketIoCmd::Disconnect).await.unwrap();
    }
}
