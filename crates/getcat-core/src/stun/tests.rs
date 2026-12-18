//! Unit and loopback mock server tests for STUN / TURN / ICE probing.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use aws_lc_rs::hmac;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, UdpSocket};
use tokio::sync::Mutex;

use crate::model::{IceServerEntry, StunTurnAuthMode, StunTurnSettings, StunTurnTransport};

use super::protocol::{
    ATTR_CHANGED_ADDRESS, ATTR_CHANNEL_NUMBER, ATTR_DATA, ATTR_ERROR_CODE, ATTR_FINGERPRINT,
    ATTR_LIFETIME, ATTR_MESSAGE_INTEGRITY, ATTR_NONCE, ATTR_OTHER_ADDRESS, ATTR_REALM,
    ATTR_SOFTWARE, ATTR_USERNAME, ATTR_XOR_MAPPED_ADDRESS, ATTR_XOR_PEER_ADDRESS,
    ATTR_XOR_RELAYED_ADDRESS, MSG_ALLOCATE_ERROR, MSG_ALLOCATE_REQUEST, MSG_ALLOCATE_RESPONSE,
    MSG_BINDING_REQUEST, MSG_BINDING_RESPONSE, MSG_CHANNEL_BIND_REQUEST, MSG_CHANNEL_BIND_RESPONSE,
    MSG_CREATE_PERMISSION_REQUEST, MSG_CREATE_PERMISSION_RESPONSE, MSG_DATA_INDICATION,
    MSG_REFRESH_REQUEST, MSG_REFRESH_RESPONSE, MSG_SEND_INDICATION, STUN_HEADER_LEN, StunMessage,
    decode_channel_data, encode_channel_data, generate_rest_credentials, long_term_key,
    parse_ice_uri, peek_stun_packet_len,
};
use super::{
    CandidateType, IceScheme, IceServerConfig, NatMappingBehavior, ResolvedTransport,
    StunTurnError, gather_ice_candidates, run_probe,
};

#[test]
fn parses_stun_turn_uris_and_transports() {
    let p = parse_ice_uri("stun:stun.example.com", StunTurnTransport::Auto).unwrap();
    assert_eq!(p.scheme, IceScheme::Stun);
    assert_eq!(p.host, "stun.example.com");
    assert_eq!(p.port, 3478);
    assert_eq!(p.transport, ResolvedTransport::Udp);

    let p = parse_ice_uri(
        "turns:turn.example.com:5349?transport=tcp",
        StunTurnTransport::Auto,
    )
    .unwrap();
    assert_eq!(p.scheme, IceScheme::Turns);
    assert_eq!(p.port, 5349);
    assert_eq!(p.transport, ResolvedTransport::Tls);

    let p = parse_ice_uri("turn:[::1]:3478?transport=tcp", StunTurnTransport::Auto).unwrap();
    assert_eq!(p.host, "::1");
    assert_eq!(p.port, 3478);
    assert_eq!(p.transport, ResolvedTransport::Tcp);

    let overridden = parse_ice_uri("turn:127.0.0.1:3478", StunTurnTransport::Tcp).unwrap();
    assert_eq!(overridden.transport, ResolvedTransport::Tcp);

    assert!(matches!(
        parse_ice_uri("", StunTurnTransport::Auto),
        Err(StunTurnError::EmptyTarget)
    ));
    assert!(matches!(
        parse_ice_uri("http://example.com", StunTurnTransport::Auto),
        Err(StunTurnError::InvalidUri(_))
    ));
}

#[test]
fn stun_message_round_trip_with_integrity_and_fingerprint() {
    let mut msg = StunMessage::with_random_tid(MSG_ALLOCATE_REQUEST);
    msg.push_str(ATTR_USERNAME, "alice");
    msg.push_str(ATTR_REALM, "getcat.test");
    msg.push_str(ATTR_NONCE, "nonce-1");
    let mapped = SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), 51234);
    msg.push_xor_addr(ATTR_XOR_MAPPED_ADDRESS, mapped);

    let key = long_term_key("alice", "getcat.test", "secret");
    let wire = msg.encode(Some(&key), true);

    assert_eq!(peek_stun_packet_len(&wire).unwrap(), Some(wire.len()));
    let decoded = StunMessage::decode(&wire).unwrap();
    assert_eq!(decoded.msg_type, MSG_ALLOCATE_REQUEST);
    assert_eq!(decoded.transaction_id, msg.transaction_id);
    assert_eq!(decoded.attr_str(ATTR_USERNAME).as_deref(), Some("alice"));
    assert_eq!(decoded.mapped_addr(), Some(mapped));
    assert!(decoded.find_attr(ATTR_MESSAGE_INTEGRITY).is_some());
    assert!(decoded.find_attr(ATTR_FINGERPRINT).is_some());
}

