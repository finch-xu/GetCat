use std::sync::Arc;
use std::time::Duration;

use futures::{SinkExt, StreamExt};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_tungstenite::tungstenite::handshake::server::{Request as WsReq, Response as WsResp};

use super::*;

#[test]
fn parses_mqtt_endpoints() {
    let tcp = parse_mqtt_endpoint("broker.emqx.io").unwrap();
    assert_eq!(tcp.transport, MqttTransportKind::Tcp);
    assert_eq!(tcp.host, "broker.emqx.io");
    assert_eq!(tcp.port, 1883);

    let tls = parse_mqtt_endpoint("mqtts://broker.emqx.io:8883").unwrap();
    assert_eq!(tls.transport, MqttTransportKind::Tls);
    assert_eq!(tls.port, 8883);

    let wss = parse_mqtt_endpoint("wss://broker.example.com/mqtt").unwrap();
    assert_eq!(wss.transport, MqttTransportKind::Wss);
    assert_eq!(wss.port, 443);

    assert!(is_mqtt_url("mqtt://localhost:1883"));
    assert!(is_mqtt_url("MQTTS://broker"));
    assert!(!is_mqtt_url("https://broker"));
}

async fn read_mqtt_packet<S: AsyncRead + Unpin>(stream: &mut S) -> Option<(u8, Vec<u8>)> {
    let mut header = [0u8; 1];
    if stream.read_exact(&mut header).await.is_err() {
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
    let mut payload = vec![0u8; rem_len];
    if rem_len > 0 && stream.read_exact(&mut payload).await.is_err() {
        return None;
    }
    Some((header[0], payload))
}

async fn serve_mqtt_stream<S: AsyncRead + AsyncWrite + Unpin>(mut sock: S, v5: bool) {
    let Some((hdr, _)) = read_mqtt_packet(&mut sock).await else {
        return;
    };
    if hdr >> 4 != 1 {
        return;
    }
    let connack: &[u8] = if v5 {
        // MQTT 5.0 CONNACK: packet type 0x20, remaining length 3, flags 0, reason 0, prop len 0
        &[0x20, 0x03, 0x00, 0x00, 0x00]
    } else {
        // MQTT 3.1.1 CONNACK: 0x20 0x02 0x00 0x00
        &[0x20, 0x02, 0x00, 0x00]
    };
    if sock.write_all(connack).await.is_err() {
        return;
    }
    let _ = sock.flush().await;

    while let Some((hdr, body)) = read_mqtt_packet(&mut sock).await {
        let pkt_type = hdr >> 4;
        match pkt_type {
            8 => {
                // SUBSCRIBE -> SUBACK
                let pkt_id = [body[0], body[1]];
                let resp: &[u8] = if v5 {
                    &[0x90, 0x04, pkt_id[0], pkt_id[1], 0x00, 0x01]
                } else {
                    &[0x90, 0x03, pkt_id[0], pkt_id[1], 0x01]
                };
                if sock.write_all(resp).await.is_err() {
                    return;
                }
                let _ = sock.flush().await;
            }
            10 => {
                // UNSUBSCRIBE -> UNSUBACK
                let pkt_id = [body[0], body[1]];
                let resp: &[u8] = if v5 {
                    &[0xB0, 0x04, pkt_id[0], pkt_id[1], 0x00, 0x00]
                } else {
                    &[0xB0, 0x02, pkt_id[0], pkt_id[1]]
                };
                if sock.write_all(resp).await.is_err() {
                    return;
                }
                let _ = sock.flush().await;
            }
            3 => {
                // PUBLISH: parse topic, optional pkt_id, payload; send PUBACK (if QoS 1) and echo PUBLISH back.
                let qos = (hdr >> 1) & 0x03;
                let tlen = u16::from_be_bytes([body[0], body[1]]) as usize;
                let topic = &body[2..2 + tlen];
                let mut idx = 2 + tlen;
                if qos > 0 {
                    let pkt_id = [body[idx], body[idx + 1]];
                    idx += 2;
                    let ack: &[u8] = if v5 {
                        &[0x40, 0x03, pkt_id[0], pkt_id[1], 0x00]
                    } else {
                        &[0x40, 0x02, pkt_id[0], pkt_id[1]]
                    };
                    if sock.write_all(ack).await.is_err() {
                        return;
                    }
                }
                if v5 {
                    let prop_len = body[idx] as usize;
                    idx += 1 + prop_len;
                }
                let msg_payload = &body[idx..];
                let mut echo = Vec::new();
                let rem = 2 + topic.len() + usize::from(v5) + msg_payload.len();
                echo.push(0x30); // PUBLISH QoS 0
                echo.push(rem as u8);
                echo.extend_from_slice(&(topic.len() as u16).to_be_bytes());
                echo.extend_from_slice(topic);
                if v5 {
                    echo.push(0x00); // 0 properties
                }
                echo.extend_from_slice(msg_payload);
                if sock.write_all(&echo).await.is_err() {
                    return;
                }
                let _ = sock.flush().await;
            }
            12 => {
                // PINGREQ -> PINGRESP
                if sock.write_all(&[0xD0, 0x00]).await.is_err() {
                    return;
                }
                let _ = sock.flush().await;
            }
            14 => {
                // DISCONNECT
                break;
            }
            _ => {}
        }
    }
}

/// Bridges a binary WebSocket stream (`Sec-WebSocket-Protocol: mqtt`) onto `serve_mqtt_stream`.
async fn serve_mqtt_over_ws<S: AsyncRead + AsyncWrite + Unpin + Send + 'static>(raw: S, v5: bool) {
    let Ok(ws) = tokio_tungstenite::accept_hdr_async(raw, |_req: &WsReq, mut resp: WsResp| {
        resp.headers_mut()
            .insert("Sec-WebSocket-Protocol", "mqtt".parse().unwrap());
        Ok(resp)
    })
    .await
    else {
        return;
    };
    let (mut ws_sink, mut ws_stream) = ws.split();
    let (broker_io, bridge_io) = tokio::io::duplex(16 * 1024);
    let broker_task = tokio::spawn(serve_mqtt_stream(broker_io, v5));

    let (mut bridge_r, mut bridge_w) = tokio::io::split(bridge_io);
    let in_pump = tokio::spawn(async move {
        while let Some(Ok(msg)) = ws_stream.next().await {
            match msg {
                WsMessage::Binary(data) => {
                    if bridge_w.write_all(&data).await.is_err() {
                        break;
                    }
                }
                WsMessage::Close(_) => break,
                _ => {}
            }
        }
        let _ = bridge_w.shutdown().await;
    });
    let out_pump = tokio::spawn(async move {
        let mut buf = [0u8; 4096];
        loop {
            match bridge_r.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if ws_sink
                        .send(WsMessage::Binary(buf[..n].to_vec().into()))
                        .await
                        .is_err()
                    {
                        break;
                    }
                }
            }
        }
        let _ = ws_sink.close().await;
    });

    let _ = broker_task.await;
    in_pump.abort();
    let _ = out_pump.await;
}

