//! Cross-platform unprivileged traceroute and ICMP echo probing.
//!
//! - macOS: unprivileged `SOCK_DGRAM` + `IPPROTO_ICMP` / `IPPROTO_ICMPV6` (with `/usr/sbin/traceroute` fallback).
//! - Linux: unprivileged UDP + `IP_RECVERR` / `IPV6_RECVERR` (`MSG_ERRQUEUE`) (with `tracepath`/`traceroute` fallback).
//! - Windows: Win32 `Iphlpapi.dll` `IcmpSendEcho` / `Icmp6SendEcho2` via `windows-sys`.

use std::collections::BTreeMap;
use std::net::IpAddr;
#[cfg(any(target_os = "macos", target_os = "linux"))]
use std::sync::atomic::{AtomicU8, Ordering};
use std::time::{Duration, Instant};

use tokio::sync::mpsc;

use super::DiagEvent;
use super::ping::PingSummary;
use super::target::{IpClassTag, classify_ip};

#[cfg(any(target_os = "macos", target_os = "linux"))]
static NEXT_RUN_TAG: AtomicU8 = AtomicU8::new(1);

/// Aggregated statistics for a single traceroute hop (TTL).
#[derive(Debug, Clone, PartialEq)]
pub struct HopStat {
    pub ttl: u8,
    /// Distinct router IPs observed at this hop (more than one under ECMP load balancing).
    pub ips: Vec<IpAddr>,
    /// Reverse DNS (PTR) hostnames keyed by hop IP.
    pub hostnames: BTreeMap<IpAddr, String>,
    pub ip_tag: Option<IpClassTag>,
    pub sent: u8,
    pub received: u8,
    pub rtts_ms: Vec<f64>,
    pub reached_dest: bool,
}

impl HopStat {
    pub fn new(ttl: u8) -> Self {
        Self {
            ttl,
            ips: Vec::new(),
            hostnames: BTreeMap::new(),
            ip_tag: None,
            sent: 0,
            received: 0,
            rtts_ms: Vec::new(),
            reached_dest: false,
        }
    }

    pub fn record_probe(
        &mut self,
        addr: Option<IpAddr>,
        rtt: Option<Duration>,
        reached_dest: bool,
    ) {
        self.sent = self.sent.saturating_add(1);
        if let Some(ip) = addr {
            if !self.ips.contains(&ip) {
                self.ips.push(ip);
            }
            if self.ip_tag.is_none() {
                self.ip_tag = Some(classify_ip(ip));
            }
        }
        if let Some(d) = rtt {
            self.received = self.received.saturating_add(1);
            self.rtts_ms.push(d.as_secs_f64() * 1000.0);
        }
        if reached_dest {
            self.reached_dest = true;
        }
    }

    pub fn loss_pct(&self) -> f64 {
        if self.sent == 0 {
            return 0.0;
        }
        let lost = self.sent.saturating_sub(self.received) as f64;
        (lost / self.sent as f64) * 100.0
    }

    pub fn min_ms(&self) -> Option<f64> {
        self.rtts_ms.iter().copied().min_by(|a, b| a.total_cmp(b))
    }

    pub fn avg_ms(&self) -> Option<f64> {
        if self.rtts_ms.is_empty() {
            return None;
        }
        Some(self.rtts_ms.iter().sum::<f64>() / self.rtts_ms.len() as f64)
    }

    pub fn max_ms(&self) -> Option<f64> {
        self.rtts_ms.iter().copied().max_by(|a, b| a.total_cmp(b))
    }
}

/// Decoded ICMP/ICMPv6 reply matched back to an outbound probe sequence number.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParsedIcmpReply {
    pub seq: u16,
    pub reached_dest: bool,
}

/// RFC 1071 16-bit one's complement checksum for IPv4 ICMP headers.
pub fn icmp_checksum(data: &[u8]) -> u16 {
    let mut sum: u32 = 0;
    let (pairs, rem) = data.as_chunks::<2>();
    for pair in pairs {
        sum += u16::from_be_bytes(*pair) as u32;
    }
    if let Some(&byte) = rem.first() {
        sum += (byte as u32) << 8;
    }
    while (sum >> 16) != 0 {
        sum = (sum & 0xffff) + (sum >> 16);
    }
    !(sum as u16)
}

/// Build an ICMPv4 (type 8) or ICMPv6 (type 128) Echo Request packet.
pub fn build_echo_request(ipv6: bool, id: u16, seq: u16) -> [u8; 24] {
    let mut pkt = [0u8; 24];
    pkt[0] = if ipv6 { 128 } else { 8 };
    pkt[1] = 0;
    pkt[4..6].copy_from_slice(&id.to_be_bytes());
    pkt[6..8].copy_from_slice(&seq.to_be_bytes());
    // Constant ASCII tag in payload so packets are identifiable in packet captures.
    pkt[8..14].copy_from_slice(b"GETCAT");
    if !ipv6 {
        let csum = icmp_checksum(&pkt);
        pkt[2..4].copy_from_slice(&csum.to_be_bytes());
    }
    pkt
}