#[test]
fn turn_rest_credentials_match_hmac_sha1_rfc_convention() {
    let (user, cred) = generate_rest_credentials("cat", "supersecret", 600, 1_700_000_000);
    assert_eq!(user, "1700000600:cat");
    assert!(!cred.is_empty());

    let (anon_user, anon_cred) = generate_rest_credentials("", "supersecret", 600, 1_700_000_000);
    assert_eq!(anon_user, "1700000600");
    assert!(!anon_cred.is_empty());
}

#[test]
fn other_address_uses_rfc5780_non_xor_encoding_with_changed_address_fallback() {
    let mut msg = StunMessage::with_random_tid(MSG_BINDING_RESPONSE);
    msg.push_attr(
        ATTR_OTHER_ADDRESS,
        vec![0x00, 0x01, 0x0d, 0x97, 111, 206, 174, 2],
    );
    let wire = msg.encode(None, true);
    let decoded = StunMessage::decode(&wire).unwrap();
    assert_eq!(
        decoded.other_addr(),
        Some("111.206.174.2:3479".parse().unwrap())
    );

    let v6_other: SocketAddr = "[2001:db8::2]:3479".parse().unwrap();
    let mut msg_v6 = StunMessage::with_random_tid(MSG_BINDING_RESPONSE);
    msg_v6.push_plain_addr(ATTR_OTHER_ADDRESS, v6_other);
    let decoded_v6 = StunMessage::decode(&msg_v6.encode(None, true)).unwrap();
    assert_eq!(decoded_v6.other_addr(), Some(v6_other));

    let changed_addr: SocketAddr = "198.51.100.10:3479".parse().unwrap();
    let mut legacy = StunMessage::with_random_tid(MSG_BINDING_RESPONSE);
    legacy.push_plain_addr(ATTR_CHANGED_ADDRESS, changed_addr);
    let decoded_legacy = StunMessage::decode(&legacy.encode(None, true)).unwrap();
    assert_eq!(decoded_legacy.other_addr(), Some(changed_addr));
}

fn make_error_attr(code: u16, reason: &str) -> Vec<u8> {
    let class = (code / 100) as u8;
    let num = (code % 100) as u8;
    let mut out = vec![0, 0, class & 0x07, num];
    out.extend_from_slice(reason.as_bytes());
    out
}

fn verify_message_integrity(raw_wire: &[u8], key: &[u8]) -> bool {
    let Ok(msg) = StunMessage::decode(raw_wire) else {
        return false;
    };
    // Locate MESSAGE-INTEGRITY attribute offset in raw bytes.
    let mut pos = STUN_HEADER_LEN;
    let total = STUN_HEADER_LEN + u16::from_be_bytes([raw_wire[2], raw_wire[3]]) as usize;
    while pos + 4 <= total && pos + 4 <= raw_wire.len() {
        let kind = u16::from_be_bytes([raw_wire[pos], raw_wire[pos + 1]]);
        let len = u16::from_be_bytes([raw_wire[pos + 2], raw_wire[pos + 3]]) as usize;
        if kind == ATTR_MESSAGE_INTEGRITY && len == 20 && pos + 24 <= raw_wire.len() {
            let mut prefix = raw_wire[..pos].to_vec();
            let adj_len = (pos - STUN_HEADER_LEN + 24) as u16;
            prefix[2..4].copy_from_slice(&adj_len.to_be_bytes());
            let hmac_key = hmac::Key::new(hmac::HMAC_SHA1_FOR_LEGACY_USE_ONLY, key);
            return hmac::verify(&hmac_key, &prefix, &raw_wire[pos + 4..pos + 24]).is_ok();
        }
        let padded = (len + 3) & !3;
        pos += 4 + padded;
    }
    let _ = msg;
    false
}

