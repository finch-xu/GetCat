use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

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

async fn read_mqtt_packet(stream: &mut tokio::net::TcpStream) -> Option<(u8, Vec<u8>)> {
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

/// Minimal loopback MQTT broker supporting both 3.1.1 and 5.0 CONNECT/SUBSCRIBE/PUBLISH/UNSUBSCRIBE/PING/DISCONNECT.
async fn spawn_mock_mqtt_broker(v5: bool) -> std::net::SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        let Some((hdr, _)) = read_mqtt_packet(&mut sock).await else {
            return;
        };
        assert_eq!(hdr >> 4, 1); // CONNECT
        if v5 {
            // MQTT 5.0 CONNACK: packet type 0x20, remaining length 3, flags 0, reason 0, prop len 0
            sock.write_all(&[0x20, 0x03, 0x00, 0x00, 0x00])
                .await
                .unwrap();
        } else {
            // MQTT 3.1.1 CONNACK: 0x20 0x02 0x00 0x00
            sock.write_all(&[0x20, 0x02, 0x00, 0x00]).await.unwrap();
        }

        while let Some((hdr, body)) = read_mqtt_packet(&mut sock).await {
            let pkt_type = hdr >> 4;
            match pkt_type {
                8 => {
                    // SUBSCRIBE -> SUBACK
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
                10 => {
                    // UNSUBSCRIBE -> UNSUBACK
                    let pkt_id = [body[0], body[1]];
                    if v5 {
                        sock.write_all(&[0xB0, 0x04, pkt_id[0], pkt_id[1], 0x00, 0x00])
                            .await
                            .unwrap();
                    } else {
                        sock.write_all(&[0xB0, 0x02, pkt_id[0], pkt_id[1]])
                            .await
                            .unwrap();
                    }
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
                    let msg_payload = &body[idx..];
                    // Echo QoS 0 PUBLISH back to client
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
                    sock.write_all(&echo).await.unwrap();
                }
                12 => {
                    // PINGREQ -> PINGRESP
                    sock.write_all(&[0xD0, 0x00]).await.unwrap();
                }
                14 => {
                    // DISCONNECT
                    break;
                }
                _ => {}
            }
        }
    });
    addr
}

#[tokio::test]
async fn mqtt_v311_and_v5_pubsub_roundtrip() {
    for (version, v5) in [(MqttVersion::V311, false), (MqttVersion::V5, true)] {
        let addr = spawn_mock_mqtt_broker(v5).await;
        let mut sess = connect(MqttRequest {
            url: format!("mqtt://{addr}"),
            settings: MqttSettings {
                version,
                client_id: "getcat-test".into(),
                subscriptions: vec![MqttSubscription {
                    topic: "sensors/temp".into(),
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

        // Expect Subscribed + Connected
        let mut got_connected = false;
        let mut got_subscribed = false;
        for _ in 0..2 {
            match sess.events.recv().await.unwrap() {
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
            match sess.events.recv().await.unwrap() {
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
            sess.events.recv().await.unwrap(),
            MqttEvent::Unsubscribed { topic } if topic == "sensors/temp"
        ));

        sess.outgoing.send(MqttCmd::Disconnect).await.unwrap();
        assert!(matches!(
            sess.events.recv().await.unwrap(),
            MqttEvent::Disconnected { .. }
        ));
    }
}
