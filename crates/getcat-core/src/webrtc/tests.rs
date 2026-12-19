//! Unit and localhost peer-to-peer / WHIP integration tests for WebRTC.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use str0m::change::SdpOffer;
use str0m::net::{Protocol, Receive};
use str0m::{Candidate, Event, Input, Output, Rtc};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, UdpSocket};

use crate::model::{WebRtcManualRole, WebRtcMode, WebRtcSettings};

use super::sdp::parse_sdp_summary;
use super::session::{WebRtcEvent, WebRtcSessionConfig, connect, whip_health_check};

#[test]
fn parses_sdp_summary_sections_and_codecs() {
    let sdp = "\
v=0\r
o=str0m 123 1 IN IP4 0.0.0.0\r
s=-\r
t=0 0\r
a=ice-ufrag:abcd\r
a=ice-pwd:secretpassword1234567890\r
a=fingerprint:sha-256 AA:BB:CC\r
m=audio 9 UDP/TLS/RTP/SAVPF 111\r
a=mid:0\r
a=sendonly\r
a=rtpmap:111 opus/48000/2\r
m=application 9 UDP/DTLS/SCTP webrtc-datachannel\r
a=mid:1\r
a=setup:actpass\r
a=candidate:1 1 udp 2130706431 127.0.0.1 50000 typ host\r
";
    let summary = parse_sdp_summary(sdp);
    assert_eq!(summary.ice_ufrag.as_deref(), Some("abcd"));
    assert!(summary.ice_pwd_present);
    assert_eq!(summary.fingerprint.as_deref(), Some("sha-256 AA:BB:CC"));
    assert_eq!(summary.setup_role.as_deref(), Some("actpass"));
    assert_eq!(summary.candidates.len(), 1);
    assert_eq!(summary.media_sections.len(), 2);
    assert_eq!(summary.media_sections[0].kind, "audio");
    assert_eq!(
        summary.media_sections[0].direction.as_deref(),
        Some("sendonly")
    );
    assert_eq!(summary.media_sections[0].codecs, vec!["opus/48000/2"]);
    assert_eq!(summary.media_sections[1].kind, "application");
}