/// Spawn a minimal mock STUN/TURN UDP server on localhost for integration tests.
/// Returns `(primary_addr, secondary_addr, released_flag)`.
async fn spawn_mock_udp_turn(
    expected_user: &'static str,
    expected_pass: &'static str,
) -> (SocketAddr, SocketAddr, Arc<Mutex<bool>>) {
    let primary = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
    let secondary = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
    let primary_addr = primary.local_addr().unwrap();
    let secondary_addr = secondary.local_addr().unwrap();
    let released = Arc::new(Mutex::new(false));

    // Secondary socket answers Binding requests with a different mapped address or same mapped address.
    let sec_clone = Arc::clone(&secondary);
    tokio::spawn(async move {
        let mut buf = vec![0u8; 2048];
        while let Ok((n, src)) = sec_clone.recv_from(&mut buf).await {
            if let Ok(req) = StunMessage::decode(&buf[..n])
                && req.msg_type == MSG_BINDING_REQUEST
            {
                let mut resp = StunMessage::new(MSG_BINDING_RESPONSE, req.transaction_id);
                resp.push_xor_addr(ATTR_XOR_MAPPED_ADDRESS, src);
                let _ = sec_clone.send_to(&resp.encode(None, true), src).await;
            }
        }
    });

    let relay_sock = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
    let relay_addr = relay_sock.local_addr().unwrap();
    let client_peer: Arc<Mutex<Option<SocketAddr>>> = Arc::new(Mutex::new(None));
    let channels: Arc<Mutex<HashMap<u16, SocketAddr>>> = Arc::new(Mutex::new(HashMap::new()));

    // Relay return path: forward packets arriving on relay_sock back to client as ChannelData/DataIndication.
    let relay_recv = Arc::clone(&relay_sock);
    let primary_for_relay = Arc::clone(&primary);
    let client_for_relay = Arc::clone(&client_peer);
    let channels_for_relay = Arc::clone(&channels);
    tokio::spawn(async move {
        let mut buf = vec![0u8; 2048];
        while let Ok((n, from_peer)) = relay_recv.recv_from(&mut buf).await {
            let Some(client_addr) = *client_for_relay.lock().await else {
                continue;
            };
            let chan = channels_for_relay
                .lock()
                .await
                .iter()
                .find_map(|(&ch, &peer)| (peer == from_peer).then_some(ch));
            let packet = if let Some(ch) = chan {
                encode_channel_data(ch, &buf[..n], false)
            } else {
                let mut ind = StunMessage::with_random_tid(MSG_DATA_INDICATION);
                ind.push_xor_addr(ATTR_XOR_PEER_ADDRESS, from_peer);
                ind.push_attr(ATTR_DATA, buf[..n].to_vec());
                ind.encode(None, false)
            };
            let _ = primary_for_relay.send_to(&packet, client_addr).await;
        }
    });

    let rel_flag = Arc::clone(&released);
    tokio::spawn(async move {
        let realm = "getcat.local";
        let nonce = "test-nonce";
        let key = long_term_key(expected_user, realm, expected_pass);
        let mut buf = vec![0u8; 4096];
        while let Ok((n, src)) = primary.recv_from(&mut buf).await {
            if let Some((ch, payload)) = decode_channel_data(&buf[..n]) {
                if let Some(&peer) = channels.lock().await.get(&ch) {
                    let _ = relay_sock.send_to(payload, peer).await;
                }
                continue;
            }
            let Ok(req) = StunMessage::decode(&buf[..n]) else {
                continue;
            };
            match req.msg_type {
                MSG_BINDING_REQUEST => {
                    let mut resp = StunMessage::new(MSG_BINDING_RESPONSE, req.transaction_id);
                    resp.push_xor_addr(ATTR_XOR_MAPPED_ADDRESS, src);
                    resp.push_plain_addr(ATTR_OTHER_ADDRESS, secondary_addr);
                    resp.push_str(ATTR_SOFTWARE, "GetCat-MockSTUN/1.0");
                    let _ = primary.send_to(&resp.encode(None, true), src).await;
                }
                MSG_ALLOCATE_REQUEST => {
                    let has_user = req.attr_str(ATTR_USERNAME).as_deref() == Some(expected_user);
                    let valid_mi = has_user && verify_message_integrity(&buf[..n], &key);
                    if !valid_mi {
                        let mut err = StunMessage::new(MSG_ALLOCATE_ERROR, req.transaction_id);
                        err.push_attr(ATTR_ERROR_CODE, make_error_attr(401, "Unauthorized"));
                        err.push_str(ATTR_REALM, realm);
                        err.push_str(ATTR_NONCE, nonce);
                        let _ = primary.send_to(&err.encode(None, true), src).await;
                        continue;
                    }
                    *client_peer.lock().await = Some(src);
                    let mut resp = StunMessage::new(MSG_ALLOCATE_RESPONSE, req.transaction_id);
                    resp.push_xor_addr(ATTR_XOR_RELAYED_ADDRESS, relay_addr);
                    resp.push_xor_addr(ATTR_XOR_MAPPED_ADDRESS, src);
                    resp.push_u32(ATTR_LIFETIME, 600);
                    let _ = primary.send_to(&resp.encode(Some(&key), true), src).await;
                }
                MSG_CREATE_PERMISSION_REQUEST => {
                    if !verify_message_integrity(&buf[..n], &key) {
                        continue;
                    }
                    let resp = StunMessage::new(MSG_CREATE_PERMISSION_RESPONSE, req.transaction_id);
                    let _ = primary.send_to(&resp.encode(Some(&key), true), src).await;
                }
                MSG_CHANNEL_BIND_REQUEST => {
                    if !verify_message_integrity(&buf[..n], &key) {
                        continue;
                    }
                    if let Some(ch_bytes) = req.find_attr(ATTR_CHANNEL_NUMBER)
                        && ch_bytes.len() >= 2
                        && let Some(peer) = req.xor_addr(ATTR_XOR_PEER_ADDRESS)
                    {
                        let ch = u16::from_be_bytes([ch_bytes[0], ch_bytes[1]]);
                        channels.lock().await.insert(ch, peer);
                    }
                    let resp = StunMessage::new(MSG_CHANNEL_BIND_RESPONSE, req.transaction_id);
                    let _ = primary.send_to(&resp.encode(Some(&key), true), src).await;
                }
                MSG_SEND_INDICATION => {
                    if let (Some(peer), Some(data)) = (
                        req.xor_addr(ATTR_XOR_PEER_ADDRESS),
                        req.find_attr(ATTR_DATA),
                    ) {
                        let _ = relay_sock.send_to(data, peer).await;
                    }
                }
                MSG_REFRESH_REQUEST => {
                    if req.attr_u32(ATTR_LIFETIME) == Some(0) {
                        *rel_flag.lock().await = true;
                    }
                    let mut resp = StunMessage::new(MSG_REFRESH_RESPONSE, req.transaction_id);
                    resp.push_u32(ATTR_LIFETIME, 0);
                    let _ = primary.send_to(&resp.encode(Some(&key), true), src).await;
                }
                _ => {}
            }
        }
    });

    (primary_addr, secondary_addr, released)
}