/// Parse an IPv4 ICMP packet received on a `SOCK_DGRAM + IPPROTO_ICMP` socket.
///
/// On macOS/BSD, XNU prepends the outer IPv4 header to incoming `SOCK_DGRAM` ICMP datagrams,
/// whereas Linux delivers the ICMP header directly. Detecting the leading IPv4 version nibble
/// handles both layouts safely.
pub fn parse_icmpv4_reply(buf: &[u8], expected_run_tag: u8) -> Option<ParsedIcmpReply> {
    if buf.len() < 8 {
        return None;
    }
    let icmp = if (buf[0] >> 4) == 4 && buf.len() >= 28 {
        let ihl = ((buf[0] & 0x0f) as usize) * 4;
        if ihl < 20 || buf.len() < ihl + 8 {
            return None;
        }
        &buf[ihl..]
    } else {
        buf
    };

    let icmp_type = *icmp.first()?;
    match icmp_type {
        // Echo Reply
        0 => {
            let seq = u16::from_be_bytes([*icmp.get(6)?, *icmp.get(7)?]);
            if (seq >> 8) as u8 != expected_run_tag {
                return None;
            }
            Some(ParsedIcmpReply {
                seq,
                reached_dest: true,
            })
        }
        // Time Exceeded (11) or Destination Unreachable (3): inner IPv4 header + >=8 bytes of original ICMP.
        11 | 3 => {
            let inner = icmp.get(8..)?;
            let inner_ver = (*inner.first()?) >> 4;
            if inner_ver != 4 {
                return None;
            }
            let inner_ihl = ((*inner.first()? & 0x0f) as usize) * 4;
            if inner_ihl < 20 {
                return None;
            }
            let orig_icmp = inner.get(inner_ihl..)?;
            if *orig_icmp.first()? != 8 {
                return None;
            }
            let seq = u16::from_be_bytes([*orig_icmp.get(6)?, *orig_icmp.get(7)?]);
            if (seq >> 8) as u8 != expected_run_tag {
                return None;
            }
            Some(ParsedIcmpReply {
                seq,
                reached_dest: icmp_type == 3,
            })
        }
        _ => None,
    }
}

/// Parse an ICMPv6 packet received on a `SOCK_DGRAM + IPPROTO_ICMPV6` socket.
pub fn parse_icmpv6_reply(buf: &[u8], expected_run_tag: u8) -> Option<ParsedIcmpReply> {
    let icmp_type = *buf.first()?;
    match icmp_type {
        // Echo Reply (129)
        129 => {
            let seq = u16::from_be_bytes([*buf.get(6)?, *buf.get(7)?]);
            if (seq >> 8) as u8 != expected_run_tag {
                return None;
            }
            Some(ParsedIcmpReply {
                seq,
                reached_dest: true,
            })
        }
        // Time Exceeded (3) or Destination Unreachable (1): 8-byte ICMPv6 + 40-byte inner IPv6 + 8-byte orig ICMPv6.
        3 | 1 => {
            let orig_icmp = buf.get(48..)?;
            if *orig_icmp.first()? != 128 {
                return None;
            }
            let seq = u16::from_be_bytes([*orig_icmp.get(6)?, *orig_icmp.get(7)?]);
            if (seq >> 8) as u8 != expected_run_tag {
                return None;
            }
            Some(ParsedIcmpReply {
                seq,
                reached_dest: icmp_type == 1,
            })
        }
        _ => None,
    }
}

/// One parsed probe sample from a `traceroute -n` output line: `(hop_ip, rtt, reached_dest)`.
pub type CliProbeSample = (Option<IpAddr>, Option<Duration>, bool);

/// Parse one numeric line from `traceroute -n` output (`" 2  10.0.0.1  1.234 ms  1.456 ms  *"`).
pub fn parse_traceroute_line(line: &str, target_ip: IpAddr) -> Option<(u8, Vec<CliProbeSample>)> {
    let tokens: Vec<&str> = line.split_whitespace().collect();
    let ttl: u8 = tokens.first()?.parse().ok()?;
    if ttl == 0 {
        return None;
    }

    let mut current_ip: Option<IpAddr> = None;
    let mut probes = Vec::new();
    let mut i = 1;
    while i < tokens.len() {
        let tok = tokens[i];
        if tok == "*" {
            probes.push((None, None, false));
            i += 1;
            continue;
        }
        if let Ok(ip) = tok.trim_matches(['(', ')']).parse::<IpAddr>() {
            current_ip = Some(ip);
            i += 1;
            continue;
        }
        if let Ok(ms) = tok.parse::<f64>()
            && tokens
                .get(i + 1)
                .is_some_and(|u| u.eq_ignore_ascii_case("ms"))
        {
            let reached = current_ip == Some(target_ip);
            probes.push((
                current_ip,
                Some(Duration::from_secs_f64((ms / 1000.0).max(0.0))),
                reached,
            ));
            i += 2;
            continue;
        }
        i += 1;
    }

    if probes.is_empty() {
        None
    } else {
        Some((ttl, probes))
    }
}

/// Run an unprivileged traceroute and stream per-probe `DiagEvent::HopProbe` updates.
pub async fn run_traceroute(
    target_ip: IpAddr,
    max_hops: u8,
    probes_per_hop: u8,
    timeout: Duration,
    tx: mpsc::Sender<DiagEvent>,
) -> (u8, bool, Option<String>) {
    let max_hops = max_hops.clamp(1, 64);
    let probes_per_hop = probes_per_hop.clamp(1, 5);

    // Short-circuit loopback targets so local tests and localhost diagnostics finish instantly.
    if target_ip.is_loopback() {
        let started = Instant::now();
        let rtt = match icmp_echo_ping(target_ip, 1, Duration::from_millis(300)).await {
            Some(s) if s.received > 0 => {
                Some(Duration::from_secs_f64(s.avg_ms().unwrap_or(0.1) / 1000.0))
            }
            _ => Some(started.elapsed().max(Duration::from_micros(100))),
        };
        let _ = tx
            .send(DiagEvent::HopProbe {
                ttl: 1,
                addr: Some(target_ip),
                rtt,
                reached_dest: true,
            })
            .await;
        return (1, true, None);
    }

    #[cfg(target_os = "macos")]
    {
        match macos::trace(target_ip, max_hops, probes_per_hop, timeout, tx.clone()).await {
            Ok(summary) => summary,
            Err(err) => {
                tracing::debug!(%err, "native macOS ICMP traceroute unavailable, falling back to /usr/sbin/traceroute");
                unix_cli_fallback(target_ip, max_hops, probes_per_hop, tx).await
            }
        }
    }

    #[cfg(target_os = "linux")]
    {
        match linux::trace(target_ip, max_hops, probes_per_hop, timeout, tx.clone()).await {
            Ok(summary) => summary,
            Err(err) => {
                tracing::debug!(%err, "native Linux IP_RECVERR traceroute unavailable, falling back to CLI");
                unix_cli_fallback(target_ip, max_hops, probes_per_hop, tx).await
            }
        }
    }

    #[cfg(target_os = "windows")]
    {
        windows::trace(target_ip, max_hops, probes_per_hop, timeout, tx).await
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        let _ = (timeout, tx);
        (
            0,
            false,
            Some("Traceroute is not supported on this platform".to_string()),
        )
    }
}