/// Minimal loopback MQTT broker supporting both 3.1.1 and 5.0 CONNECT/SUBSCRIBE/PUBLISH/UNSUBSCRIBE/PING/DISCONNECT.
async fn spawn_mock_mqtt_broker(v5: bool) -> std::net::SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    tokio::spawn(async move {
        while let Ok((sock, _)) = listener.accept().await {
            tokio::spawn(serve_mqtt_stream(sock, v5));
        }
    });
    addr
}

async fn spawn_mock_mqtt_ws_broker(v5: bool) -> std::net::SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    tokio::spawn(async move {
        while let Ok((sock, _)) = listener.accept().await {
            tokio::spawn(serve_mqtt_over_ws(sock, v5));
        }
    });
    addr
}

struct MqttTlsFixture {
    _dir: tempfile::TempDir,
    ca_path: PathBuf,
    client_cert: crate::model::ClientCert,
    acceptor_server_only: tokio_rustls::TlsAcceptor,
    acceptor_mtls: tokio_rustls::TlsAcceptor,
}

fn build_tls_fixture() -> MqttTlsFixture {
    use crate::model::{ClientCert, ClientCertKind};
    use rcgen::{
        BasicConstraints, CertificateParams, DnType, ExtendedKeyUsagePurpose, IsCa, Issuer, KeyPair,
    };

    let ca_key = KeyPair::generate().unwrap();
    let mut ca_params = CertificateParams::new(Vec::<String>::new()).unwrap();
    ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    ca_params
        .distinguished_name
        .push(DnType::CommonName, "MQTT Test CA");
    let ca_cert = ca_params.self_signed(&ca_key).unwrap();
    let issuer = Issuer::new(ca_params, ca_key);

    let srv_key = KeyPair::generate().unwrap();
    let srv_cert = CertificateParams::new(vec!["localhost".to_string()])
        .unwrap()
        .signed_by(&srv_key, &issuer)
        .unwrap();

    let cli_key = KeyPair::generate().unwrap();
    let mut cli_params = CertificateParams::new(Vec::<String>::new()).unwrap();
    cli_params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ClientAuth];
    let cli_cert = cli_params.signed_by(&cli_key, &issuer).unwrap();

    let dir = tempfile::tempdir().unwrap();
    let ca_path = dir.path().join("ca.pem");
    let cli_cert_path = dir.path().join("client.pem");
    let cli_key_path = dir.path().join("client.key");
    std::fs::write(&ca_path, ca_cert.pem()).unwrap();
    std::fs::write(&cli_cert_path, cli_cert.pem()).unwrap();
    std::fs::write(&cli_key_path, cli_key.serialize_pem()).unwrap();

    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let server_only_cfg = rustls::ServerConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![srv_cert.der().clone()],
            rustls::pki_types::PrivateKeyDer::Pkcs8(srv_key.serialize_der().into()),
        )
        .unwrap();

    let mut roots = rustls::RootCertStore::empty();
    roots.add(ca_cert.der().clone()).unwrap();
    let verifier = rustls::server::WebPkiClientVerifier::builder_with_provider(
        Arc::new(roots),
        provider.clone(),
    )
    .build()
    .unwrap();
    let mtls_cfg = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_client_cert_verifier(verifier)
        .with_single_cert(
            vec![srv_cert.der().clone()],
            rustls::pki_types::PrivateKeyDer::Pkcs8(srv_key.serialize_der().into()),
        )
        .unwrap();

    MqttTlsFixture {
        _dir: dir,
        ca_path,
        client_cert: ClientCert {
            host: "localhost".into(),
            kind: ClientCertKind::Pem {
                cert: cli_cert_path,
                key: cli_key_path,
            },
        },
        acceptor_server_only: tokio_rustls::TlsAcceptor::from(Arc::new(server_only_cfg)),
        acceptor_mtls: tokio_rustls::TlsAcceptor::from(Arc::new(mtls_cfg)),
    }
}