#[tokio::test]
async fn manual_sdp_peers_connect_and_exchange_datachannel_messages() {
    let offerer_cfg = WebRtcSessionConfig {
        url: String::new(),
        settings: WebRtcSettings {
            mode: WebRtcMode::ManualSdp,
            manual_role: WebRtcManualRole::Offerer,
            enable_data_channel: true,
            data_channel_label: "chat".into(),
            ..Default::default()
        },
        headers: Vec::new(),
        verify_tls: true,
        timeout: Duration::from_secs(5),
    };
    let answerer_cfg = WebRtcSessionConfig {
        url: String::new(),
        settings: WebRtcSettings {
            mode: WebRtcMode::ManualSdp,
            manual_role: WebRtcManualRole::Answerer,
            enable_data_channel: true,
            ..Default::default()
        },
        headers: Vec::new(),
        verify_tls: true,
        timeout: Duration::from_secs(5),
    };

    let (off_handle, mut off_rx, off_task) = connect(offerer_cfg);
    let (ans_handle, mut ans_rx, ans_task) = connect(answerer_cfg);

    // 1. Wait for Offerer's local offer.
    let offer_sdp = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if let Some(WebRtcEvent::LocalSdpReady { kind, sdp, .. }) = off_rx.recv().await {
                assert_eq!(kind, "offer");
                return sdp;
            }
        }
    })
    .await
    .unwrap();

    // 2. Feed offer to Answerer and get Answer.
    assert!(ans_handle.apply_remote_sdp(offer_sdp));
    let answer_sdp = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if let Some(WebRtcEvent::LocalSdpReady { kind, sdp, .. }) = ans_rx.recv().await {
                assert_eq!(kind, "answer");
                return sdp;
            }
        }
    })
    .await
    .unwrap();

    // 3. Feed Answer back to Offerer.
    assert!(off_handle.apply_remote_sdp(answer_sdp));

    // 4. Wait for both channels to open.
    let off_cid = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Some(WebRtcEvent::ChannelOpen { channel_id, label }) = off_rx.recv().await {
                assert_eq!(label, "chat");
                return channel_id;
            }
        }
    })
    .await
    .unwrap();

    let ans_cid = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Some(WebRtcEvent::ChannelOpen { channel_id, .. }) = ans_rx.recv().await {
                return channel_id;
            }
        }
    })
    .await
    .unwrap();

    // 5. Exchange text and binary messages over SCTP DataChannel.
    assert!(off_handle.send_data(off_cid, b"hello-webrtc".to_vec(), false));
    let received_text = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if let Some(WebRtcEvent::ChannelData {
                binary, payload, ..
            }) = ans_rx.recv().await
            {
                assert!(!binary);
                return payload;
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(received_text, b"hello-webrtc");

    assert!(ans_handle.send_data(ans_cid, vec![1, 2, 3, 4], true));
    let received_bin = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if let Some(WebRtcEvent::ChannelData {
                binary, payload, ..
            }) = off_rx.recv().await
            {
                assert!(binary);
                return payload;
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(received_bin, vec![1, 2, 3, 4]);

    off_handle.disconnect();
    ans_handle.disconnect();
    let _ = tokio::time::timeout(Duration::from_secs(2), off_task).await;
    let _ = tokio::time::timeout(Duration::from_secs(2), ans_task).await;
}

#[tokio::test]
async fn manual_sdp_survives_unreachable_candidate_port() {
    // Bind and immediately drop a loopback UDP port so ICE probes to it trigger
    // ICMP Port Unreachable (surfaced as WSAECONNRESET / os error 10054 on Windows).
    let dead_sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let dead_addr = dead_sock.local_addr().unwrap();
    drop(dead_sock);

    let inject_dead_candidate = |sdp: &str| {
        let line = format!(
            "a=candidate:deadcand1 1 udp 2130706431 127.0.0.1 {} typ host\r\n",
            dead_addr.port()
        );
        if sdp.contains("a=candidate:") {
            sdp.replacen("a=candidate:", &format!("{line}a=candidate:"), 1)
        } else {
            format!("{sdp}{line}")
        }
    };

    let offerer_cfg = WebRtcSessionConfig {
        url: String::new(),
        settings: WebRtcSettings {
            mode: WebRtcMode::ManualSdp,
            manual_role: WebRtcManualRole::Offerer,
            enable_data_channel: true,
            data_channel_label: "chat".into(),
            ..Default::default()
        },
        headers: Vec::new(),
        verify_tls: true,
        timeout: Duration::from_secs(5),
    };
    let answerer_cfg = WebRtcSessionConfig {
        url: String::new(),
        settings: WebRtcSettings {
            mode: WebRtcMode::ManualSdp,
            manual_role: WebRtcManualRole::Answerer,
            enable_data_channel: true,
            ..Default::default()
        },
        headers: Vec::new(),
        verify_tls: true,
        timeout: Duration::from_secs(5),
    };

    let (off_handle, mut off_rx, off_task) = connect(offerer_cfg);
    let (ans_handle, mut ans_rx, ans_task) = connect(answerer_cfg);

    let offer_sdp = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if let Some(WebRtcEvent::LocalSdpReady { kind, sdp, .. }) = off_rx.recv().await {
                assert_eq!(kind, "offer");
                return sdp;
            }
        }
    })
    .await
    .unwrap();

    assert!(ans_handle.apply_remote_sdp(inject_dead_candidate(&offer_sdp)));
    let answer_sdp = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if let Some(WebRtcEvent::LocalSdpReady { kind, sdp, .. }) = ans_rx.recv().await {
                assert_eq!(kind, "answer");
                return sdp;
            }
        }
    })
    .await
    .unwrap();

    assert!(off_handle.apply_remote_sdp(inject_dead_candidate(&answer_sdp)));

    let off_cid = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match off_rx.recv().await {
                Some(WebRtcEvent::ChannelOpen { channel_id, .. }) => return channel_id,
                Some(WebRtcEvent::Error(e)) => panic!("offerer failed: {e}"),
                None => panic!("offerer event stream closed"),
                _ => {}
            }
        }
    })
    .await
    .unwrap();

    let _ans_cid = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match ans_rx.recv().await {
                Some(WebRtcEvent::ChannelOpen { channel_id, .. }) => return channel_id,
                Some(WebRtcEvent::Error(e)) => panic!("answerer failed: {e}"),
                None => panic!("answerer event stream closed"),
                _ => {}
            }
        }
    })
    .await
    .unwrap();

    assert!(off_handle.send_data(off_cid, b"hello-after-icmp-reset".to_vec(), false));
    let received = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            match ans_rx.recv().await {
                Some(WebRtcEvent::ChannelData {
                    binary, payload, ..
                }) => {
                    assert!(!binary);
                    return payload;
                }
                Some(WebRtcEvent::Error(e)) => panic!("answerer failed: {e}"),
                None => panic!("answerer event stream closed"),
                _ => {}
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(received, b"hello-after-icmp-reset");

    off_handle.disconnect();
    ans_handle.disconnect();
    let _ = tokio::time::timeout(Duration::from_secs(2), off_task).await;
    let _ = tokio::time::timeout(Duration::from_secs(2), ans_task).await;
}