/// Unprivileged ICMP Echo ping returning `None` if OS permissions deny ICMP sockets.
pub async fn icmp_echo_ping(ip: IpAddr, rounds: u8, timeout: Duration) -> Option<PingSummary> {
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    {
        unix_icmp_ping(ip, rounds, timeout).await
    }
    #[cfg(target_os = "windows")]
    {
        windows::icmp_ping(ip, rounds, timeout).await
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        let _ = (ip, rounds, timeout);
        None
    }
}

#[cfg(unix)]
async fn unix_cli_fallback(
    target_ip: IpAddr,
    max_hops: u8,
    probes_per_hop: u8,
    tx: mpsc::Sender<DiagEvent>,
) -> (u8, bool, Option<String>) {
    let res = tokio::task::spawn_blocking(move || {
        use std::io::{BufRead, BufReader};
        use std::process::{Command, Stdio};

        let candidates: &[&str] = match target_ip {
            IpAddr::V4(_) => &["/usr/sbin/traceroute", "traceroute"],
            IpAddr::V6(_) => &["/usr/sbin/traceroute6", "traceroute6", "traceroute"],
        };
        let mut child = None;
        for bin in candidates {
            let mut cmd = Command::new(bin);
            if matches!(target_ip, IpAddr::V6(_)) && *bin == "traceroute" {
                cmd.arg("-6");
            }
            cmd.args([
                "-n",
                "-q",
                &probes_per_hop.to_string(),
                "-w",
                "1",
                "-m",
                &max_hops.to_string(),
                &target_ip.to_string(),
            ])
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
            if let Ok(spawned) = cmd.spawn() {
                child = Some(spawned);
                break;
            }
        }
        let Some(mut child) = child else {
            return (
                0u8,
                false,
                Some("traceroute binary not found and unprivileged ICMP unavailable".to_string()),
            );
        };
        let Some(stdout) = child.stdout.take() else {
            let _ = child.kill();
            return (
                0u8,
                false,
                Some("failed to capture traceroute output".to_string()),
            );
        };

        let mut max_seen = 0u8;
        let mut reached = false;
        let reader = BufReader::new(stdout);
        for line in reader.lines().map_while(Result::ok) {
            if let Some((ttl, probes)) = parse_traceroute_line(&line, target_ip) {
                max_seen = max_seen.max(ttl);
                for (addr, rtt, hit) in probes {
                    if hit {
                        reached = true;
                    }
                    if tx
                        .blocking_send(DiagEvent::HopProbe {
                            ttl,
                            addr,
                            rtt,
                            reached_dest: hit,
                        })
                        .is_err()
                    {
                        let _ = child.kill();
                        let _ = child.wait();
                        return (max_seen, reached, None);
                    }
                }
            }
        }
        let _ = child.wait();
        (max_seen, reached, None)
    })
    .await;

    res.unwrap_or_else(|e| (0, false, Some(e.to_string())))
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
async fn unix_icmp_ping(ip: IpAddr, rounds: u8, timeout: Duration) -> Option<PingSummary> {
    use socket2::{Domain, Protocol, SockAddr, Socket, Type};
    use std::mem::MaybeUninit;
    use std::net::SocketAddr;
    use tokio::io::unix::AsyncFd;

    let (domain, proto, is_v6) = match ip {
        IpAddr::V4(_) => (Domain::IPV4, Protocol::ICMPV4, false),
        IpAddr::V6(_) => (Domain::IPV6, Protocol::ICMPV6, true),
    };
    let sock = Socket::new(domain, Type::DGRAM, Some(proto)).ok()?;
    sock.set_nonblocking(true).ok()?;
    // SAFETY: `socket2::Socket` owns the underlying file descriptor exclusively for its lifetime.
    let async_fd = unsafe { AsyncFd::register(sock) }.ok()?;

    let run_tag = NEXT_RUN_TAG.fetch_add(1, Ordering::Relaxed);
    let dest = SockAddr::from(SocketAddr::new(ip, 0));
    let mut rtts_ms = Vec::with_capacity(rounds as usize);
    let mut last_error = None;

    for i in 0..rounds {
        if i > 0 {
            tokio::time::sleep(Duration::from_millis(80)).await;
        }
        let seq = ((run_tag as u16) << 8) | (i as u16);
        let pkt = build_echo_request(is_v6, (std::process::id() & 0xffff) as u16, seq);
        let started = Instant::now();
        if let Err(e) = async_fd.get_ref().send_to(&pkt, &dest) {
            last_error = Some(e.to_string());
            continue;
        }
        let deadline = tokio::time::Instant::now() + timeout;
        let mut matched = false;
        loop {
            let now = tokio::time::Instant::now();
            if now >= deadline {
                break;
            }
            let Ok(Ok(mut guard)) = tokio::time::timeout(deadline - now, async_fd.readable()).await
            else {
                break;
            };
            let mut raw = [MaybeUninit::new(0u8); 1500];
            match guard.try_io(|inner| inner.get_ref().recv_from(&mut raw)) {
                Ok(Ok((n, _))) => {
                    // SAFETY: Every element of `raw` was initialized to `0u8`, and `recv_from`
                    // guarantees `n <= raw.len()`.
                    let slice = unsafe { std::slice::from_raw_parts(raw.as_ptr().cast::<u8>(), n) };
                    let parsed = if is_v6 {
                        parse_icmpv6_reply(slice, run_tag)
                    } else {
                        parse_icmpv4_reply(slice, run_tag)
                    };
                    if let Some(reply) = parsed
                        && reply.seq == seq
                        && reply.reached_dest
                    {
                        rtts_ms.push(started.elapsed().as_secs_f64() * 1000.0);
                        matched = true;
                        break;
                    }
                }
                Ok(Err(e)) => {
                    last_error = Some(e.to_string());
                    break;
                }
                Err(_would_block) => continue,
            }
        }
        if !matched && last_error.is_none() {
            last_error = Some("timed out".to_string());
        }
    }

    Some(PingSummary {
        ip,
        sent: rounds,
        received: rtts_ms.len() as u8,
        rtts_ms,
        last_error,
    })
}

#[cfg(target_os = "macos")]
mod macos {
    use super::*;
    use socket2::{Domain, Protocol, SockAddr, Socket, Type};
    use std::collections::HashMap;
    use std::mem::MaybeUninit;
    use std::net::SocketAddr;
    use tokio::io::unix::AsyncFd;

    struct PendingProbe {
        ttl: u8,
        sent_at: Instant,
        answered: bool,
    }

    pub async fn trace(
        target_ip: IpAddr,
        max_hops: u8,
        probes_per_hop: u8,
        timeout: Duration,
        tx: mpsc::Sender<DiagEvent>,
    ) -> Result<(u8, bool, Option<String>), String> {
        let (domain, proto, is_v6) = match target_ip {
            IpAddr::V4(_) => (Domain::IPV4, Protocol::ICMPV4, false),
            IpAddr::V6(_) => (Domain::IPV6, Protocol::ICMPV6, true),
        };
        let sock = Socket::new(domain, Type::DGRAM, Some(proto)).map_err(|e| e.to_string())?;
        sock.set_nonblocking(true).map_err(|e| e.to_string())?;
        // SAFETY: `socket2::Socket` owns the underlying file descriptor exclusively for its lifetime.
        let async_fd = unsafe { AsyncFd::register(sock) }.map_err(|e| e.to_string())?;

        let run_tag = NEXT_RUN_TAG.fetch_add(1, Ordering::Relaxed);
        let pid = (std::process::id() & 0xffff) as u16;
        let dest = SockAddr::from(SocketAddr::new(target_ip, 0));

        // Up to 256 probes fit inside the low 8 bits of `icmp_seq`.
        let effective_max = max_hops.min(255 / probes_per_hop.max(1)).max(1);
        let mut pending: HashMap<u16, PendingProbe> = HashMap::new();
        let mut dest_ttl: Option<u8> = None;
        let mut next_probe_idx: u8 = 0;

        // Send all probes in interleaved rounds (TTL 1..=N) with light 6 ms pacing so routers
        // respond concurrently without triggering burst rate limits.
        let mut schedule: Vec<u8> =
            Vec::with_capacity((effective_max as usize) * (probes_per_hop as usize));
        for _round in 0..probes_per_hop {
            for ttl in 1..=effective_max {
                schedule.push(ttl);
            }
        }
        let mut sched_cursor = 0usize;
        let mut last_send = tokio::time::Instant::now() - Duration::from_millis(10);
        let mut last_probe_sent_at = Instant::now();

        loop {
            // Stop scheduling TTLs deeper than the discovered destination hop.
            while sched_cursor < schedule.len() {
                let ttl = schedule[sched_cursor];
                if dest_ttl.is_some_and(|d| ttl > d) {
                    sched_cursor += 1;
                    continue;
                }
                break;
            }

            let can_send = sched_cursor < schedule.len();
            if can_send && last_send.elapsed() >= Duration::from_millis(6) {
                let ttl = schedule[sched_cursor];
                sched_cursor += 1;
                let seq = ((run_tag as u16) << 8) | (next_probe_idx as u16);
                next_probe_idx = next_probe_idx.wrapping_add(1);

                let ttl_res = if is_v6 {
                    async_fd.get_ref().set_unicast_hops_v6(ttl as u32)
                } else {
                    async_fd.get_ref().set_ttl_v4(ttl as u32)
                };
                if ttl_res.is_ok() {
                    let pkt = build_echo_request(is_v6, pid, seq);
                    if async_fd.get_ref().send_to(&pkt, &dest).is_ok() {
                        let now = Instant::now();
                        last_send = tokio::time::Instant::now();
                        last_probe_sent_at = now;
                        pending.insert(
                            seq,
                            PendingProbe {
                                ttl,
                                sent_at: now,
                                answered: false,
                            },
                        );
                    }
                }
            }

            let wait = if sched_cursor < schedule.len() {
                Duration::from_millis(6)
            } else {
                let remaining_active = pending.values().any(|p| {
                    !p.answered
                        && dest_ttl.is_none_or(|d| p.ttl <= d)
                        && p.sent_at.elapsed() < timeout
                });
                if !remaining_active {
                    break;
                }
                Duration::from_millis(25)
            };

            if let Ok(Ok(mut guard)) = tokio::time::timeout(wait, async_fd.readable()).await {
                loop {
                    let mut raw = [MaybeUninit::new(0u8); 1500];
                    match guard.try_io(|inner| inner.get_ref().recv_from(&mut raw)) {
                        Ok(Ok((n, peer))) => {
                            // SAFETY: Every element of `raw` was initialized to `0u8`, and
                            // `recv_from` guarantees `n <= raw.len()`.
                            let slice =
                                unsafe { std::slice::from_raw_parts(raw.as_ptr().cast::<u8>(), n) };
                            let parsed = if is_v6 {
                                parse_icmpv6_reply(slice, run_tag)
                            } else {
                                parse_icmpv4_reply(slice, run_tag)
                            };
                            if let Some(reply) = parsed
                                && let Some(entry) = pending.get_mut(&reply.seq)
                                && !entry.answered
                            {
                                entry.answered = true;
                                let rtt = entry.sent_at.elapsed();
                                let peer_ip = peer.as_socket().map(|s| s.ip());
                                let hit = reply.reached_dest || peer_ip == Some(target_ip);
                                if hit {
                                    dest_ttl =
                                        Some(dest_ttl.map_or(entry.ttl, |d| d.min(entry.ttl)));
                                }
                                if dest_ttl.is_none_or(|d| entry.ttl <= d) {
                                    let _ = tx
                                        .send(DiagEvent::HopProbe {
                                            ttl: entry.ttl,
                                            addr: peer_ip,
                                            rtt: Some(rtt),
                                            reached_dest: hit,
                                        })
                                        .await;
                                }
                            }
                        }
                        Ok(Err(_)) | Err(_) => break,
                    }
                }
            }

            // Hard cap after all scheduled probes have been sent.
            if sched_cursor >= schedule.len()
                && last_probe_sent_at.elapsed() >= timeout + Duration::from_millis(100)
            {
                break;
            }
        }

        let final_hops = dest_ttl.unwrap_or_else(|| {
            pending
                .values()
                .filter(|p| p.answered)
                .map(|p| p.ttl)
                .max()
                .unwrap_or(effective_max)
        });

        // Emit explicit timeouts for probes within `1..=final_hops` that never answered so loss% is exact.
        let mut unanswered: Vec<u8> = pending
            .values()
            .filter(|p| !p.answered && p.ttl <= final_hops)
            .map(|p| p.ttl)
            .collect();
        unanswered.sort_unstable();
        for ttl in unanswered {
            let _ = tx
                .send(DiagEvent::HopProbe {
                    ttl,
                    addr: None,
                    rtt: None,
                    reached_dest: false,
                })
                .await;
        }

        Ok((final_hops, dest_ttl.is_some(), None))
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use socket2::{Domain, SockAddr, Socket, Type};
    use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
    use std::os::fd::AsRawFd;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU8, Ordering};
    use tokio::io::unix::AsyncFd;
    use tokio::sync::Semaphore;

    const BASE_UDP_PORT: u16 = 33434;

    pub async fn trace(
        target_ip: IpAddr,
        max_hops: u8,
        probes_per_hop: u8,
        timeout: Duration,
        tx: mpsc::Sender<DiagEvent>,
    ) -> Result<(u8, bool, Option<String>), String> {
        // Verify unprivileged UDP + IP_RECVERR works before spawning probes.
        let test_sock = open_recverr_socket(target_ip, 1)?;
        drop(test_sock);

        let sem = Arc::new(Semaphore::new(16));
        let min_dest = Arc::new(AtomicU8::new(u8::MAX));
        let mut handles = Vec::new();
        let mut seq_idx: u16 = 0;

        for ttl in 1..=max_hops {
            for _ in 0..probes_per_hop {
                let port = BASE_UDP_PORT.wrapping_add(seq_idx % 1000);
                seq_idx = seq_idx.wrapping_add(1);
                let sem = sem.clone();
                let min_dest = min_dest.clone();
                let tx = tx.clone();
                handles.push(tokio::spawn(async move {
                    let Ok(_permit) = sem.acquire().await else {
                        return None;
                    };
                    if ttl > min_dest.load(Ordering::Relaxed) {
                        return None;
                    }
                    let outcome = probe_udp_recverr(target_ip, port, ttl, timeout).await;
                    if let Some((addr, rtt, hit)) = outcome {
                        if hit {
                            min_dest.fetch_min(ttl, Ordering::Relaxed);
                        }
                        if ttl <= min_dest.load(Ordering::Relaxed) {
                            let _ = tx
                                .send(DiagEvent::HopProbe {
                                    ttl,
                                    addr: Some(addr),
                                    rtt: Some(rtt),
                                    reached_dest: hit,
                                })
                                .await;
                        }
                        Some((ttl, true, hit))
                    } else {
                        if ttl <= min_dest.load(Ordering::Relaxed) {
                            let _ = tx
                                .send(DiagEvent::HopProbe {
                                    ttl,
                                    addr: None,
                                    rtt: None,
                                    reached_dest: false,
                                })
                                .await;
                        }
                        Some((ttl, false, false))
                    }
                }));
            }
        }

        let mut max_answered = 0u8;
        for h in handles {
            if let Ok(Some((ttl, answered, _))) = h.await
                && answered
            {
                max_answered = max_answered.max(ttl);
            }
        }
        let dest = min_dest.load(Ordering::Relaxed);
        let reached = dest != u8::MAX;
        let total_hops = if reached { dest } else { max_answered.max(1) };
        Ok((total_hops, reached, None))
    }

    fn open_recverr_socket(target_ip: IpAddr, ttl: u8) -> Result<Socket, String> {
        let (domain, level, opt) = match target_ip {
            IpAddr::V4(_) => (Domain::IPV4, libc::SOL_IP, libc::IP_RECVERR),
            IpAddr::V6(_) => (Domain::IPV6, libc::SOL_IPV6, libc::IPV6_RECVERR),
        };
        let sock = Socket::new(domain, Type::DGRAM, None).map_err(|e| e.to_string())?;
        sock.set_nonblocking(true).map_err(|e| e.to_string())?;
        match target_ip {
            IpAddr::V4(_) => sock.set_ttl_v4(ttl as u32).map_err(|e| e.to_string())?,
            IpAddr::V6(_) => sock
                .set_unicast_hops_v6(ttl as u32)
                .map_err(|e| e.to_string())?,
        }
        let enable: libc::c_int = 1;
        // SAFETY: `sock` is a live raw socket fd and `enable` points to a valid stack `c_int` of `sizeof(c_int)` bytes.
        let rc = unsafe {
            libc::setsockopt(
                sock.as_raw_fd(),
                level,
                opt,
                (&enable as *const libc::c_int).cast(),
                std::mem::size_of::<libc::c_int>() as libc::socklen_t,
            )
        };
        if rc != 0 {
            return Err(std::io::Error::last_os_error().to_string());
        }
        Ok(sock)
    }

    async fn probe_udp_recverr(
        target_ip: IpAddr,
        port: u16,
        ttl: u8,
        timeout: Duration,
    ) -> Option<(IpAddr, Duration, bool)> {
        let sock = open_recverr_socket(target_ip, ttl).ok()?;
        let dest = SockAddr::from(SocketAddr::new(target_ip, port));
        sock.connect(&dest).ok()?;
        // SAFETY: `socket2::Socket` owns the underlying file descriptor exclusively for its lifetime.
        let async_fd = unsafe { AsyncFd::register(sock) }.ok()?;
        let started = Instant::now();
        async_fd.get_ref().send(b"GETCAT-TRACE-PROBE").ok()?;

        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let now = tokio::time::Instant::now();
            if now >= deadline {
                return None;
            }
            let Ok(Ok(mut guard)) = tokio::time::timeout(deadline - now, async_fd.readable()).await
            else {
                return None;
            };
            if let Some((ip, reached)) = read_errqueue(async_fd.get_ref().as_raw_fd(), target_ip) {
                return Some((ip, started.elapsed(), reached));
            }
            guard.clear_ready();
        }
    }

    fn read_errqueue(fd: libc::c_int, target_ip: IpAddr) -> Option<(IpAddr, bool)> {
        let mut data = [0u8; 256];
        let mut iov = libc::iovec {
            iov_base: data.as_mut_ptr().cast(),
            iov_len: data.len(),
        };
        let mut cmsg_buf = [0u8; 512];
        // SAFETY: `libc::msghdr` is a plain C struct whose all-zero representation is valid.
        let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
        msg.msg_iov = &mut iov;
        msg.msg_iovlen = 1;
        msg.msg_control = cmsg_buf.as_mut_ptr().cast();
        msg.msg_controllen = cmsg_buf.len();

        // SAFETY: `fd` is an open socket descriptor and `msg` points to live stack buffers.
        let n = unsafe { libc::recvmsg(fd, &mut msg, libc::MSG_ERRQUEUE) };
        if n < 0 {
            return None;
        }

        // SAFETY: `msg` was populated by a successful `recvmsg` call with `cmsg_buf` still live.
        let mut cmsg = unsafe { libc::CMSG_FIRSTHDR(&msg) };
        while !cmsg.is_null() {
            // SAFETY: `CMSG_FIRSTHDR`/`CMSG_NXTHDR` returned a non-null aligned `cmsghdr` inside `cmsg_buf`.
            let hdr = unsafe { &*cmsg };
            let is_v4 = hdr.cmsg_level == libc::SOL_IP && hdr.cmsg_type == libc::IP_RECVERR;
            let is_v6 = hdr.cmsg_level == libc::SOL_IPV6 && hdr.cmsg_type == libc::IPV6_RECVERR;
            if is_v4 || is_v6 {
                // SAFETY: `IP_RECVERR`/`IPV6_RECVERR` control data begins with `sock_extended_err`.
                let err_ptr = unsafe { libc::CMSG_DATA(cmsg).cast::<libc::sock_extended_err>() };
                // SAFETY: Kernel wrote a complete `sock_extended_err` structure into the cmsg payload.
                let err = unsafe { &*err_ptr };
                // SAFETY: Linux places the offending `sockaddr_in`/`sockaddr_in6` immediately after `sock_extended_err`.
                let offender_ptr = unsafe { err_ptr.add(1) };
                let ip = if is_v4 {
                    // SAFETY: `IP_RECVERR` appends a `sockaddr_in` after `sock_extended_err`.
                    let sin = unsafe { &*(offender_ptr.cast::<libc::sockaddr_in>()) };
                    IpAddr::V4(Ipv4Addr::from(u32::from_be(sin.sin_addr.s_addr)))
                } else {
                    // SAFETY: `IPV6_RECVERR` appends a `sockaddr_in6` after `sock_extended_err`.
                    let sin6 = unsafe { &*(offender_ptr.cast::<libc::sockaddr_in6>()) };
                    IpAddr::V6(Ipv6Addr::from(sin6.sin6_addr.s6_addr))
                };
                let reached =
                    (is_v4 && err.ee_type == 3) || (is_v6 && err.ee_type == 1) || ip == target_ip;
                return Some((ip, reached));
            }
            // SAFETY: `cmsg` is a valid header pointer within `msg`'s control buffer.
            cmsg = unsafe { libc::CMSG_NXTHDR(&msg, cmsg) };
        }
        None
    }
}