async fn spawn_mock_mqtt_tls_broker(
    acceptor: tokio_rustls::TlsAcceptor,
    v5: bool,
    websocket: bool,
) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((tcp, _)) = listener.accept().await {
            let acceptor = acceptor.clone();
            tokio::spawn(async move {
                let Ok(tls) = acceptor.accept(tcp).await else {
                    return;
                };
                if websocket {
                    serve_mqtt_over_ws(tls, v5).await;
                } else {
                    serve_mqtt_stream(tls, v5).await;
                }
            });
        }
    });
    port
}

async fn assert_pubsub_roundtrip(req: MqttRequest) {
    let mut sess = connect(req).await.unwrap();

    let mut got_connected = false;
    let mut got_subscribed = false;
    for _ in 0..2 {
        match tokio::time::timeout(Duration::from_secs(5), sess.events.recv())
            .await
            .expect("timed out waiting for connect/subscribe")
            .unwrap()
        {
            MqttEvent::Connected { .. } => got_connected = true,
            MqttEvent::Subscribed { topic, .. } if topic == "sensors/temp" => {
                got_subscribed = true;
            }
            other => panic!("unexpected event: {other:?}"),
        }
    }
    assert!(got_connected && got_subscribed);

    sess.outgoing
        .send(MqttCmd::Publish {
            topic: "sensors/temp".into(),
            payload: br#"{"c":22.5}"#.to_vec(),
            qos: MqttQos::AtLeastOnce,
            retain: false,
        })
        .await
        .unwrap();

    let mut got_pub = false;
    let mut got_recv = false;
    for _ in 0..2 {
        match tokio::time::timeout(Duration::from_secs(5), sess.events.recv())
            .await
            .expect("timed out waiting for publish/echo")
            .unwrap()
        {
            MqttEvent::Message(m) if m.dir == MqttDir::Published => {
                assert_eq!(m.topic, "sensors/temp");
                got_pub = true;
            }
            MqttEvent::Message(m) if m.dir == MqttDir::Received => {
                assert_eq!(m.payload, br#"{"c":22.5}"#);
                got_recv = true;
            }
            other => panic!("unexpected event: {other:?}"),
        }
    }
    assert!(got_pub && got_recv);

    sess.outgoing
        .send(MqttCmd::Unsubscribe {
            topic: "sensors/temp".into(),
        })
        .await
        .unwrap();
    assert!(matches!(
        tokio::time::timeout(Duration::from_secs(5), sess.events.recv())
            .await
            .expect("timed out waiting for unsubscribe")
            .unwrap(),
        MqttEvent::Unsubscribed { topic } if topic == "sensors/temp"
    ));

    sess.outgoing.send(MqttCmd::Disconnect).await.unwrap();
    assert!(matches!(
        tokio::time::timeout(Duration::from_secs(5), sess.events.recv())
            .await
            .expect("timed out waiting for disconnect")
            .unwrap(),
        MqttEvent::Disconnected { .. }
    ));
}

fn base_settings(version: MqttVersion) -> MqttSettings {
    MqttSettings {
        version,
        client_id: "getcat-test".into(),
        subscriptions: vec![MqttSubscription {
            topic: "sensors/temp".into(),
            qos: MqttQos::AtLeastOnce,
            enabled: true,
        }],
        ..Default::default()
    }
}

#[tokio::test]
async fn mqtt_v311_and_v5_pubsub_roundtrip() {
    for (version, v5) in [(MqttVersion::V311, false), (MqttVersion::V5, true)] {
        let addr = spawn_mock_mqtt_broker(v5).await;
        assert_pubsub_roundtrip(MqttRequest {
            url: format!("mqtt://{addr}"),
            settings: base_settings(version),
            verify_tls: false,
            timeout: Duration::from_secs(5),
            custom_ca_certs: Vec::new(),
            client_certs: Vec::new(),
        })
        .await;
    }
}

#[tokio::test]
async fn mqtt_v311_and_v5_tls_custom_ca_and_mtls_roundtrip() {
    let tls = build_tls_fixture();
    for (version, v5) in [(MqttVersion::V311, false), (MqttVersion::V5, true)] {
        let server_only_port =
            spawn_mock_mqtt_tls_broker(tls.acceptor_server_only.clone(), v5, false).await;

        // 1. Default verify_tls=true without custom CA rejects the private test CA.
        let mut rejected = connect(MqttRequest {
            url: format!("mqtts://localhost:{server_only_port}"),
            settings: base_settings(version),
            verify_tls: true,
            timeout: Duration::from_secs(5),
            custom_ca_certs: Vec::new(),
            client_certs: Vec::new(),
        })
        .await
        .unwrap();
        let ev = tokio::time::timeout(Duration::from_secs(5), rejected.events.recv())
            .await
            .expect("timed out waiting for TLS rejection")
            .unwrap();
        assert!(
            matches!(ev, MqttEvent::Error(_)),
            "expected TLS verification error without custom CA, got: {ev:?}"
        );

        // 2. verify_tls=false connects to the self-signed server without custom CA.
        assert_pubsub_roundtrip(MqttRequest {
            url: format!("mqtts://localhost:{server_only_port}"),
            settings: base_settings(version),
            verify_tls: false,
            timeout: Duration::from_secs(5),
            custom_ca_certs: Vec::new(),
            client_certs: Vec::new(),
        })
        .await;

        // 3. mTLS broker rejects missing client cert even when custom CA is trusted.
        let mtls_port = spawn_mock_mqtt_tls_broker(tls.acceptor_mtls.clone(), v5, false).await;
        let mut missing_cert = connect(MqttRequest {
            url: format!("mqtts://localhost:{mtls_port}"),
            settings: base_settings(version),
            verify_tls: true,
            timeout: Duration::from_secs(5),
            custom_ca_certs: vec![tls.ca_path.clone()],
            client_certs: Vec::new(),
        })
        .await
        .unwrap();
        let ev = tokio::time::timeout(Duration::from_secs(5), missing_cert.events.recv())
            .await
            .expect("timed out waiting for mTLS rejection")
            .unwrap();
        assert!(
            matches!(ev, MqttEvent::Error(_)),
            "expected mTLS error without client certificate, got: {ev:?}"
        );

        // 4. Custom Root CA + host-matched mTLS client cert completes full pub/sub roundtrip.
        assert_pubsub_roundtrip(MqttRequest {
            url: format!("mqtts://localhost:{mtls_port}"),
            settings: base_settings(version),
            verify_tls: true,
            timeout: Duration::from_secs(5),
            custom_ca_certs: vec![tls.ca_path.clone()],
            client_certs: vec![tls.client_cert.clone()],
        })
        .await;
    }
}

#[tokio::test]
async fn mqtt_v311_and_v5_ws_and_wss_mtls_roundtrip() {
    let tls = build_tls_fixture();
    for (version, v5) in [(MqttVersion::V311, false), (MqttVersion::V5, true)] {
        // 1. Plaintext WS (`ws://127.0.0.1:<port>/mqtt`)
        let ws_addr = spawn_mock_mqtt_ws_broker(v5).await;
        assert_pubsub_roundtrip(MqttRequest {
            url: format!("ws://{ws_addr}/mqtt"),
            settings: base_settings(version),
            verify_tls: false,
            timeout: Duration::from_secs(5),
            custom_ca_certs: Vec::new(),
            client_certs: Vec::new(),
        })
        .await;

        // 2. WSS rejects untrusted CA when verify_tls=true without custom CA.
        let wss_port = spawn_mock_mqtt_tls_broker(tls.acceptor_mtls.clone(), v5, true).await;
        let mut rejected = connect(MqttRequest {
            url: format!("wss://localhost:{wss_port}/mqtt"),
            settings: base_settings(version),
            verify_tls: true,
            timeout: Duration::from_secs(5),
            custom_ca_certs: Vec::new(),
            client_certs: Vec::new(),
        })
        .await
        .unwrap();
        let ev = tokio::time::timeout(Duration::from_secs(5), rejected.events.recv())
            .await
            .expect("timed out waiting for WSS TLS rejection")
            .unwrap();
        assert!(
            matches!(ev, MqttEvent::Error(_)),
            "expected WSS TLS verification error without custom CA, got: {ev:?}"
        );

        // 3. WSS with custom Root CA + host-matched mTLS client cert completes full roundtrip.
        assert_pubsub_roundtrip(MqttRequest {
            url: format!("wss://localhost:{wss_port}/mqtt"),
            settings: base_settings(version),
            verify_tls: true,
            timeout: Duration::from_secs(5),
            custom_ca_certs: vec![tls.ca_path.clone()],
            client_certs: vec![tls.client_cert.clone()],
        })
        .await;
    }
}
