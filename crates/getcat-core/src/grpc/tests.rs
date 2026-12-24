use std::sync::Arc;
use std::time::Duration;

use http::{HeaderMap, HeaderValue, Response, StatusCode};
use prost::Message as _;
use prost::encoding::{WireType, encode_key, encode_varint};
use prost_reflect::ReflectMessage;
use prost_reflect::prost_types::FileDescriptorSet;
use tokio::net::TcpListener;

use super::*;
use crate::model::{GrpcSettings, KeyValue, RequestDraft, RequestKind};

const TEST_PROTO: &str = r#"
syntax = "proto3";
package echo.v1;

import "google/protobuf/timestamp.proto";

message EchoRequest {
  string message = 1;
  int32 count = 2;
  repeated string tags = 3;
  google.protobuf.Timestamp sent_at = 4;
}

message EchoReply {
  string reply = 1;
  int32 count = 2;
}

service EchoService {
  rpc SayHello (EchoRequest) returns (EchoReply);
  rpc ServerTicks (EchoRequest) returns (stream EchoReply);
  rpc CollectNotes (stream EchoRequest) returns (EchoReply);
  rpc Chat (stream EchoRequest) returns (stream EchoReply);
}
"#;

fn compile_test_proto() -> (
    tempfile::TempDir,
    std::path::PathBuf,
    GrpcSchema,
    FileDescriptorSet,
) {
    let dir = tempfile::tempdir().unwrap();
    let proto_path = dir.path().join("echo.proto");
    std::fs::write(&proto_path, TEST_PROTO).unwrap();
    let schema = GrpcSchema::from_proto_files(std::slice::from_ref(&proto_path), &[]).unwrap();
    let fds = protox::compile(std::slice::from_ref(&proto_path), [dir.path()]).unwrap();
    (dir, proto_path, schema, fds)
}