#[cfg(target_os = "windows")]
mod windows {
    use super::*;
    use std::net::{Ipv4Addr, Ipv6Addr};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU8, Ordering};
    use tokio::sync::Semaphore;
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::NetworkManagement::IpHelper::{
        ICMP_ECHO_REPLY, ICMPV6_ECHO_REPLY_LH, IP_OPTION_INFORMATION, IP_SUCCESS,
        IP_TTL_EXPIRED_TRANSIT, Icmp6CreateFile, Icmp6SendEcho2, IcmpCloseHandle, IcmpCreateFile,
        IcmpSendEcho,
    };
    use windows_sys::Win32::Networking::WinSock::{AF_INET6, SOCKADDR_IN6};

    fn single_icmp_probe(
        target_ip: IpAddr,
        ttl: u8,
        timeout_ms: u32,
    ) -> Option<(IpAddr, Duration, bool)> {
        let payload = b"GETCAT-DIAG-PROBE";
        let opts = IP_OPTION_INFORMATION {
            Ttl: ttl,
            Tos: 0,
            Flags: 0,
            OptionsSize: 0,
            OptionsData: core::ptr::null_mut(),
        };
        // 256-byte 8-byte-aligned buffer satisfies `ICMP_ECHO_REPLY` + payload + 8-byte ICMP error.
        let mut reply_buf = [0u64; 32];
        let reply_size = (reply_buf.len() * std::mem::size_of::<u64>()) as u32;

        match target_ip {
            IpAddr::V4(v4) => {
                // SAFETY: `IcmpCreateFile` takes no arguments and returns a handle or `INVALID_HANDLE_VALUE`.
                let handle = unsafe { IcmpCreateFile() };
                if handle.is_null() || handle == INVALID_HANDLE_VALUE {
                    return None;
                }
                // Win32 IPAddr stores IPv4 octets in network byte order in memory.
                let dest = u32::from_ne_bytes(v4.octets());
                // SAFETY: `handle` is valid, and `payload`, `opts`, and `reply_buf` are valid for the call.
                let count = unsafe {
                    IcmpSendEcho(
                        handle,
                        dest,
                        payload.as_ptr().cast(),
                        payload.len() as u16,
                        &opts,
                        reply_buf.as_mut_ptr().cast(),
                        reply_size,
                        timeout_ms,
                    )
                };
                // SAFETY: `handle` was created by `IcmpCreateFile` and is closed exactly once.
                unsafe {
                    IcmpCloseHandle(handle);
                }
                if count == 0 {
                    return None;
                }
                // SAFETY: `IcmpSendEcho` returned `count > 0` and wrote `ICMP_ECHO_REPLY` into 8-byte-aligned `reply_buf`.
                let reply = unsafe { &*(reply_buf.as_ptr().cast::<ICMP_ECHO_REPLY>()) };
                let addr = IpAddr::V4(Ipv4Addr::from(reply.Address.to_ne_bytes()));
                let rtt = Duration::from_millis(reply.RoundTripTime as u64);
                match reply.Status {
                    IP_SUCCESS => Some((addr, rtt, true)),
                    IP_TTL_EXPIRED_TRANSIT => Some((addr, rtt, addr == target_ip)),
                    _ => None,
                }
            }
            IpAddr::V6(v6) => {
                // SAFETY: `Icmp6CreateFile` takes no arguments and returns a handle or `INVALID_HANDLE_VALUE`.
                let handle = unsafe { Icmp6CreateFile() };
                if handle.is_null() || handle == INVALID_HANDLE_VALUE {
                    return None;
                }
                // SAFETY: `SOCKADDR_IN6` is a plain Win32 C struct whose zeroed representation is valid.
                let mut src: SOCKADDR_IN6 = unsafe { core::mem::zeroed() };
                src.sin6_family = AF_INET6;
                // SAFETY: `SOCKADDR_IN6` is a plain Win32 C struct whose zeroed representation is valid.
                let mut dst: SOCKADDR_IN6 = unsafe { core::mem::zeroed() };
                dst.sin6_family = AF_INET6;
                dst.sin6_addr.u.Byte = v6.octets();
                // SAFETY: `handle`, `src`, `dst`, `payload`, `opts`, and `reply_buf` are valid for the call.
                let count = unsafe {
                    Icmp6SendEcho2(
                        handle,
                        core::ptr::null_mut(),
                        None,
                        core::ptr::null(),
                        &src,
                        &dst,
                        payload.as_ptr().cast(),
                        payload.len() as u16,
                        &opts,
                        reply_buf.as_mut_ptr().cast(),
                        reply_size,
                        timeout_ms,
                    )
                };
                // SAFETY: `handle` was created by `Icmp6CreateFile` and is closed exactly once.
                unsafe {
                    IcmpCloseHandle(handle);
                }
                if count == 0 {
                    return None;
                }
                // SAFETY: `Icmp6SendEcho2` returned `count > 0` and wrote `ICMPV6_ECHO_REPLY_LH` into 8-byte-aligned `reply_buf`.
                let reply = unsafe { &*(reply_buf.as_ptr().cast::<ICMPV6_ECHO_REPLY_LH>()) };
                let addr = IpAddr::V6(Ipv6Addr::from(reply.Address.sin6_addr.map(u16::from_be)));
                let rtt = Duration::from_millis(reply.RoundTripTime as u64);
                match reply.Status {
                    IP_SUCCESS => Some((addr, rtt, true)),
                    IP_TTL_EXPIRED_TRANSIT => Some((addr, rtt, addr == target_ip)),
                    _ => None,
                }
            }
        }
    }

    pub async fn icmp_ping(ip: IpAddr, rounds: u8, timeout: Duration) -> Option<PingSummary> {
        let timeout_ms = timeout.as_millis().clamp(100, 10_000) as u32;
        tokio::task::spawn_blocking(move || {
            let mut rtts_ms = Vec::with_capacity(rounds as usize);
            for i in 0..rounds {
                if i > 0 {
                    std::thread::sleep(Duration::from_millis(80));
                }
                if let Some((_, rtt, true)) = single_icmp_probe(ip, 128, timeout_ms) {
                    rtts_ms.push(rtt.as_secs_f64() * 1000.0);
                }
            }
            PingSummary {
                ip,
                sent: rounds,
                received: rtts_ms.len() as u8,
                rtts_ms,
                last_error: None,
            }
        })
        .await
        .ok()
    }

    pub async fn trace(
        target_ip: IpAddr,
        max_hops: u8,
        probes_per_hop: u8,
        timeout: Duration,
        tx: mpsc::Sender<DiagEvent>,
    ) -> (u8, bool, Option<String>) {
        let timeout_ms = timeout.as_millis().clamp(200, 5_000) as u32;
        let sem = Arc::new(Semaphore::new(16));
        let min_dest = Arc::new(AtomicU8::new(u8::MAX));
        let mut handles = Vec::new();

        for ttl in 1..=max_hops {
            for _ in 0..probes_per_hop {
                let sem = sem.clone();
                let min_dest = min_dest.clone();
                let tx = tx.clone();
                handles.push(tokio::spawn(async move {
                    let Ok(_permit) = sem.acquire().await else {
                        return None;
                    };
                    if ttl > min_dest.load(Ordering::Relaxed) {
                        return None;
                    }
                    let res = tokio::task::spawn_blocking(move || {
                        single_icmp_probe(target_ip, ttl, timeout_ms)
                    })
                    .await
                    .ok()
                    .flatten();
                    match res {
                        Some((addr, rtt, hit)) => {
                            if hit {
                                min_dest.fetch_min(ttl, Ordering::Relaxed);
                            }
                            if ttl <= min_dest.load(Ordering::Relaxed) {
                                let _ = tx
                                    .send(DiagEvent::HopProbe {
                                        ttl,
                                        addr: Some(addr),
                                        rtt: Some(rtt),
                                        reached_dest: hit,
                                    })
                                    .await;
                            }
                            Some((ttl, true))
                        }
                        None => {
                            if ttl <= min_dest.load(Ordering::Relaxed) {
                                let _ = tx
                                    .send(DiagEvent::HopProbe {
                                        ttl,
                                        addr: None,
                                        rtt: None,
                                        reached_dest: false,
                                    })
                                    .await;
                            }
                            Some((ttl, false))
                        }
                    }
                }));
            }
        }

        let mut max_answered = 0u8;
        for h in handles {
            if let Ok(Some((ttl, true))) = h.await {
                max_answered = max_answered.max(ttl);
            }
        }
        let dest = min_dest.load(Ordering::Relaxed);
        let reached = dest != u8::MAX;
        let total = if reached { dest } else { max_answered.max(1) };
        (total, reached, None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;

    #[test]
    fn parses_ipv4_time_exceeded_with_outer_ip_header() {
        let run_tag = 0x5au8;
        let seq = ((run_tag as u16) << 8) | 0x07;
        let orig = build_echo_request(false, 0x1234, seq);

        // Outer IPv4 header (20 bytes, IHL=5)
        let mut buf = vec![0u8; 20];
        buf[0] = 0x45;
        // Outer ICMP Time Exceeded (type=11, code=0, 8 bytes)
        buf.extend_from_slice(&[11, 0, 0, 0, 0, 0, 0, 0]);
        // Inner original IPv4 header (20 bytes, IHL=5)
        let mut inner_ip = [0u8; 20];
        inner_ip[0] = 0x45;
        buf.extend_from_slice(&inner_ip);
        // First 8 bytes of original ICMP Echo Request
        buf.extend_from_slice(&orig[..8]);

        let parsed = parse_icmpv4_reply(&buf, run_tag).expect("should match time exceeded");
        assert_eq!(parsed.seq, seq);
        assert!(!parsed.reached_dest);
        // Mismatched run tag must be ignored.
        assert!(parse_icmpv4_reply(&buf, run_tag.wrapping_add(1)).is_none());
    }

    #[test]
    fn parses_ipv4_and_ipv6_echo_and_time_exceeded_replies() {
        let run_tag = 0x22u8;
        let seq = ((run_tag as u16) << 8) | 0x03;

        // IPv4 Echo Reply without outer IP header (Linux DGRAM layout)
        let mut v4_echo = [0u8; 16];
        v4_echo[0] = 0;
        v4_echo[6..8].copy_from_slice(&seq.to_be_bytes());
        let parsed = parse_icmpv4_reply(&v4_echo, run_tag).unwrap();
        assert_eq!(parsed.seq, seq);
        assert!(parsed.reached_dest);

        // IPv6 Time Exceeded (8 + 40 + 8 bytes)
        let orig6 = build_echo_request(true, 1, seq);
        let mut v6_te = vec![0u8; 48];
        v6_te[0] = 3; // Time Exceeded
        v6_te.extend_from_slice(&orig6[..8]);
        let parsed6 = parse_icmpv6_reply(&v6_te, run_tag).unwrap();
        assert_eq!(parsed6.seq, seq);
        assert!(!parsed6.reached_dest);
    }

    #[test]
    fn parses_numeric_traceroute_cli_lines() {
        let dest = IpAddr::V4(Ipv4Addr::new(1, 1, 1, 1));
        let (ttl, probes) = parse_traceroute_line(" 2  10.0.0.1  2.5 ms  3.1 ms  *", dest).unwrap();
        assert_eq!(ttl, 2);
        assert_eq!(probes.len(), 3);
        assert_eq!(probes[0].0, Some(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1))));
        assert!(!probes[0].2);
        assert!(probes[2].0.is_none());

        let (ttl3, probes3) = parse_traceroute_line(" 3  1.1.1.1  9.4 ms  10.2 ms", dest).unwrap();
        assert_eq!(ttl3, 3);
        assert!(probes3[0].2);
    }

    #[tokio::test]
    async fn loopback_traceroute_completes_in_single_hop() {
        let (tx, mut rx) = mpsc::channel(8);
        let (hops, reached, err) = run_traceroute(
            IpAddr::V4(Ipv4Addr::LOCALHOST),
            10,
            3,
            Duration::from_millis(500),
            tx,
        )
        .await;
        assert_eq!(hops, 1);
        assert!(reached);
        assert!(err.is_none());
        let ev = rx.recv().await.unwrap();
        assert!(matches!(
            ev,
            DiagEvent::HopProbe {
                ttl: 1,
                reached_dest: true,
                ..
            }
        ));
    }
}
