//! End-to-end CLI tests for `getcat-cli stun` and `getcat-cli webrtc`.

use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket as StdUdpSocket};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use getcat_core::stun::protocol::{
    ATTR_SOFTWARE, ATTR_XOR_MAPPED_ADDRESS, MSG_BINDING_REQUEST, MSG_BINDING_RESPONSE, StunMessage,
};
use str0m::change::SdpOffer;
use str0m::net::{Protocol, Receive};
use str0m::{Candidate, Event, Input, Output, Rtc};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, UdpSocket};

#[test]
fn cli_stun_probes_mock_udp_server_and_outputs_json() {
    let sock = StdUdpSocket::bind("127.0.0.1:0").unwrap();
    let addr = sock.local_addr().unwrap();
    sock.set_read_timeout(Some(Duration::from_secs(3))).unwrap();

    let server = std::thread::spawn(move || {
        let mut buf = [0u8; 2048];
        if let Ok((n, src)) = sock.recv_from(&mut buf)
            && let Ok(req) = StunMessage::decode(&buf[..n])
            && req.msg_type == MSG_BINDING_REQUEST
        {
            let mut resp = StunMessage::new(MSG_BINDING_RESPONSE, req.transaction_id);
            resp.push_xor_addr(ATTR_XOR_MAPPED_ADDRESS, src);
            resp.push_str(ATTR_SOFTWARE, "CLI-MockSTUN");
            let _ = sock.send_to(&resp.encode(None, true), src);
        }
    });

    let out = Command::new(env!("CARGO_BIN_EXE_getcat-cli"))
        .args([
            "stun",
            &format!("stun:{addr}"),
            "--no-nat-check",
            "--reporter",
            "json",
        ])
        .output()
        .unwrap();

    server.join().unwrap();
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(json["software"], "CLI-MockSTUN");
    assert!(json["mapped_address"].as_str().is_some());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cli_webrtc_whip_connects_and_outputs_json() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let http_addr = listener.local_addr().unwrap();

    tokio::spawn(async move {
        let mut peer_task = None;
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

                        peer_task = Some(tokio::spawn(async move {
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
                            "HTTP/1.1 201 Created\r\nContent-Type: application/sdp\r\nLocation: /whip/s1\r\nContent-Length: {}\r\n\r\n{}",
                            answer_sdp.len(),
                            answer_sdp
                        );
                        let _ = stream.write_all(resp.as_bytes()).await;
                    } else if req_line.starts_with("DELETE ") {
                        let _ = stream
                            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n")
                            .await;
                        if let Some(h) = peer_task.take() {
                            h.abort();
                        }
                    }
                    break;
                }
            }
        }
    });

    let url = format!("http://{http_addr}/whip");
    let out = tokio::task::spawn_blocking(move || {
        Command::new(env!("CARGO_BIN_EXE_getcat-cli"))
            .args([
                "webrtc",
                &url,
                "--mode",
                "whip",
                "--timeout",
                "5000",
                "--reporter",
                "json",
            ])
            .output()
            .unwrap()
    })
    .await
    .unwrap();

    assert!(
        out.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(json["ok"], true);
    assert_eq!(json["data_channel_open"], true);
}