async fn spawn_mock_grpc_server(
    fds: FileDescriptorSet,
    only_v1alpha: bool,
) -> std::net::SocketAddr {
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
                        let trace_hdr = req
                            .headers()
                            .get("x-trace")
                            .and_then(|v| v.to_str().ok())
                            .unwrap_or("")
                            .to_string();

                        let mut body = req.into_body();
                        let mut decoder = GrpcFrameDecoder::new(req_gzip);

                        match path.as_str() {
                            "/echo.v1.EchoService/SayHello" => {
                                let frames = read_all_frames(&mut body, &mut decoder).await;
                                if trace_hdr == "fail" {
                                    let mut resp = Response::new(());
                                    *resp.status_mut() = StatusCode::OK;
                                    resp.headers_mut().insert(
                                        "content-type",
                                        HeaderValue::from_static("application/grpc"),
                                    );
                                    resp.headers_mut()
                                        .insert("grpc-status", HeaderValue::from_static("3"));
                                    resp.headers_mut().insert(
                                        "grpc-message",
                                        HeaderValue::from_static("invalid%20argument"),
                                    );
                                    let _ = respond.send_response(resp, true);
                                    return;
                                }
                                let schema =
                                    GrpcSchema::from_file_descriptor_set((*fds).clone()).unwrap();
                                let in_msg = prost_reflect::DynamicMessage::decode(
                                    schema
                                        .method("echo.v1.EchoService", "SayHello")
                                        .unwrap()
                                        .input(),
                                    &frames[0][..],
                                )
                                .unwrap();
                                let v = serde_json::to_value(&in_msg).unwrap();
                                let reply_json = serde_json::json!({
                                    "reply": format!("hello {}", v["message"].as_str().unwrap_or("")),
                                    "count": v["count"].as_i64().unwrap_or(0) + 1
                                })
                                .to_string();
                                // Swap encode/decode by encoding EchoReply via EchoService.SayHello output? Use prost raw or dynamic:
                                let mut out_msg = prost_reflect::DynamicMessage::new(
                                    schema
                                        .method("echo.v1.EchoService", "SayHello")
                                        .unwrap()
                                        .output(),
                                );
                                let mut de = serde_json::Deserializer::from_str(&reply_json);
                                out_msg = prost_reflect::DynamicMessage::deserialize(
                                    ReflectMessage::descriptor(&out_msg),
                                    &mut de,
                                )
                                .unwrap();
                                let frame =
                                    encode_grpc_frame(&out_msg.encode_to_vec(), req_gzip).unwrap();
                                let mut resp = Response::new(());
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
                            "/echo.v1.EchoService/ServerTicks" => {
                                let _ = read_all_frames(&mut body, &mut decoder).await;
                                let schema =
                                    GrpcSchema::from_file_descriptor_set((*fds).clone()).unwrap();
                                let out_desc = schema
                                    .method("echo.v1.EchoService", "ServerTicks")
                                    .unwrap()
                                    .output();
                                let mut resp = Response::new(());
                                resp.headers_mut().insert(
                                    "content-type",
                                    HeaderValue::from_static("application/grpc"),
                                );
                                let mut send = respond.send_response(resp, false).unwrap();
                                for n in 1..=3 {
                                    let j = serde_json::json!({ "reply": format!("tick-{n}"), "count": n }).to_string();
                                    let mut de = serde_json::Deserializer::from_str(&j);
                                    let msg = prost_reflect::DynamicMessage::deserialize(
                                        out_desc.clone(),
                                        &mut de,
                                    )
                                    .unwrap();
                                    let frame =
                                        encode_grpc_frame(&msg.encode_to_vec(), false).unwrap();
                                    send.send_data(frame, false).unwrap();
                                }
                                let mut trailers = HeaderMap::new();
                                trailers.insert("grpc-status", HeaderValue::from_static("0"));
                                send.send_trailers(trailers).unwrap();
                            }
                            "/echo.v1.EchoService/CollectNotes" => {
                                let frames = read_all_frames(&mut body, &mut decoder).await;
                                let schema =
                                    GrpcSchema::from_file_descriptor_set((*fds).clone()).unwrap();
                                let out_desc = schema
                                    .method("echo.v1.EchoService", "CollectNotes")
                                    .unwrap()
                                    .output();
                                let j = serde_json::json!({
                                    "reply": format!("received {}", frames.len()),
                                    "count": frames.len()
                                })
                                .to_string();
                                let mut de = serde_json::Deserializer::from_str(&j);
                                let msg =
                                    prost_reflect::DynamicMessage::deserialize(out_desc, &mut de)
                                        .unwrap();
                                let frame = encode_grpc_frame(&msg.encode_to_vec(), false).unwrap();
                                let mut resp = Response::new(());
                                resp.headers_mut().insert(
                                    "content-type",
                                    HeaderValue::from_static("application/grpc"),
                                );
                                let mut send = respond.send_response(resp, false).unwrap();
                                send.send_data(frame, false).unwrap();
                                let mut trailers = HeaderMap::new();
                                trailers.insert("grpc-status", HeaderValue::from_static("0"));
                                send.send_trailers(trailers).unwrap();
                            }
                            "/echo.v1.EchoService/Chat" => {
                                let schema =
                                    GrpcSchema::from_file_descriptor_set((*fds).clone()).unwrap();
                                let out_desc = schema
                                    .method("echo.v1.EchoService", "Chat")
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
                                            schema
                                                .method("echo.v1.EchoService", "Chat")
                                                .unwrap()
                                                .input(),
                                            &raw[..],
                                        )
                                        .unwrap();
                                        let val = serde_json::to_value(&in_msg).unwrap();
                                        let j = serde_json::json!({
                                            "reply": format!("echo: {}", val["message"].as_str().unwrap_or("")),
                                            "count": val["count"].as_i64().unwrap_or(0)
                                        }).to_string();
                                        let mut de = serde_json::Deserializer::from_str(&j);
                                        let out = prost_reflect::DynamicMessage::deserialize(
                                            out_desc.clone(),
                                            &mut de,
                                        )
                                        .unwrap();
                                        let frame =
                                            encode_grpc_frame(&out.encode_to_vec(), false).unwrap();
                                        send.send_data(frame, false).unwrap();
                                    }
                                }
                                let mut trailers = HeaderMap::new();
                                trailers.insert("grpc-status", HeaderValue::from_static("0"));
                                send.send_trailers(trailers).unwrap();
                            }
                            "/grpc.reflection.v1.ServerReflection/ServerReflectionInfo"
                                if only_v1alpha =>
                            {
                                let mut resp = Response::new(());
                                resp.headers_mut()
                                    .insert("grpc-status", HeaderValue::from_static("12"));
                                resp.headers_mut().insert(
                                    "grpc-message",
                                    HeaderValue::from_static("use v1alpha"),
                                );
                                let _ = respond.send_response(resp, true);
                            }
                            "/grpc.reflection.v1.ServerReflection/ServerReflectionInfo"
                            | "/grpc.reflection.v1alpha.ServerReflection/ServerReflectionInfo" => {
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
                                        let reply = build_reflection_reply(&raw, &fds);
                                        let frame = encode_grpc_frame(&reply, false).unwrap();
                                        send.send_data(frame, false).unwrap();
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

async fn read_all_frames(
    body: &mut h2::RecvStream,
    decoder: &mut GrpcFrameDecoder,
) -> Vec<Vec<u8>> {
    let mut frames = Vec::new();
    while let Some(Ok(chunk)) = body.data().await {
        let _ = body.flow_control().release_capacity(chunk.len());
        decoder.push(&chunk);
        while let Some(f) = decoder.next_frame().unwrap() {
            frames.push(f);
        }
    }
    frames
}

/// Minimal ServerReflectionResponse builder for mock server tests.
fn build_reflection_reply(req_bytes: &[u8], fds: &FileDescriptorSet) -> Vec<u8> {
    use prost::encoding::decode_key;
    let mut slice = req_bytes;
    let mut tag_hit = 0u32;
    let mut query_str = String::new();
    while !slice.is_empty() {
        let (tag, wire) = decode_key(&mut slice).unwrap();
        if wire == WireType::LengthDelimited {
            let len = prost::encoding::decode_varint(&mut slice).unwrap() as usize;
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
            // list_services_response (field 6) -> repeated ServiceResponse (field 1 { name = 1 })
            let mut list_inner = Vec::new();
            let mut svc_msg = Vec::new();
            encode_key(1, WireType::LengthDelimited, &mut svc_msg);
            let name = b"echo.v1.EchoService";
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
            // file_descriptor_response (field 4) -> repeated bytes (field 1)
            let mut fd_inner = Vec::new();
            for f in &fds.file {
                let matches = if tag_hit == 3 {
                    f.name.as_deref() == Some(query_str.as_str())
                } else {
                    f.name.as_deref() == Some("echo.proto")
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

#[test]
fn protox_compiles_proto_and_generates_sample_json() {
    let (_dir, _path, schema, _) = compile_test_proto();
    let services = schema.services();
    assert_eq!(services.len(), 1);
    assert_eq!(services[0].full_name, "echo.v1.EchoService");
    assert_eq!(services[0].methods.len(), 4);
    assert_eq!(services[0].methods[0].kind, GrpcMethodKind::Unary);
    assert_eq!(services[0].methods[1].kind, GrpcMethodKind::ServerStreaming);
    assert_eq!(services[0].methods[2].kind, GrpcMethodKind::ClientStreaming);
    assert_eq!(services[0].methods[3].kind, GrpcMethodKind::BidiStreaming);

    let sample = schema
        .sample_input_json("echo.v1.EchoService", "SayHello")
        .unwrap();
    let val: serde_json::Value = serde_json::from_str(&sample).unwrap();
    assert!(val.get("message").is_some());
    assert!(val.get("tags").unwrap().is_array());
    assert_eq!(val["sentAt"], "1970-01-01T00:00:00Z");
}

#[test]
fn endpoint_parsing_and_grpcurl_generation() {
    let ep = parse_grpc_endpoint("grpcs://api.example.com", false).unwrap();
    assert!(ep.use_tls);
    assert_eq!(ep.port, 443);
    assert_eq!(ep.authority, "api.example.com:443");

    let ep2 = parse_grpc_endpoint("127.0.0.1:50051", false).unwrap();
    assert!(!ep2.use_tls);
    assert_eq!(ep2.port, 50051);

    let draft = RequestDraft {
        kind: RequestKind::Grpc,
        url: "127.0.0.1:50051".into(),
        headers: vec![KeyValue::new("x-api-key", "secret")],
        grpc: GrpcSettings {
            service: "echo.v1.EchoService".into(),
            method: "SayHello".into(),
            message: r#"{"message":"hi"}"#.into(),
            ..Default::default()
        },
        ..Default::default()
    };
    let cmd = format_grpcurl(&draft);
    assert!(cmd.contains("-plaintext"), "{cmd}");
    assert!(cmd.contains("-H 'x-api-key: secret'"), "{cmd}");
    assert!(cmd.contains("echo.v1.EchoService/SayHello"), "{cmd}");
}

#[tokio::test]
async fn grpc_unary_gzip_and_error_status_work() {
    let (_dir, _path, schema, fds) = compile_test_proto();
    let addr = spawn_mock_grpc_server(fds, false).await;

    let resp = invoke_unary(
        &schema,
        &GrpcCallRequest {
            url: format!("grpc://{addr}"),
            service: "echo.v1.EchoService".into(),
            method: "SayHello".into(),
            message_json: r#"{"message":"getcat","count":7}"#.into(),
            metadata: Vec::new(),
            use_tls: false,
            verify_tls: false,
            gzip: true,
            timeout: Duration::from_secs(5),
            proxy: crate::model::ProxySettings::default(),
            custom_ca_certs: Vec::new(),
            client_certs: Vec::new(),
        },
    )
    .await
    .unwrap();
    assert_eq!(resp.status, GrpcStatus::OK);
    let out: serde_json::Value = serde_json::from_str(&resp.json).unwrap();
    assert_eq!(out["reply"], "hello getcat");
    assert_eq!(out["count"], 8);

    // Trailers-only error response
    let err_resp = invoke_unary(
        &schema,
        &GrpcCallRequest {
            url: format!("grpc://{addr}"),
            service: "echo.v1.EchoService".into(),
            method: "SayHello".into(),
            message_json: r#"{"message":"bad"}"#.into(),
            metadata: vec![("x-trace".into(), "fail".into())],
            use_tls: false,
            verify_tls: false,
            gzip: false,
            timeout: Duration::from_secs(5),
            proxy: crate::model::ProxySettings::default(),
            custom_ca_certs: Vec::new(),
            client_certs: Vec::new(),
        },
    )
    .await
    .unwrap();
    assert_eq!(err_resp.status, GrpcStatus::INVALID_ARGUMENT);
    assert_eq!(err_resp.grpc_message, "invalid argument");
}

#[tokio::test]
async fn grpc_streaming_patterns_and_reflection_work() {
    let (_dir, _path, schema, fds) = compile_test_proto();
    let schema = Arc::new(schema);
    let addr = spawn_mock_grpc_server(fds.clone(), false).await;

    // Server streaming
    let mut s_sess = start_stream(
        schema.clone(),
        GrpcCallRequest {
            url: format!("grpc://{addr}"),
            service: "echo.v1.EchoService".into(),
            method: "ServerTicks".into(),
            message_json: r#"{"message":"go"}"#.into(),
            metadata: Vec::new(),
            use_tls: false,
            verify_tls: false,
            gzip: false,
            timeout: Duration::from_secs(5),
            proxy: crate::model::ProxySettings::default(),
            custom_ca_certs: Vec::new(),
            client_certs: Vec::new(),
        },
    )
    .await
    .unwrap();
    let mut replies = Vec::new();
    while let Some(ev) = s_sess.events.recv().await {
        match ev {
            GrpcStreamEvent::Message { json, .. } => replies.push(json),
            GrpcStreamEvent::Trailers { status, .. } => {
                assert_eq!(status, GrpcStatus::OK);
                break;
            }
            GrpcStreamEvent::Error(e) => panic!("{e}"),
            _ => {}
        }
    }
    assert_eq!(replies.len(), 3);

    // Bidi streaming
    let mut b_sess = start_stream(
        schema.clone(),
        GrpcCallRequest {
            url: format!("grpc://{addr}"),
            service: "echo.v1.EchoService".into(),
            method: "Chat".into(),
            message_json: String::new(),
            metadata: Vec::new(),
            use_tls: false,
            verify_tls: false,
            gzip: false,
            timeout: Duration::from_secs(5),
            proxy: crate::model::ProxySettings::default(),
            custom_ca_certs: Vec::new(),
            client_certs: Vec::new(),
        },
    )
    .await
    .unwrap();
    b_sess
        .outgoing
        .send(GrpcStreamCmd::SendJson(
            r#"{"message":"ping","count":1}"#.into(),
        ))
        .await
        .unwrap();
    b_sess
        .outgoing
        .send(GrpcStreamCmd::SendJson(
            r#"{"message":"pong","count":2}"#.into(),
        ))
        .await
        .unwrap();
    b_sess
        .outgoing
        .send(GrpcStreamCmd::HalfClose)
        .await
        .unwrap();

    let mut chat_replies = Vec::new();
    while let Some(ev) = b_sess.events.recv().await {
        match ev {
            GrpcStreamEvent::Message { json, .. } => chat_replies.push(json),
            GrpcStreamEvent::Trailers { status, .. } => {
                assert_eq!(status, GrpcStatus::OK);
                break;
            }
            GrpcStreamEvent::Error(e) => panic!("{e}"),
            _ => {}
        }
    }
    assert_eq!(chat_replies.len(), 2);
    assert!(chat_replies[0].contains("echo: ping"));
    assert!(chat_replies[1].contains("echo: pong"));

    // Reflection v1 and v1alpha fallback
    let reflected = fetch_reflection_schema(
        &format!("grpc://{addr}"),
        &[],
        false,
        false,
        Duration::from_secs(5),
    )
    .await
    .unwrap();
    assert_eq!(reflected.services()[0].full_name, "echo.v1.EchoService");

    let addr_alpha = spawn_mock_grpc_server(fds, true).await;
    let reflected_alpha = fetch_reflection_schema(
        &format!("grpc://{addr_alpha}"),
        &[],
        false,
        false,
        Duration::from_secs(5),
    )
    .await
    .unwrap();
    assert_eq!(
        reflected_alpha.services()[0].full_name,
        "echo.v1.EchoService"
    );
}
