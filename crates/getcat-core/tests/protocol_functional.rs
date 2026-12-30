//! On-demand end-to-end functional test suite for gRPC, GraphQL (+ Subscriptions),
//! Socket.IO, and MQTT.
//!
//! All tests in this file are `#[ignore]`d so default `cargo test` runs remain fast and
//! deterministic. Trigger them manually on demand via:
//!
//! ```bash
//! ./scripts/test-protocols.sh          # run all 4 protocol functional tests
//! ./scripts/test-protocols.sh grpc     # run only gRPC
//! ./scripts/test-protocols.sh graphql  # run only GraphQL
//! ./scripts/test-protocols.sh socketio # run only Socket.IO
//! ./scripts/test-protocols.sh mqtt     # run only MQTT
//! ```
//!
//! Optional environment overrides:
//! - `GETCAT_TEST_GRPC_URL`: also run Server Reflection against an external gRPC endpoint.
//! - `GETCAT_TEST_MQTT_URL`: also run a live pub/sub roundtrip against an external MQTT broker.
#![allow(clippy::unwrap_used)]

use std::sync::Arc;
use std::time::Duration;

use ::http::{HeaderMap, HeaderValue, Response, StatusCode};
use futures::{SinkExt, StreamExt};
use getcat_core::graphql::subscription::{GqlSubEvent, GqlSubProtocol, GqlSubRequest, subscribe};
use getcat_core::graphql::{GraphQlOpKind, active_operation_kind, complete, schema_from_response};
use getcat_core::grpc::{
    GrpcCallRequest, GrpcFrameDecoder, GrpcMethodKind, GrpcSchema, GrpcStatus, GrpcStreamCmd,
    GrpcStreamEvent, encode_grpc_frame, fetch_reflection_schema, invoke_unary, start_stream,
};
use getcat_core::http;
use getcat_core::model::{
    BodyKind, Method, MqttQos, MqttSettings, MqttSubscription, MqttVersion, RequestDraft,
    SocketIoTransport, SocketIoVersion,
};
use getcat_core::mqtt::{self, MqttCmd, MqttDir, MqttEvent, MqttRequest};
use getcat_core::socketio::{self, SocketIoCmd, SocketIoEvent, SocketIoRequest};
use prost::Message as _;
use prost::encoding::{WireType, decode_key, decode_varint, encode_key, encode_varint};
use prost_reflect::prost_types::FileDescriptorSet;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_tungstenite::accept_hdr_async;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::handshake::server::{Request, Response as WsResponse};

const GRPC_PROTO: &str = r#"
syntax = "proto3";
package functional.v1;

message PingReq {
  string text = 1;
  int32 seq = 2;
}

message PingResp {
  string reply = 1;
  int32 seq = 2;
}

service FunctionalService {
  rpc Echo (PingReq) returns (PingResp);
  rpc StreamReplies (PingReq) returns (stream PingResp);
  rpc CollectRequests (stream PingReq) returns (PingResp);
  rpc Duplex (stream PingReq) returns (stream PingResp);
}
"#;