#[tokio::test]
async fn whip_health_check_connects_and_deletes_resource() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let http_addr = listener.local_addr().unwrap();
    let deleted = Arc::new(Mutex::new(false));
    let auth_header_seen = Arc::new(Mutex::new(None::<String>));

    let deleted_flag = Arc::clone(&deleted);
    let auth_seen = Arc::clone(&auth_header_seen);

    // Spawn a minimal WHIP HTTP + str0m peer server.
    tokio::spawn(async move {
        let mut peer_handle: Option<tokio::task::JoinHandle<()>> = None;
        for _ in 0..2 {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let mut req_buf = Vec::new();
            let mut tmp = [0u8; 4096];
            while let Ok(n) = stream.read(&mut tmp).await {
                if n == 0 {
                    break;
                }
                req_buf.extend_from_slice(&tmp[..n]);
                if let Some(hdr_end) = req_buf.windows(4).position(|w| w == b"\r\n\r\n") {
                    let hdr_str = String::from_utf8_lossy(&req_buf[..hdr_end]).to_string();
                    let content_len = hdr_str
                        .lines()
                        .find_map(|l| {
                            let (k, v) = l.split_once(':')?;
                            k.trim()
                                .eq_ignore_ascii_case("content-length")
                                .then(|| v.trim().parse::<usize>().ok())
                                .flatten()
                        })
                        .unwrap_or(0);
                    let total_needed = hdr_end + 4 + content_len;
                    while req_buf.len() < total_needed {
                        let Ok(m) = stream.read(&mut tmp).await else {
                            break;
                        };
                        if m == 0 {
                            break;
                        }
                        req_buf.extend_from_slice(&tmp[..m]);
                    }
                    let req_line = hdr_str.lines().next().unwrap_or("");
                    for line in hdr_str.lines() {
                        if let Some((k, v)) = line.split_once(':')
                            && k.trim().eq_ignore_ascii_case("authorization")
                        {
                            *auth_seen.lock().unwrap() = Some(v.trim().to_string());
                        }
                    }

                    if req_line.starts_with("POST ") {
                        let offer_sdp =
                            String::from_utf8_lossy(&req_buf[hdr_end + 4..total_needed])
                                .to_string();
                        let udp = UdpSocket::bind("127.0.0.1:0").await.unwrap();
                        let udp_port = udp.local_addr().unwrap().port();
                        let local_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), udp_port);
                        let mut rtc = Rtc::builder()
                            .set_crypto_provider(Arc::new(str0m::crypto::from_feature_flags()))
                            .build(Instant::now());
                        rtc.add_local_candidate(Candidate::host(local_addr, "udp").unwrap());
                        let offer = SdpOffer::from_sdp_string(&offer_sdp).unwrap();
                        let answer = rtc.sdp_api().accept_offer(offer).unwrap();
                        let answer_sdp = answer.to_sdp_string();

                        peer_handle = Some(tokio::spawn(async move {
                            let mut buf = vec![0u8; 4096];
                            loop {
                                let next = loop {
                                    match rtc.poll_output().unwrap() {
                                        Output::Timeout(t) => break t,
                                        Output::Transmit(tx) => {
                                            let _ = udp.send_to(&tx.contents, tx.destination).await;
                                        }
                                        Output::Event(Event::Closed) => return,
                                        Output::Event(_) => {}
                                    }
                                };
                                let wait = next
                                    .saturating_duration_since(Instant::now())
                                    .clamp(Duration::from_millis(1), Duration::from_secs(1));
                                tokio::select! {
                                    _ = tokio::time::sleep(wait) => {
                                        let _ = rtc.handle_input(Input::Timeout(Instant::now()));
                                    }
                                    Ok((n, src)) = udp.recv_from(&mut buf) => {
                                        if let Ok(c) = (&buf[..n]).try_into() {
                                            let _ = rtc.handle_input(Input::Receive(Instant::now(), Receive {
                                                proto: Protocol::Udp,
                                                source: src,
                                                destination: local_addr,
                                                contents: c,
                                            }));
                                        }
                                    }
                                }
                            }
                        }));

                        let resp = format!(
                            "HTTP/1.1 201 Created\r\nContent-Type: application/sdp\r\nLocation: /whip/res-1\r\nContent-Length: {}\r\n\r\n{}",
                            answer_sdp.len(),
                            answer_sdp
                        );
                        let _ = stream.write_all(resp.as_bytes()).await;
                    } else if req_line.starts_with("DELETE ") {
                        *deleted_flag.lock().unwrap() = true;
                        let _ = stream
                            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n")
                            .await;
                        if let Some(h) = peer_handle.take() {
                            h.abort();
                        }
                    }
                    break;
                }
            }
        }
    });

    let cfg = WebRtcSessionConfig {
        url: format!("http://{http_addr}/whip"),
        settings: WebRtcSettings {
            mode: WebRtcMode::Whip,
            bearer_token: "my-whip-token".into(),
            enable_data_channel: true,
            ..Default::default()
        },
        headers: Vec::new(),
        verify_tls: true,
        timeout: Duration::from_secs(5),
    };
    let report = whip_health_check(cfg).await;
    assert!(
        report.ok,
        "expected whip_health_check ok, got {:?}",
        report.error
    );
    assert!(report.data_channel_open);
    assert_eq!(
        report.resource_url.as_deref(),
        Some(format!("http://{http_addr}/whip/res-1").as_str())
    );
    assert_eq!(
        auth_header_seen.lock().unwrap().as_deref(),
        Some("Bearer my-whip-token")
    );
    assert!(*deleted.lock().unwrap());
}