#[tokio::test]
async fn probes_mock_udp_stun_and_turn_end_to_end() {
    let (addr, _sec, released) = spawn_mock_udp_turn("alice", "s3cr3t").await;
    let url = format!("turn:{addr}");
    let settings = StunTurnSettings {
        transport: StunTurnTransport::Udp,
        auth_mode: StunTurnAuthMode::Static,
        username: "alice".into(),
        credential: "s3cr3t".into(),
        timeout_ms: 2000,
        run_nat_mapping_check: true,
        run_relay_loopback: true,
        ..Default::default()
    };

    let report = run_probe(&url, &settings, true, None).await.unwrap();
    assert_eq!(report.software.as_deref(), Some("GetCat-MockSTUN/1.0"));
    assert!(report.mapped_address.is_some());
    assert!(report.relayed_address.is_some());
    assert_eq!(report.nat_mapping, NatMappingBehavior::EndpointIndependent);
    assert_eq!(report.loopback_ok, Some(true));
    assert!(
        report
            .candidates
            .iter()
            .any(|c| c.candidate_type == CandidateType::ServerReflexive)
    );
    assert!(
        report
            .candidates
            .iter()
            .any(|c| c.candidate_type == CandidateType::Relayed)
    );
    assert!(*released.lock().await);
}

#[tokio::test]
async fn turn_rejects_bad_credentials_with_auth_failed() {
    let (addr, _, _) = spawn_mock_udp_turn("alice", "s3cr3t").await;
    let settings = StunTurnSettings {
        transport: StunTurnTransport::Udp,
        auth_mode: StunTurnAuthMode::Static,
        username: "alice".into(),
        credential: "wrong".into(),
        timeout_ms: 1500,
        ..Default::default()
    };
    let err = run_probe(&format!("turn:{addr}"), &settings, true, None)
        .await
        .unwrap_err();
    assert!(matches!(err, StunTurnError::AuthFailed(_)));
}

#[tokio::test]
async fn gathers_ice_candidates_over_tcp_mock_stun() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        if let Ok((mut stream, peer)) = listener.accept().await {
            let mut buf = Vec::new();
            let mut tmp = [0u8; 1024];
            while let Ok(n) = stream.read(&mut tmp).await {
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&tmp[..n]);
                if let Ok(Some(len)) = peek_stun_packet_len(&buf)
                    && buf.len() >= len
                {
                    let frame: Vec<u8> = buf.drain(..len).collect();
                    let req = StunMessage::decode(&frame).unwrap();
                    let mut resp = StunMessage::new(MSG_BINDING_RESPONSE, req.transaction_id);
                    resp.push_xor_addr(ATTR_XOR_MAPPED_ADDRESS, peer);
                    let _ = stream.write_all(&resp.encode(None, true)).await;
                }
            }
        }
    });

    let servers = vec![IceServerConfig::from(&IceServerEntry {
        urls: format!("stun:{addr}?transport=tcp"),
        username: String::new(),
        credential: String::new(),
        enabled: true,
    })];
    let cands = gather_ice_candidates(&servers, true, Duration::from_secs(2), None).await;
    assert!(
        cands
            .iter()
            .any(|c| c.candidate_type == CandidateType::Host)
    );
    assert!(
        cands
            .iter()
            .any(|c| c.candidate_type == CandidateType::ServerReflexive
                && c.transport == ResolvedTransport::Tcp
                && c.address.is_some())
    );
}