#[tokio::test]
#[ignore = "manual protocol functional test; run via scripts/test-protocols.sh"]
async fn functional_grpc_unary_streaming_and_reflection() {
    let dir = tempfile::tempdir().unwrap();
    let proto_path = dir.path().join("functional.proto");
    std::fs::write(&proto_path, GRPC_PROTO).unwrap();
    let schema =
        Arc::new(GrpcSchema::from_proto_files(std::slice::from_ref(&proto_path), &[]).unwrap());
    let fds = protox::compile(&[proto_path], [dir.path()]).unwrap();

    let services = schema.services();
    assert_eq!(services.len(), 1);
    assert_eq!(services[0].methods.len(), 4);
    assert_eq!(services[0].methods[0].kind, GrpcMethodKind::Unary);
    assert_eq!(services[0].methods[1].kind, GrpcMethodKind::ServerStreaming);
    assert_eq!(services[0].methods[2].kind, GrpcMethodKind::ClientStreaming);
    assert_eq!(services[0].methods[3].kind, GrpcMethodKind::BidiStreaming);

    let sample = schema
        .sample_input_json("functional.v1.FunctionalService", "Echo")
        .unwrap();
    assert!(sample.contains("\"text\""));

    let addr = spawn_grpc_server(fds).await;
    let url = format!("grpc://{addr}");

    // 1. Server Reflection discovery
    let reflected = fetch_reflection_schema(&url, &[], false, false, Duration::from_secs(5))
        .await
        .unwrap();
    assert_eq!(
        reflected.services()[0].full_name,
        "functional.v1.FunctionalService"
    );

    // 2. Unary + gzip
    let unary = invoke_unary(
        &schema,
        &GrpcCallRequest {
            url: url.clone(),
            service: "functional.v1.FunctionalService".into(),
            method: "Echo".into(),
            message_json: r#"{"text":"meow","seq":10}"#.into(),
            metadata: vec![("x-client".into(), "getcat".into())],
            use_tls: false,
            verify_tls: false,
            gzip: true,
            timeout: Duration::from_secs(5),
            proxy: getcat_core::model::ProxySettings::default(),
            custom_ca_certs: Vec::new(),
            client_certs: Vec::new(),
        },
    )
    .await
    .unwrap();
    assert_eq!(unary.status, GrpcStatus::OK);
    let out: Value = serde_json::from_str(&unary.json).unwrap();
    assert_eq!(out["reply"], "echo:meow");
    assert_eq!(out["seq"], 11);

    // 3. Server Streaming
    let mut server_stream = start_stream(
        schema.clone(),
        GrpcCallRequest {
            url: url.clone(),
            service: "functional.v1.FunctionalService".into(),
            method: "StreamReplies".into(),
            message_json: r#"{"text":"tick","seq":1}"#.into(),
            metadata: Vec::new(),
            use_tls: false,
            verify_tls: false,
            gzip: false,
            timeout: Duration::from_secs(5),
            proxy: getcat_core::model::ProxySettings::default(),
            custom_ca_certs: Vec::new(),
            client_certs: Vec::new(),
        },
    )
    .await
    .unwrap();
    let mut server_msgs = Vec::new();
    while let Some(ev) = server_stream.events.recv().await {
        match ev {
            GrpcStreamEvent::Message { json, .. } => server_msgs.push(json),
            GrpcStreamEvent::Trailers { status, .. } => {
                assert_eq!(status, GrpcStatus::OK);
                break;
            }
            GrpcStreamEvent::Error(e) => panic!("server stream error: {e}"),
            _ => {}
        }
    }
    assert_eq!(server_msgs.len(), 3);

    // 4. Client Streaming
    let mut client_stream = start_stream(
        schema.clone(),
        GrpcCallRequest {
            url: url.clone(),
            service: "functional.v1.FunctionalService".into(),
            method: "CollectRequests".into(),
            message_json: String::new(),
            metadata: Vec::new(),
            use_tls: false,
            verify_tls: false,
            gzip: false,
            timeout: Duration::from_secs(5),
            proxy: getcat_core::model::ProxySettings::default(),
            custom_ca_certs: Vec::new(),
            client_certs: Vec::new(),
        },
    )
    .await
    .unwrap();
    client_stream
        .outgoing
        .send(GrpcStreamCmd::SendJson(r#"{"text":"a","seq":1}"#.into()))
        .await
        .unwrap();
    client_stream
        .outgoing
        .send(GrpcStreamCmd::SendJson(r#"{"text":"b","seq":2}"#.into()))
        .await
        .unwrap();
    client_stream
        .outgoing
        .send(GrpcStreamCmd::HalfClose)
        .await
        .unwrap();
    let mut collected = Vec::new();
    while let Some(ev) = client_stream.events.recv().await {
        match ev {
            GrpcStreamEvent::Message { json, .. } => collected.push(json),
            GrpcStreamEvent::Trailers { status, .. } => {
                assert_eq!(status, GrpcStatus::OK);
                break;
            }
            GrpcStreamEvent::Error(e) => panic!("client stream error: {e}"),
            _ => {}
        }
    }
    assert_eq!(collected.len(), 1);
    assert!(collected[0].contains("\"seq\": 2"));

    // 5. Bidirectional Streaming
    let mut bidi = start_stream(
        schema,
        GrpcCallRequest {
            url,
            service: "functional.v1.FunctionalService".into(),
            method: "Duplex".into(),
            message_json: String::new(),
            metadata: Vec::new(),
            use_tls: false,
            verify_tls: false,
            gzip: false,
            timeout: Duration::from_secs(5),
            proxy: getcat_core::model::ProxySettings::default(),
            custom_ca_certs: Vec::new(),
            client_certs: Vec::new(),
        },
    )
    .await
    .unwrap();
    bidi.outgoing
        .send(GrpcStreamCmd::SendJson(r#"{"text":"ping","seq":7}"#.into()))
        .await
        .unwrap();
    bidi.outgoing.send(GrpcStreamCmd::HalfClose).await.unwrap();
    let mut duplex_msgs = Vec::new();
    while let Some(ev) = bidi.events.recv().await {
        match ev {
            GrpcStreamEvent::Message { json, .. } => duplex_msgs.push(json),
            GrpcStreamEvent::Trailers { status, .. } => {
                assert_eq!(status, GrpcStatus::OK);
                break;
            }
            GrpcStreamEvent::Error(e) => panic!("bidi error: {e}"),
            _ => {}
        }
    }
    assert_eq!(duplex_msgs.len(), 1);
    assert!(duplex_msgs[0].contains("duplex:ping"));

    if let Ok(ext_url) = std::env::var("GETCAT_TEST_GRPC_URL") {
        let ext_schema = fetch_reflection_schema(
            &ext_url,
            &[],
            ext_url.starts_with("grpcs://"),
            false,
            Duration::from_secs(10),
        )
        .await
        .unwrap();
        assert!(!ext_schema.services().is_empty());
    }
}

#[tokio::test]
#[ignore = "manual protocol functional test; run via scripts/test-protocols.sh"]
async fn functional_graphql_query_introspection_and_subscription() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    tokio::spawn(async move {
        // 1. Introspection HTTP POST
        let (mut tcp, _) = listener.accept().await.unwrap();
        let mut buf = [0u8; 4096];
        let _ = tcp.read(&mut buf).await.unwrap();
        let schema_json = json!({
            "data": {
                "__schema": {
                    "queryType": { "name": "Query" },
                    "subscriptionType": { "name": "Subscription" },
                    "types": [
                        {
                            "kind": "OBJECT",
                            "name": "Query",
                            "fields": [{
                                "name": "cat",
                                "args": [],
                                "type": { "kind": "OBJECT", "name": "Cat", "ofType": null }
                            }]
                        },
                        {
                            "kind": "OBJECT",
                            "name": "Cat",
                            "fields": [{
                                "name": "name",
                                "args": [],
                                "type": { "kind": "SCALAR", "name": "String", "ofType": null }
                            }]
                        },
                        {
                            "kind": "OBJECT",
                            "name": "Subscription",
                            "fields": [{
                                "name": "ticks",
                                "args": [],
                                "type": { "kind": "SCALAR", "name": "Int", "ofType": null }
                            }]
                        }
                    ]
                }
            }
        })
        .to_string();
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            schema_json.len(),
            schema_json
        );
        tcp.write_all(resp.as_bytes()).await.unwrap();
        drop(tcp);

        // 2. Named Query HTTP POST
        let (mut tcp, _) = listener.accept().await.unwrap();
        let n = tcp.read(&mut buf).await.unwrap();
        let req_text = String::from_utf8_lossy(&buf[..n]);
        assert!(
            req_text.contains("\"operationName\":\"GetCat\""),
            "{req_text}"
        );
        let query_resp = r#"{"data":{"cat":{"name":"Miso"}}}"#;
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            query_resp.len(),
            query_resp
        );
        tcp.write_all(resp.as_bytes()).await.unwrap();
        drop(tcp);

        // 3. WebSocket Subscription (graphql-transport-ws)
        let (tcp, _) = listener.accept().await.unwrap();
        let mut ws = accept_hdr_async(tcp, |req: &Request, mut resp: WsResponse| {
            if let Some(p) = req.headers().get("sec-websocket-protocol") {
                resp.headers_mut()
                    .insert("sec-websocket-protocol", p.clone());
            }
            Ok(resp)
        })
        .await
        .unwrap();
        let init: Value =
            serde_json::from_str(ws.next().await.unwrap().unwrap().to_text().unwrap()).unwrap();
        assert_eq!(init["type"], "connection_init");
        ws.send(Message::Text(r#"{"type":"connection_ack"}"#.into()))
            .await
            .unwrap();
        let sub: Value =
            serde_json::from_str(ws.next().await.unwrap().unwrap().to_text().unwrap()).unwrap();
        assert_eq!(sub["type"], "subscribe");
        let id = sub["id"].as_str().unwrap().to_string();
        ws.send(Message::Text(
            json!({"id": id, "type": "next", "payload": {"data": {"ticks": 1}}})
                .to_string()
                .into(),
        ))
        .await
        .unwrap();
        ws.send(Message::Text(
            json!({"id": id, "type": "next", "payload": {"data": {"ticks": 2}}})
                .to_string()
                .into(),
        ))
        .await
        .unwrap();
        // Wait for client complete (unsubscribe)
        let stop: Value =
            serde_json::from_str(ws.next().await.unwrap().unwrap().to_text().unwrap()).unwrap();
        assert_eq!(stop["type"], "complete");
    });

    // Introspection & completion
    let intro_draft = RequestDraft {
        method: Method::Post,
        url: format!("http://{addr}/graphql"),
        body: BodyKind::GraphQl {
            query: getcat_core::graphql::INTROSPECTION_QUERY.into(),
            variables: String::new(),
            operation_name: String::new(),
        },
        ..Default::default()
    };
    let http_client = http::build_client();
    let intro_req = http::prepare(&intro_draft).unwrap();
    let intro_resp = http::execute(&http_client, intro_req, None).await.unwrap();
    let schema = schema_from_response(intro_resp.body.memory().unwrap()).unwrap();
    let comp = complete(
        &schema,
        "query GetCat { cat { na",
        "query GetCat { cat { na".len(),
    );
    assert_eq!(comp.items[0].name, "name");

    // Named operation query
    let doc = "query GetCat { cat { name } }\nsubscription WatchTicks { ticks }";
    assert_eq!(active_operation_kind(doc, "GetCat"), GraphQlOpKind::Query);
    assert_eq!(
        active_operation_kind(doc, "WatchTicks"),
        GraphQlOpKind::Subscription
    );
    let q_draft = RequestDraft {
        method: Method::Post,
        url: format!("http://{addr}/graphql"),
        body: BodyKind::GraphQl {
            query: doc.into(),
            variables: String::new(),
            operation_name: "GetCat".into(),
        },
        ..Default::default()
    };
    let q_req = http::prepare(&q_draft).unwrap();
    let q_resp = http::execute(&http_client, q_req, None).await.unwrap();
    assert_eq!(
        q_resp.body.memory().unwrap(),
        br#"{"data":{"cat":{"name":"Miso"}}}"#
    );

    // Subscription stream + unsubscribe
    let mut sub = subscribe(GqlSubRequest {
        url: format!("http://{addr}/graphql"),
        headers: Vec::new(),
        query: doc.into(),
        variables: None,
        operation_name: Some("WatchTicks".into()),
        connection_init_payload: None,
        protocol: GqlSubProtocol::GraphqlTransportWs,
        verify_tls: false,
        timeout: Duration::from_secs(5),
        proxy: getcat_core::model::ProxySettings::default(),
        custom_ca_certs: Vec::new(),
        client_certs: Vec::new(),
    })
    .await
    .unwrap();
    assert!(matches!(
        sub.events.recv().await.unwrap(),
        GqlSubEvent::Connected
    ));
    assert!(matches!(
        sub.events.recv().await.unwrap(),
        GqlSubEvent::Next { data_json, .. } if data_json.contains("\"ticks\": 1")
    ));
    assert!(matches!(
        sub.events.recv().await.unwrap(),
        GqlSubEvent::Next { data_json, .. } if data_json.contains("\"ticks\": 2")
    ));
    sub.stop_tx.send(()).await.unwrap();
    assert!(matches!(
        sub.events.recv().await.unwrap(),
        GqlSubEvent::Closed { .. }
    ));
}

#[tokio::test]
#[ignore = "manual protocol functional test; run via scripts/test-protocols.sh"]
async fn functional_socketio_v4_upgrade_and_ws_only() {
    use getcat_core::socketio::protocol::{EngineOpen, EnginePacket, SocketIoPacket};

    for use_polling_upgrade in [false, true] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        tokio::spawn(async move {
            if use_polling_upgrade {
                let (mut tcp, _) = listener.accept().await.unwrap();
                let mut buf = [0u8; 4096];
                let _ = tcp.read(&mut buf).await.unwrap();
                let open = EnginePacket::Open(EngineOpen {
                    sid: "eio-poll-sid".into(),
                    upgrades: vec!["websocket".into()],
                    ping_interval: 25_000,
                    ping_timeout: 20_000,
                })
                .encode();
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    open.len(),
                    open
                );
                tcp.write_all(resp.as_bytes()).await.unwrap();
                drop(tcp);
            }

            let (tcp, _) = listener.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
            if use_polling_upgrade {
                assert_eq!(
                    ws.next().await.unwrap().unwrap().to_text().unwrap(),
                    "2probe"
                );
                ws.send(Message::Text("3probe".into())).await.unwrap();
                assert_eq!(ws.next().await.unwrap().unwrap().to_text().unwrap(), "5");
            } else {
                let open = EnginePacket::Open(EngineOpen {
                    sid: "eio-ws-sid".into(),
                    upgrades: Vec::new(),
                    ping_interval: 25_000,
                    ping_timeout: 20_000,
                })
                .encode();
                ws.send(Message::Text(open.into())).await.unwrap();
            }

            let conn = ws.next().await.unwrap().unwrap();
            let EnginePacket::Message(raw) = EnginePacket::decode(conn.to_text().unwrap()).unwrap()
            else {
                panic!("expected Engine.IO message");
            };
            let SocketIoPacket::Connect { namespace, auth } = SocketIoPacket::decode(&raw).unwrap()
            else {
                panic!("expected Socket.IO connect");
            };
            assert_eq!(namespace, "/functional");
            assert_eq!(auth.unwrap()["key"], "cat-token");

            let ack = EnginePacket::Message(
                SocketIoPacket::Connect {
                    namespace: "/functional".into(),
                    auth: Some(json!({"sid": "sio-ns-sid"})),
                }
                .encode(),
            )
            .encode();
            ws.send(Message::Text(ack.into())).await.unwrap();

            let msg = ws.next().await.unwrap().unwrap();
            let EnginePacket::Message(raw_ev) =
                EnginePacket::decode(msg.to_text().unwrap()).unwrap()
            else {
                panic!("expected event");
            };
            let SocketIoPacket::Event {
                namespace,
                ack_id: Some(id),
                event,
                args,
            } = SocketIoPacket::decode(&raw_ev).unwrap()
            else {
                panic!("expected ackable event");
            };
            let ack_pkt = EnginePacket::Message(
                SocketIoPacket::Ack {
                    namespace,
                    ack_id: id,
                    args: vec![json!({"received": event, "count": args.len()})],
                }
                .encode(),
            )
            .encode();
            ws.send(Message::Text(ack_pkt.into())).await.unwrap();
            // Keep session open until client disconnects.
            if let Some(Ok(Message::Text(text))) = ws.next().await
                && let Ok(EnginePacket::Message(raw)) = EnginePacket::decode(&text)
            {
                assert!(matches!(
                    SocketIoPacket::decode(&raw),
                    Ok(SocketIoPacket::Disconnect { namespace }) if namespace == "/functional"
                ));
            }
        });

        let mut sess = socketio::connect(SocketIoRequest {
            url: format!("http://{addr}"),
            path: "/socket.io".into(),
            namespace: "/functional".into(),
            version: SocketIoVersion::V4,
            transport: if use_polling_upgrade {
                SocketIoTransport::PollingThenUpgrade
            } else {
                SocketIoTransport::WebSocketOnly
            },
            auth_json: r#"{"key":"cat-token"}"#.into(),
            headers: Vec::new(),
            verify_tls: false,
            timeout: Duration::from_secs(5),
        })
        .await
        .unwrap();

        assert!(matches!(
            sess.events.recv().await.unwrap(),
            SocketIoEvent::Connected { sid, .. } if sid == "sio-ns-sid"
        ));
        sess.outgoing
            .send(SocketIoCmd::Emit {
                event: "hello".into(),
                args_json: r#"{"ok":true}"#.into(),
                expect_ack: true,
            })
            .await
            .unwrap();
        assert!(matches!(
            sess.events.recv().await.unwrap(),
            SocketIoEvent::Sent { event, ack_id: Some(1), .. } if event == "hello"
        ));
        assert!(matches!(
            sess.events.recv().await.unwrap(),
            SocketIoEvent::Ack { id: 1, args_json, .. } if args_json.contains("hello")
        ));
        sess.outgoing.send(SocketIoCmd::Disconnect).await.unwrap();
    }
}

#[tokio::test]
#[ignore = "manual protocol functional test; run via scripts/test-protocols.sh"]
async fn functional_mqtt_v311_and_v5_pubsub() {
    for (version, v5) in [(MqttVersion::V311, false), (MqttVersion::V5, true)] {
        let addr = spawn_mqtt_broker(v5).await;
        let mut sess = mqtt::connect(MqttRequest {
            url: format!("mqtt://{addr}"),
            settings: MqttSettings {
                version,
                client_id: "getcat-func".into(),
                subscriptions: vec![MqttSubscription {
                    topic: "func/topic".into(),
                    qos: MqttQos::AtLeastOnce,
                    enabled: true,
                }],
                ..Default::default()
            },
            verify_tls: false,
            timeout: Duration::from_secs(5),
            custom_ca_certs: Vec::new(),
            client_certs: Vec::new(),
        })
        .await
        .unwrap();

        let mut got_conn = false;
        let mut got_sub = false;
        for _ in 0..2 {
            match sess.events.recv().await.unwrap() {
                MqttEvent::Connected { .. } => got_conn = true,
                MqttEvent::Subscribed { topic, .. } if topic == "func/topic" => got_sub = true,
                other => panic!("unexpected event: {other:?}"),
            }
        }
        assert!(got_conn && got_sub);

        sess.outgoing
            .send(MqttCmd::Publish {
                topic: "func/topic".into(),
                payload: br#"{"ok":1}"#.to_vec(),
                qos: MqttQos::AtLeastOnce,
                retain: true,
            })
            .await
            .unwrap();

        let mut got_pub = false;
        let mut got_recv = false;
        for _ in 0..2 {
            match sess.events.recv().await.unwrap() {
                MqttEvent::Message(m) if m.dir == MqttDir::Published => got_pub = true,
                MqttEvent::Message(m) if m.dir == MqttDir::Received => {
                    assert_eq!(m.payload, br#"{"ok":1}"#);
                    got_recv = true;
                }
                other => panic!("unexpected event: {other:?}"),
            }
        }
        assert!(got_pub && got_recv);
        sess.outgoing.send(MqttCmd::Disconnect).await.unwrap();
    }

    if let Ok(ext_url) = std::env::var("GETCAT_TEST_MQTT_URL") {
        let mut sess = mqtt::connect(MqttRequest {
            url: ext_url,
            settings: MqttSettings {
                subscriptions: vec![MqttSubscription {
                    topic: "getcat/functional/test".into(),
                    qos: MqttQos::AtMostOnce,
                    enabled: true,
                }],
                ..Default::default()
            },
            verify_tls: false,
            timeout: Duration::from_secs(10),
            custom_ca_certs: Vec::new(),
            client_certs: Vec::new(),
        })
        .await
        .unwrap();
        while let Some(ev) = sess.events.recv().await {
            if matches!(ev, MqttEvent::Connected { .. }) {
                break;
            }
        }
        sess.outgoing.send(MqttCmd::Disconnect).await.unwrap();
    }
}

async fn spawn_grpc_server(fds: FileDescriptorSet) -> std::net::SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let fds = Arc::new(fds);
    tokio::spawn(async move {
        loop {
            let Ok((tcp, _)) = listener.accept().await else {
                break;
            };
            let fds = fds.clone();
            tokio::spawn(async move {
                let mut conn = h2::server::handshake(tcp).await.unwrap();
                while let Some(Ok((req, mut respond))) = conn.accept().await {
                    let fds = fds.clone();
                    tokio::spawn(async move {
                        let path = req.uri().path().to_string();
                        let req_gzip = req
                            .headers()
                            .get("grpc-encoding")
                            .and_then(|v| v.to_str().ok())
                            .is_some_and(|v| v == "gzip");
                        let mut body = req.into_body();
                        let mut decoder = GrpcFrameDecoder::new(req_gzip);
                        let schema = GrpcSchema::from_file_descriptor_set((*fds).clone()).unwrap();

                        match path.as_str() {
                            "/functional.v1.FunctionalService/Echo" => {
                                let frames = read_frames(&mut body, &mut decoder).await;
                                let in_msg = prost_reflect::DynamicMessage::decode(
                                    schema
                                        .method("functional.v1.FunctionalService", "Echo")
                                        .unwrap()
                                        .input(),
                                    &frames[0][..],
                                )
                                .unwrap();
                                let v = serde_json::to_value(&in_msg).unwrap();
                                let out = json!({
                                    "reply": format!("echo:{}", v["text"].as_str().unwrap_or("")),
                                    "seq": v["seq"].as_i64().unwrap_or(0) + 1
                                })
                                .to_string();
                                let mut de = serde_json::Deserializer::from_str(&out);
                                let msg = prost_reflect::DynamicMessage::deserialize(
                                    schema
                                        .method("functional.v1.FunctionalService", "Echo")
                                        .unwrap()
                                        .output(),
                                    &mut de,
                                )
                                .unwrap();
                                let frame =
                                    encode_grpc_frame(&msg.encode_to_vec(), req_gzip).unwrap();
                                let mut resp = Response::new(());
                                *resp.status_mut() = StatusCode::OK;
                                resp.headers_mut().insert(
                                    "content-type",
                                    HeaderValue::from_static("application/grpc"),
                                );
                                if req_gzip {
                                    resp.headers_mut()
                                        .insert("grpc-encoding", HeaderValue::from_static("gzip"));
                                }
                                let mut send = respond.send_response(resp, false).unwrap();
                                send.send_data(frame, false).unwrap();
                                let mut trailers = HeaderMap::new();
                                trailers.insert("grpc-status", HeaderValue::from_static("0"));
                                send.send_trailers(trailers).unwrap();
                            }
                            "/functional.v1.FunctionalService/StreamReplies" => {
                                let _ = read_frames(&mut body, &mut decoder).await;
                                let out_desc = schema
                                    .method("functional.v1.FunctionalService", "StreamReplies")
                                    .unwrap()
                                    .output();
                                let mut resp = Response::new(());
                                resp.headers_mut().insert(
                                    "content-type",
                                    HeaderValue::from_static("application/grpc"),
                                );
                                let mut send = respond.send_response(resp, false).unwrap();
                                for n in 1..=3 {
                                    let j =
                                        json!({"reply": format!("tick-{n}"), "seq": n}).to_string();
                                    let mut de = serde_json::Deserializer::from_str(&j);
                                    let msg = prost_reflect::DynamicMessage::deserialize(
                                        out_desc.clone(),
                                        &mut de,
                                    )
                                    .unwrap();
                                    send.send_data(
                                        encode_grpc_frame(&msg.encode_to_vec(), false).unwrap(),
                                        false,
                                    )
                                    .unwrap();
                                }
                                let mut trailers = HeaderMap::new();
                                trailers.insert("grpc-status", HeaderValue::from_static("0"));
                                send.send_trailers(trailers).unwrap();
                            }
                            "/functional.v1.FunctionalService/CollectRequests" => {
                                let frames = read_frames(&mut body, &mut decoder).await;
                                let out_desc = schema
                                    .method("functional.v1.FunctionalService", "CollectRequests")
                                    .unwrap()
                                    .output();
                                let j =
                                    json!({"reply": "collected", "seq": frames.len()}).to_string();
                                let mut de = serde_json::Deserializer::from_str(&j);
                                let msg =
                                    prost_reflect::DynamicMessage::deserialize(out_desc, &mut de)
                                        .unwrap();
                                let mut resp = Response::new(());
                                resp.headers_mut().insert(
                                    "content-type",
                                    HeaderValue::from_static("application/grpc"),
                                );
                                let mut send = respond.send_response(resp, false).unwrap();
                                send.send_data(
                                    encode_grpc_frame(&msg.encode_to_vec(), false).unwrap(),
                                    false,
                                )
                                .unwrap();
                                let mut trailers = HeaderMap::new();
                                trailers.insert("grpc-status", HeaderValue::from_static("0"));
                                send.send_trailers(trailers).unwrap();
                            }
                            "/functional.v1.FunctionalService/Duplex" => {
                                let in_desc = schema
                                    .method("functional.v1.FunctionalService", "Duplex")
                                    .unwrap()
                                    .input();
                                let out_desc = schema
                                    .method("functional.v1.FunctionalService", "Duplex")
                                    .unwrap()
                                    .output();
                                let mut resp = Response::new(());
                                resp.headers_mut().insert(
                                    "content-type",
                                    HeaderValue::from_static("application/grpc"),
                                );
                                let mut send = respond.send_response(resp, false).unwrap();
                                while let Some(Ok(chunk)) = body.data().await {
                                    let _ = body.flow_control().release_capacity(chunk.len());
                                    decoder.push(&chunk);
                                    while let Some(raw) = decoder.next_frame().unwrap() {
                                        let in_msg = prost_reflect::DynamicMessage::decode(
                                            in_desc.clone(),
                                            &raw[..],
                                        )
                                        .unwrap();
                                        let v = serde_json::to_value(&in_msg).unwrap();
                                        let j = json!({
                                            "reply": format!("duplex:{}", v["text"].as_str().unwrap_or("")),
                                            "seq": v["seq"].as_i64().unwrap_or(0)
                                        })
                                        .to_string();
                                        let mut de = serde_json::Deserializer::from_str(&j);
                                        let msg = prost_reflect::DynamicMessage::deserialize(
                                            out_desc.clone(),
                                            &mut de,
                                        )
                                        .unwrap();
                                        send.send_data(
                                            encode_grpc_frame(&msg.encode_to_vec(), false).unwrap(),
                                            false,
                                        )
                                        .unwrap();
                                    }
                                }
                                let mut trailers = HeaderMap::new();
                                trailers.insert("grpc-status", HeaderValue::from_static("0"));
                                send.send_trailers(trailers).unwrap();
                            }
                            "/grpc.reflection.v1.ServerReflection/ServerReflectionInfo" => {
                                let mut resp = Response::new(());
                                resp.headers_mut().insert(
                                    "content-type",
                                    HeaderValue::from_static("application/grpc"),
                                );
                                let mut send = respond.send_response(resp, false).unwrap();
                                while let Some(Ok(chunk)) = body.data().await {
                                    let _ = body.flow_control().release_capacity(chunk.len());
                                    decoder.push(&chunk);
                                    while let Some(raw) = decoder.next_frame().unwrap() {
                                        let reply = reflection_reply(&raw, &fds);
                                        send.send_data(
                                            encode_grpc_frame(&reply, false).unwrap(),
                                            false,
                                        )
                                        .unwrap();
                                    }
                                }
                                let mut trailers = HeaderMap::new();
                                trailers.insert("grpc-status", HeaderValue::from_static("0"));
                                send.send_trailers(trailers).unwrap();
                            }
                            _ => {
                                let mut resp = Response::new(());
                                resp.headers_mut()
                                    .insert("grpc-status", HeaderValue::from_static("12"));
                                let _ = respond.send_response(resp, true);
                            }
                        }
                    });
                }
            });
        }
    });
    addr
}

async fn read_frames(body: &mut h2::RecvStream, decoder: &mut GrpcFrameDecoder) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    while let Some(Ok(chunk)) = body.data().await {
        let _ = body.flow_control().release_capacity(chunk.len());
        decoder.push(&chunk);
        while let Some(f) = decoder.next_frame().unwrap() {
            out.push(f);
        }
    }
    out
}

fn reflection_reply(req: &[u8], fds: &FileDescriptorSet) -> Vec<u8> {
    let mut slice = req;
    let mut tag_hit = 0u32;
    let mut query_str = String::new();
    while !slice.is_empty() {
        let (tag, wire) = decode_key(&mut slice).unwrap();
        if wire == WireType::LengthDelimited {
            let len = decode_varint(&mut slice).unwrap() as usize;
            let (head, tail) = slice.split_at(len);
            slice = tail;
            if matches!(tag, 3 | 4 | 7) {
                tag_hit = tag;
                query_str = String::from_utf8_lossy(head).into_owned();
            }
        }
    }
    let mut out = Vec::new();
    match tag_hit {
        7 => {
            let mut list_inner = Vec::new();
            let mut svc_msg = Vec::new();
            let name = b"functional.v1.FunctionalService";
            encode_key(1, WireType::LengthDelimited, &mut svc_msg);
            encode_varint(name.len() as u64, &mut svc_msg);
            svc_msg.extend_from_slice(name);
            encode_key(1, WireType::LengthDelimited, &mut list_inner);
            encode_varint(svc_msg.len() as u64, &mut list_inner);
            list_inner.extend_from_slice(&svc_msg);
            encode_key(6, WireType::LengthDelimited, &mut out);
            encode_varint(list_inner.len() as u64, &mut out);
            out.extend_from_slice(&list_inner);
        }
        3 | 4 => {
            let mut fd_inner = Vec::new();
            for f in &fds.file {
                let matches = if tag_hit == 3 {
                    f.name.as_deref() == Some(query_str.as_str())
                } else {
                    f.name.as_deref() == Some("functional.proto")
                };
                if matches {
                    let encoded = f.encode_to_vec();
                    encode_key(1, WireType::LengthDelimited, &mut fd_inner);
                    encode_varint(encoded.len() as u64, &mut fd_inner);
                    fd_inner.extend_from_slice(&encoded);
                }
            }
            encode_key(4, WireType::LengthDelimited, &mut out);
            encode_varint(fd_inner.len() as u64, &mut out);
            out.extend_from_slice(&fd_inner);
        }
        _ => {}
    }
    out
}

async fn read_mqtt_packet(stream: &mut tokio::net::TcpStream) -> Option<(u8, Vec<u8>)> {
    let mut hdr = [0u8; 1];
    if stream.read_exact(&mut hdr).await.is_err() {
        return None;
    }
    let mut rem_len = 0usize;
    let mut mult = 1usize;
    loop {
        let mut b = [0u8; 1];
        if stream.read_exact(&mut b).await.is_err() {
            return None;
        }
        rem_len += ((b[0] & 0x7F) as usize) * mult;
        if (b[0] & 0x80) == 0 {
            break;
        }
        mult *= 128;
    }
    let mut body = vec![0u8; rem_len];
    if rem_len > 0 && stream.read_exact(&mut body).await.is_err() {
        return None;
    }
    Some((hdr[0], body))
}

async fn spawn_mqtt_broker(v5: bool) -> std::net::SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        let Some((hdr, _)) = read_mqtt_packet(&mut sock).await else {
            return;
        };
        assert_eq!(hdr >> 4, 1);
        if v5 {
            sock.write_all(&[0x20, 0x03, 0x00, 0x00, 0x00])
                .await
                .unwrap();
        } else {
            sock.write_all(&[0x20, 0x02, 0x00, 0x00]).await.unwrap();
        }
        while let Some((hdr, body)) = read_mqtt_packet(&mut sock).await {
            match hdr >> 4 {
                8 => {
                    let pkt_id = [body[0], body[1]];
                    if v5 {
                        sock.write_all(&[0x90, 0x04, pkt_id[0], pkt_id[1], 0x00, 0x01])
                            .await
                            .unwrap();
                    } else {
                        sock.write_all(&[0x90, 0x03, pkt_id[0], pkt_id[1], 0x01])
                            .await
                            .unwrap();
                    }
                }
                3 => {
                    let qos = (hdr >> 1) & 0x03;
                    let tlen = u16::from_be_bytes([body[0], body[1]]) as usize;
                    let topic = &body[2..2 + tlen];
                    let mut idx = 2 + tlen;
                    if qos > 0 {
                        let pkt_id = [body[idx], body[idx + 1]];
                        idx += 2;
                        if v5 {
                            sock.write_all(&[0x40, 0x03, pkt_id[0], pkt_id[1], 0x00])
                                .await
                                .unwrap();
                        } else {
                            sock.write_all(&[0x40, 0x02, pkt_id[0], pkt_id[1]])
                                .await
                                .unwrap();
                        }
                    }
                    if v5 {
                        let prop_len = body[idx] as usize;
                        idx += 1 + prop_len;
                    }
                    let msg = &body[idx..];
                    let mut echo = Vec::new();
                    let rem = 2 + topic.len() + usize::from(v5) + msg.len();
                    echo.push(0x30);
                    echo.push(rem as u8);
                    echo.extend_from_slice(&(topic.len() as u16).to_be_bytes());
                    echo.extend_from_slice(topic);
                    if v5 {
                        echo.push(0x00);
                    }
                    echo.extend_from_slice(msg);
                    sock.write_all(&echo).await.unwrap();
                }
                12 => sock.write_all(&[0xD0, 0x00]).await.unwrap(),
                14 => break,
                _ => {}
            }
        }
    });
    addr
}
