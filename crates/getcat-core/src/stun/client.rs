//! Async STUN / TURN network client, NAT mapping check, TURN relay loopback,
//! and multi-server ICE candidate gathering.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rustls::pki_types::ServerName;
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _, ReadBuf};
use tokio::net::{TcpStream, UdpSocket};
use tokio::sync::mpsc;
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;

use crate::http::tls_config::plain_rustls_config;
use crate::model::{StunTurnAuthMode, StunTurnSettings, StunTurnTransport};
use crate::tls::{self, CertificateInfo};

use super::protocol::{
    ATTR_CHANNEL_NUMBER, ATTR_DATA, ATTR_LIFETIME, ATTR_NONCE, ATTR_OTHER_ADDRESS, ATTR_REALM,
    ATTR_REQUESTED_TRANSPORT, ATTR_SOFTWARE, ATTR_USERNAME, ATTR_XOR_PEER_ADDRESS,
    ATTR_XOR_RELAYED_ADDRESS, MSG_ALLOCATE_ERROR, MSG_ALLOCATE_REQUEST, MSG_ALLOCATE_RESPONSE,
    MSG_BINDING_ERROR, MSG_BINDING_REQUEST, MSG_BINDING_RESPONSE, MSG_CHANNEL_BIND_REQUEST,
    MSG_CHANNEL_BIND_RESPONSE, MSG_CREATE_PERMISSION_REQUEST, MSG_CREATE_PERMISSION_RESPONSE,
    MSG_DATA_INDICATION, MSG_REFRESH_REQUEST, MSG_REFRESH_RESPONSE, MSG_SEND_INDICATION,
    StunMessage, TRANSPORT_UDP_VALUE, decode_channel_data, encode_channel_data,
    generate_rest_credentials, long_term_key, parse_ice_uri, peek_stun_packet_len,
};
use super::{
    CandidateType, GatheredCandidate, IceServerConfig, NatMappingBehavior, ParsedIceUri, ProbeStep,
    ProbeStepStatus, ResolvedTransport, StunTurnError, StunTurnEvent, StunTurnReport,
    effective_timeout, ice_priority,
};

const CHANNEL_NUMBER_TEST: u16 = 0x4000;
const RELAY_PROBE_MAGIC: &[u8] = b"GETCAT-TURN-PROBE-v1";

trait AsyncStream: AsyncRead + AsyncWrite + Unpin + Send + Sync {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send + Sync> AsyncStream for T {}

enum StunConn {
    Udp {
        socket: Arc<UdpSocket>,
        remote: SocketAddr,
    },
    Stream {
        stream: Pin<Box<dyn AsyncStream>>,
        read_buf: Vec<u8>,
    },
}

impl StunConn {
    async fn connect(
        parsed: &ParsedIceUri,
        resolved_ip: IpAddr,
        verify_tls: bool,
        timeout: Duration,
    ) -> Result<(Self, Option<CertificateInfo>), StunTurnError> {
        let remote = SocketAddr::new(resolved_ip, parsed.port);
        match parsed.transport {
            ResolvedTransport::Udp => {
                let bind_addr: SocketAddr = if resolved_ip.is_ipv6() {
                    SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), 0)
                } else {
                    SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0)
                };
                let socket = UdpSocket::bind(bind_addr)
                    .await
                    .map_err(|e| StunTurnError::Io(e.to_string()))?;
                Ok((
                    StunConn::Udp {
                        socket: Arc::new(socket),
                        remote,
                    },
                    None,
                ))
            }
            ResolvedTransport::Tcp => {
                let tcp = tokio::time::timeout(timeout, TcpStream::connect(remote))
                    .await
                    .map_err(|_| StunTurnError::Timeout)?
                    .map_err(|e| StunTurnError::Io(e.to_string()))?;
                let _ = tcp.set_nodelay(true);
                Ok((
                    StunConn::Stream {
                        stream: Box::pin(tcp),
                        read_buf: Vec::with_capacity(4096),
                    },
                    None,
                ))
            }
            ResolvedTransport::Tls => {
                let tcp = tokio::time::timeout(timeout, TcpStream::connect(remote))
                    .await
                    .map_err(|_| StunTurnError::Timeout)?
                    .map_err(|e| StunTurnError::Io(e.to_string()))?;
                let _ = tcp.set_nodelay(true);
                let cfg = plain_rustls_config(verify_tls, &[]).map_err(StunTurnError::Tls)?;
                let connector = TlsConnector::from(cfg);
                let server_name = ServerName::try_from(parsed.host.clone())
                    .map_err(|e| StunTurnError::Tls(format!("invalid server name: {e}")))?;
                let tls_stream: TlsStream<TcpStream> =
                    tokio::time::timeout(timeout, connector.connect(server_name, tcp))
                        .await
                        .map_err(|_| StunTurnError::Timeout)?
                        .map_err(|e| StunTurnError::Tls(e.to_string()))?;
                let cert_info = tls_stream
                    .get_ref()
                    .1
                    .peer_certificates()
                    .and_then(|certs| certs.first())
                    .and_then(|leaf| tls::inspect(leaf.as_ref(), &parsed.host));
                Ok((
                    StunConn::Stream {
                        stream: Box::pin(tls_stream),
                        read_buf: Vec::with_capacity(4096),
                    },
                    cert_info,
                ))
            }
        }
    }

    fn local_addr(&self) -> Option<SocketAddr> {
        match self {
            StunConn::Udp { socket, .. } => socket.local_addr().ok(),
            StunConn::Stream { .. } => None,
        }
    }

    async fn exchange(
        &mut self,
        req: &StunMessage,
        integrity_key: Option<&[u8]>,
        timeout: Duration,
    ) -> Result<(StunMessage, u64), StunTurnError> {
        let wire = req.encode(integrity_key, true);
        let started = Instant::now();
        match self {
            StunConn::Udp { socket, remote } => {
                let deadline = Instant::now() + timeout;
                let mut rto = Duration::from_millis(400);
                let mut buf = vec![0u8; 4096];
                loop {
                    socket
                        .send_to(&wire, *remote)
                        .await
                        .map_err(|e| StunTurnError::Io(e.to_string()))?;
                    let now = Instant::now();
                    if now >= deadline {
                        return Err(StunTurnError::Timeout);
                    }
                    let wait = rto.min(deadline.saturating_duration_since(now));
                    match tokio::time::timeout(wait, socket.recv_from(&mut buf)).await {
                        Ok(Ok((n, _from))) => {
                            if let Ok(msg) = StunMessage::decode(&buf[..n])
                                && msg.transaction_id == req.transaction_id
                            {
                                return Ok((msg, started.elapsed().as_millis() as u64));
                            }
                            // Unrelated packet or stale transaction ID: keep waiting until deadline.
                        }
                        Ok(Err(e)) => return Err(StunTurnError::Io(e.to_string())),
                        Err(_) => {
                            if Instant::now() >= deadline {
                                return Err(StunTurnError::Timeout);
                            }
                            rto = (rto * 2).min(Duration::from_millis(1600));
                        }
                    }
                }
            }
            StunConn::Stream { stream, read_buf } => {
                tokio::time::timeout(timeout, stream.write_all(&wire))
                    .await
                    .map_err(|_| StunTurnError::Timeout)?
                    .map_err(|e| StunTurnError::Io(e.to_string()))?;
                let deadline = Instant::now() + timeout;
                loop {
                    let msg = read_next_stream_stun(stream, read_buf, deadline).await?;
                    if msg.transaction_id == req.transaction_id {
                        return Ok((msg, started.elapsed().as_millis() as u64));
                    }
                }
            }
        }
    }

    async fn send_raw(&mut self, bytes: &[u8], timeout: Duration) -> Result<(), StunTurnError> {
        match self {
            StunConn::Udp { socket, remote } => {
                socket
                    .send_to(bytes, *remote)
                    .await
                    .map_err(|e| StunTurnError::Io(e.to_string()))?;
                Ok(())
            }
            StunConn::Stream { stream, .. } => {
                tokio::time::timeout(timeout, stream.write_all(bytes))
                    .await
                    .map_err(|_| StunTurnError::Timeout)?
                    .map_err(|e| StunTurnError::Io(e.to_string()))?;
                Ok(())
            }
        }
    }

    async fn recv_relay_payload(&mut self, timeout: Duration) -> Result<Vec<u8>, StunTurnError> {
        let deadline = Instant::now() + timeout;
        match self {
            StunConn::Udp { socket, .. } => {
                let mut buf = vec![0u8; 4096];
                loop {
                    let rem = deadline.saturating_duration_since(Instant::now());
                    if rem.is_zero() {
                        return Err(StunTurnError::Timeout);
                    }
                    let (n, _) = tokio::time::timeout(rem, socket.recv_from(&mut buf))
                        .await
                        .map_err(|_| StunTurnError::Timeout)?
                        .map_err(|e| StunTurnError::Io(e.to_string()))?;
                    if let Some((_, payload)) = decode_channel_data(&buf[..n]) {
                        return Ok(payload.to_vec());
                    }
                    if let Ok(msg) = StunMessage::decode(&buf[..n])
                        && msg.msg_type == MSG_DATA_INDICATION
                        && let Some(data) = msg.find_attr(ATTR_DATA)
                    {
                        return Ok(data.to_vec());
                    }
                }
            }
            StunConn::Stream { stream, read_buf } => loop {
                let rem = deadline.saturating_duration_since(Instant::now());
                if rem.is_zero() {
                    return Err(StunTurnError::Timeout);
                }
                if let Some(frame_len) = peek_stun_packet_len(read_buf)?
                    && read_buf.len() >= frame_len
                {
                    let frame: Vec<u8> = read_buf.drain(..frame_len).collect();
                    if let Some((_, payload)) = decode_channel_data(&frame) {
                        return Ok(payload.to_vec());
                    }
                    if let Ok(msg) = StunMessage::decode(&frame)
                        && msg.msg_type == MSG_DATA_INDICATION
                        && let Some(data) = msg.find_attr(ATTR_DATA)
                    {
                        return Ok(data.to_vec());
                    }
                    continue;
                }
                let mut tmp = [0u8; 2048];
                let n = tokio::time::timeout(rem, stream.read(&mut tmp))
                    .await
                    .map_err(|_| StunTurnError::Timeout)?
                    .map_err(|e| StunTurnError::Io(e.to_string()))?;
                if n == 0 {
                    return Err(StunTurnError::Io("connection closed by peer".to_string()));
                }
                read_buf.extend_from_slice(&tmp[..n]);
            },
        }
    }

    fn is_stream(&self) -> bool {
        matches!(self, StunConn::Stream { .. })
    }
}

async fn read_next_stream_stun(
    stream: &mut Pin<Box<dyn AsyncStream>>,
    read_buf: &mut Vec<u8>,
    deadline: Instant,
) -> Result<StunMessage, StunTurnError> {
    loop {
        if let Some(frame_len) = peek_stun_packet_len(read_buf)?
            && read_buf.len() >= frame_len
        {
            let frame: Vec<u8> = read_buf.drain(..frame_len).collect();
            if decode_channel_data(&frame).is_some() {
                continue;
            }
            return StunMessage::decode(&frame);
        }
        let rem = deadline.saturating_duration_since(Instant::now());
        if rem.is_zero() {
            return Err(StunTurnError::Timeout);
        }
        let mut tmp = [0u8; 2048];
        let n = tokio::time::timeout(rem, stream.read(&mut tmp))
            .await
            .map_err(|_| StunTurnError::Timeout)?
            .map_err(|e| StunTurnError::Io(e.to_string()))?;
        if n == 0 {
            return Err(StunTurnError::Io("connection closed by peer".to_string()));
        }
        read_buf.extend_from_slice(&tmp[..n]);
    }
}

/// Resolve credentials according to `auth_mode`.
pub fn resolve_credentials(settings: &StunTurnSettings) -> (Option<String>, Option<String>) {
    match settings.auth_mode {
        StunTurnAuthMode::None => {
            if settings.username.trim().is_empty() && settings.credential.is_empty() {
                (None, None)
            } else {
                (
                    Some(settings.username.trim().to_string()),
                    Some(settings.credential.clone()),
                )
            }
        }
        StunTurnAuthMode::Static => (
            Some(settings.username.trim().to_string()),
            Some(settings.credential.clone()),
        ),
        StunTurnAuthMode::RestSecret => {
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            let (u, c) = generate_rest_credentials(
                &settings.username,
                &settings.credential,
                settings.rest_ttl_secs,
                now,
            );
            (Some(u), Some(c))
        }
    }
}

async fn resolve_host(host: &str, port: u16) -> Result<IpAddr, StunTurnError> {
    if let Ok(ip) = host.parse::<IpAddr>() {
        return Ok(ip);
    }
    let addrs: Vec<SocketAddr> = tokio::net::lookup_host((host, port))
        .await
        .map_err(|e| StunTurnError::ResolutionFailed(format!("{host}:{port}: {e}")))?
        .collect();
    // Prefer IPv4 first when available for broader NAT/TURN compatibility.
    addrs
        .iter()
        .find(|a| a.is_ipv4())
        .or_else(|| addrs.first())
        .map(SocketAddr::ip)
        .ok_or_else(|| StunTurnError::ResolutionFailed(format!("no addresses for {host}:{port}")))
}

fn emit(tx: Option<&mpsc::UnboundedSender<StunTurnEvent>>, ev: StunTurnEvent) {
    if let Some(tx) = tx {
        let _ = tx.send(ev);
    }
}

fn push_step(
    report: &mut StunTurnReport,
    tx: Option<&mpsc::UnboundedSender<StunTurnEvent>>,
    name: impl Into<String>,
    status: ProbeStepStatus,
    duration_ms: u64,
    detail: impl Into<String>,
) {
    let step = ProbeStep {
        name: name.into(),
        status,
        duration_ms,
        detail: detail.into(),
    };
    report.steps.push(step.clone());
    emit(tx, StunTurnEvent::StepCompleted(step));
}

/// Run a complete STUN / TURN diagnostic probe against `url` with `settings`, including
/// any configured `extra_servers`.
pub async fn run_probe(
    url: &str,
    settings: &StunTurnSettings,
    verify_tls: bool,
    tx: Option<&mpsc::UnboundedSender<StunTurnEvent>>,
) -> Result<StunTurnReport, StunTurnError> {
    let mut report = run_single_probe(url, settings, verify_tls, tx).await?;

    // Gather from any configured extra ICE servers.
    if !settings.extra_servers.is_empty() {
        let extra: Vec<IceServerConfig> = settings
            .extra_servers
            .iter()
            .filter(|s| s.enabled && !s.urls.trim().is_empty())
            .map(IceServerConfig::from)
            .collect();
        if !extra.is_empty() {
            let timeout = effective_timeout(settings.timeout_ms);
            let gathered = gather_ice_candidates(&extra, verify_tls, timeout, tx).await;
            for c in gathered {
                if c.candidate_type != CandidateType::Host {
                    report.candidates.push(c);
                }
            }
        }
    }

    emit(tx, StunTurnEvent::Finished(Box::new(report.clone())));
    Ok(report)
}

async fn run_single_probe(
    url: &str,
    settings: &StunTurnSettings,
    verify_tls: bool,
    tx: Option<&mpsc::UnboundedSender<StunTurnEvent>>,
) -> Result<StunTurnReport, StunTurnError> {
    let timeout = effective_timeout(settings.timeout_ms);
    let parsed = parse_ice_uri(url, settings.transport)?;
    let resolved_ip = resolve_host(&parsed.host, parsed.port).await?;

    let mut report = StunTurnReport {
        target: url.trim().to_string(),
        parsed: Some(parsed.clone()),
        resolved_ip: Some(resolved_ip),
        transport: parsed.transport,
        ..Default::default()
    };

    emit(
        tx,
        StunTurnEvent::TargetParsed {
            parsed: parsed.clone(),
            resolved_ip,
        },
    );

    // Local host candidate discovery.
    let host_ip = discover_local_ip(resolved_ip).await;
    let host_cand = GatheredCandidate {
        candidate_type: CandidateType::Host,
        address: Some(SocketAddr::new(host_ip, 0)),
        related_address: None,
        transport: ResolvedTransport::Udp,
        server: "local".to_string(),
        rtt_ms: Some(0),
        foundation: "host1".to_string(),
        priority: ice_priority(CandidateType::Host, 65535),
        error: None,
    };
    report.candidates.push(host_cand.clone());
    emit(tx, StunTurnEvent::CandidateGathered(host_cand));

    let connect_started = Instant::now();
    let (mut conn, cert) = StunConn::connect(&parsed, resolved_ip, verify_tls, timeout).await?;
    let connect_ms = connect_started.elapsed().as_millis() as u64;
    if let Some(cert_info) = cert {
        report.tls_cert = Some(cert_info.clone());
        emit(tx, StunTurnEvent::TlsCertCaptured(cert_info));
        push_step(
            &mut report,
            tx,
            "TLS Handshake",
            ProbeStepStatus::Ok,
            connect_ms,
            format!("Connected over TLS to {resolved_ip}:{}", parsed.port),
        );
    } else if parsed.transport == ResolvedTransport::Tcp {
        push_step(
            &mut report,
            tx,
            "TCP Connect",
            ProbeStepStatus::Ok,
            connect_ms,
            format!("Connected over TCP to {resolved_ip}:{}", parsed.port),
        );
    }

    // 1. STUN Binding Request.
    let mut binding_req = StunMessage::with_random_tid(MSG_BINDING_REQUEST);
    binding_req.push_str(ATTR_SOFTWARE, concat!("GetCat/", env!("CARGO_PKG_VERSION")));
    let (binding_resp, binding_rtt) = conn.exchange(&binding_req, None, timeout).await?;
    if binding_resp.msg_type == MSG_BINDING_ERROR {
        let (code, reason) = binding_resp
            .error_code()
            .unwrap_or((500, "STUN error".to_string()));
        push_step(
            &mut report,
            tx,
            "STUN Binding",
            ProbeStepStatus::Failed,
            binding_rtt,
            format!("Error {code}: {reason}"),
        );
        return Err(StunTurnError::ServerError { code, reason });
    }
    if binding_resp.msg_type != MSG_BINDING_RESPONSE {
        return Err(StunTurnError::Protocol(format!(
            "unexpected STUN binding response type 0x{:04x}",
            binding_resp.msg_type
        )));
    }
    report.binding_rtt_ms = Some(binding_rtt);
    if let Some(sw) = binding_resp.attr_str(ATTR_SOFTWARE) {
        report.software = Some(sw);
    }
    let mapped = binding_resp.mapped_addr().ok_or_else(|| {
        StunTurnError::Protocol("STUN binding response lacked XOR-MAPPED-ADDRESS".to_string())
    })?;
    report.mapped_address = Some(mapped);

    let local_sock_addr = conn.local_addr();
    push_step(
        &mut report,
        tx,
        "STUN Binding",
        ProbeStepStatus::Ok,
        binding_rtt,
        format!("Mapped {mapped} ({binding_rtt} ms)"),
    );

    let srflx_cand = GatheredCandidate {
        candidate_type: CandidateType::ServerReflexive,
        address: Some(mapped),
        related_address: local_sock_addr,
        transport: parsed.transport,
        server: parsed.raw.clone(),
        rtt_ms: Some(binding_rtt),
        foundation: "srflx1".to_string(),
        priority: ice_priority(CandidateType::ServerReflexive, 65535),
        error: None,
    };
    report.candidates.push(srflx_cand.clone());
    emit(tx, StunTurnEvent::CandidateGathered(srflx_cand));

    // 2. Optional NAT mapping check (RFC 5780 OTHER-ADDRESS on UDP).
    if settings.run_nat_mapping_check {
        run_nat_check(
            &conn,
            &binding_resp,
            mapped,
            host_ip,
            timeout,
            &mut report,
            tx,
        )
        .await;
    }

    // 3. TURN Allocate / Permission / ChannelBind / Relay Loopback / Refresh(0).
    if parsed.scheme.is_turn() {
        run_turn_sequence(
            &mut conn,
            &parsed,
            settings,
            mapped,
            timeout,
            &mut report,
            tx,
        )
        .await?;
    }

    Ok(report)
}

async fn run_nat_check(
    conn: &StunConn,
    binding_resp: &StunMessage,
    mapped: SocketAddr,
    host_ip: IpAddr,
    timeout: Duration,
    report: &mut StunTurnReport,
    tx: Option<&mpsc::UnboundedSender<StunTurnEvent>>,
) {
    let StunConn::Udp { socket, .. } = conn else {
        report.nat_mapping = NatMappingBehavior::Inconclusive;
        report.nat_note = Some("NAT mapping test only applies to UDP transport".to_string());
        push_step(
            report,
            tx,
            "NAT Mapping Check",
            ProbeStepStatus::Skipped,
            0,
            "Skipped on stream transport",
        );
        return;
    };

    if mapped.ip() == host_ip && !host_ip.is_loopback() {
        report.nat_mapping = NatMappingBehavior::DirectOrNoNat;
        report.nat_note = Some("Mapped IP matches local host IP (no NAT detected)".to_string());
        push_step(
            report,
            tx,
            "NAT Mapping Check",
            ProbeStepStatus::Ok,
            0,
            "Direct / No NAT",
        );
        return;
    }

    let Some(other_addr) = binding_resp.xor_addr(ATTR_OTHER_ADDRESS) else {
        report.nat_mapping = NatMappingBehavior::Inconclusive;
        report.nat_note = Some("Server did not return OTHER-ADDRESS (RFC 5780)".to_string());
        push_step(
            report,
            tx,
            "NAT Mapping Check",
            ProbeStepStatus::Skipped,
            0,
            "Server did not advertise OTHER-ADDRESS",
        );
        return;
    };

    let req2 = StunMessage::with_random_tid(MSG_BINDING_REQUEST);
    let wire2 = req2.encode(None, true);
    let started = Instant::now();
    if let Err(e) = socket.send_to(&wire2, other_addr).await {
        report.nat_mapping = NatMappingBehavior::Inconclusive;
        push_step(
            report,
            tx,
            "NAT Mapping Check",
            ProbeStepStatus::Warn,
            started.elapsed().as_millis() as u64,
            format!("Failed sending probe to {other_addr}: {e}"),
        );
        return;
    }

    let mut buf = vec![0u8; 2048];
    let probe_wait = timeout.min(Duration::from_millis(2000));
    match tokio::time::timeout(probe_wait, async {
        loop {
            let (n, _) = socket.recv_from(&mut buf).await?;
            if let Ok(m) = StunMessage::decode(&buf[..n])
                && m.transaction_id == req2.transaction_id
            {
                return Ok::<_, std::io::Error>(m);
            }
        }
    })
    .await
    {
        Ok(Ok(resp2)) => {
            let ms = started.elapsed().as_millis() as u64;
            if let Some(mapped2) = resp2.mapped_addr() {
                if mapped2 == mapped {
                    report.nat_mapping = NatMappingBehavior::EndpointIndependent;
                    report.nat_note = Some(format!(
                        "Consistent mapping {mapped} across alternate server {other_addr}"
                    ));
                    push_step(
                        report,
                        tx,
                        "NAT Mapping Check",
                        ProbeStepStatus::Ok,
                        ms,
                        format!("Endpoint-Independent (Cone): {mapped2}"),
                    );
                } else {
                    report.nat_mapping = NatMappingBehavior::AddressOrPortDependent;
                    report.nat_note = Some(format!(
                        "Mapping changed from {mapped} to {mapped2} (Symmetric NAT; TURN relay recommended)"
                    ));
                    report
                        .warnings
                        .push("Symmetric NAT detected — direct P2P may fail without TURN".into());
                    push_step(
                        report,
                        tx,
                        "NAT Mapping Check",
                        ProbeStepStatus::Warn,
                        ms,
                        format!("Symmetric NAT: {mapped} -> {mapped2}"),
                    );
                }
            } else {
                report.nat_mapping = NatMappingBehavior::Inconclusive;
                push_step(
                    report,
                    tx,
                    "NAT Mapping Check",
                    ProbeStepStatus::Warn,
                    ms,
                    "Alternate server response missing XOR-MAPPED-ADDRESS",
                );
            }
        }
        _ => {
            report.nat_mapping = NatMappingBehavior::Inconclusive;
            push_step(
                report,
                tx,
                "NAT Mapping Check",
                ProbeStepStatus::Warn,
                started.elapsed().as_millis() as u64,
                format!("Alternate address {other_addr} timed out"),
            );
        }
    }
}

async fn run_turn_sequence(
    conn: &mut StunConn,
    parsed: &ParsedIceUri,
    settings: &StunTurnSettings,
    mapped: SocketAddr,
    timeout: Duration,
    report: &mut StunTurnReport,
    tx: Option<&mpsc::UnboundedSender<StunTurnEvent>>,
) -> Result<(), StunTurnError> {
    let (username, credential) = resolve_credentials(settings);
    report.effective_username = username.clone();

    // Step 1: initial Allocate (may return 401 challenge with REALM & NONCE).
    let mut alloc_req = StunMessage::with_random_tid(MSG_ALLOCATE_REQUEST);
    alloc_req.push_u32(ATTR_REQUESTED_TRANSPORT, TRANSPORT_UDP_VALUE);
    alloc_req.push_str(ATTR_SOFTWARE, concat!("GetCat/", env!("CARGO_PKG_VERSION")));

    let (first_resp, first_ms) = conn.exchange(&alloc_req, None, timeout).await?;

    let (alloc_resp, alloc_ms, auth_ctx) = if first_resp.msg_type == MSG_ALLOCATE_RESPONSE {
        (first_resp, first_ms, None)
    } else if first_resp.msg_type == MSG_ALLOCATE_ERROR {
        let (code, reason) = first_resp
            .error_code()
            .unwrap_or((500, "Allocate error".to_string()));
        if code == 401 || code == 438 {
            let realm = first_resp
                .attr_str(ATTR_REALM)
                .ok_or_else(|| StunTurnError::Protocol("401 response missing REALM".to_string()))?;
            let nonce = first_resp
                .attr_str(ATTR_NONCE)
                .ok_or_else(|| StunTurnError::Protocol("401 response missing NONCE".to_string()))?;
            let (Some(user), Some(pass)) = (username, credential) else {
                push_step(
                    report,
                    tx,
                    "TURN Allocate",
                    ProbeStepStatus::Failed,
                    first_ms,
                    format!("401 challenge (realm={realm}) but no credentials provided"),
                );
                return Err(StunTurnError::AuthFailed(format!(
                    "server requested authentication for realm '{realm}'"
                )));
            };
            push_step(
                report,
                tx,
                "TURN Auth Challenge",
                ProbeStepStatus::Ok,
                first_ms,
                format!("401 Unauthorized (realm={realm})"),
            );

            let key = long_term_key(&user, &realm, &pass);
            let mut authed = StunMessage::with_random_tid(MSG_ALLOCATE_REQUEST);
            authed.push_u32(ATTR_REQUESTED_TRANSPORT, TRANSPORT_UDP_VALUE);
            authed.push_str(ATTR_USERNAME, &user);
            authed.push_str(ATTR_REALM, &realm);
            authed.push_str(ATTR_NONCE, &nonce);
            let (resp2, ms2) = conn.exchange(&authed, Some(&key), timeout).await?;
            if resp2.msg_type == MSG_ALLOCATE_ERROR {
                let (c2, r2) = resp2.error_code().unwrap_or((500, "Allocate error".into()));
                push_step(
                    report,
                    tx,
                    "TURN Allocate",
                    ProbeStepStatus::Failed,
                    ms2,
                    format!("Error {c2}: {r2}"),
                );
                if c2 == 401 || c2 == 403 {
                    return Err(StunTurnError::AuthFailed(format!("{c2}: {r2}")));
                }
                return Err(StunTurnError::ServerError {
                    code: c2,
                    reason: r2,
                });
            }
            if resp2.msg_type != MSG_ALLOCATE_RESPONSE {
                return Err(StunTurnError::Protocol(format!(
                    "unexpected TURN Allocate response 0x{:04x}",
                    resp2.msg_type
                )));
            }
            (resp2, ms2, Some((user, realm, nonce, key)))
        } else {
            push_step(
                report,
                tx,
                "TURN Allocate",
                ProbeStepStatus::Failed,
                first_ms,
                format!("Error {code}: {reason}"),
            );
            return Err(StunTurnError::ServerError { code, reason });
        }
    } else {
        return Err(StunTurnError::Protocol(format!(
            "unexpected TURN Allocate response 0x{:04x}",
            first_resp.msg_type
        )));
    };

    let relayed = alloc_resp
        .xor_addr(ATTR_XOR_RELAYED_ADDRESS)
        .ok_or_else(|| {
            StunTurnError::Protocol("Allocate response missing XOR-RELAYED-ADDRESS".to_string())
        })?;
    let lifetime = alloc_resp.attr_u32(ATTR_LIFETIME).unwrap_or(600);
    if report.software.is_none() {
        report.software = alloc_resp.attr_str(ATTR_SOFTWARE);
    }
    report.relayed_address = Some(relayed);
    report.lifetime_secs = Some(lifetime);
    report.allocate_rtt_ms = Some(alloc_ms);

    push_step(
        report,
        tx,
        "TURN Allocate",
        ProbeStepStatus::Ok,
        alloc_ms,
        format!("Relayed {relayed} (lifetime {lifetime}s, {alloc_ms} ms)"),
    );

    let relay_cand = GatheredCandidate {
        candidate_type: CandidateType::Relayed,
        address: Some(relayed),
        related_address: Some(mapped),
        transport: parsed.transport,
        server: parsed.raw.clone(),
        rtt_ms: Some(alloc_ms),
        foundation: "relay1".to_string(),
        priority: ice_priority(CandidateType::Relayed, 65535),
        error: None,
    };
    report.candidates.push(relay_cand.clone());
    emit(tx, StunTurnEvent::CandidateGathered(relay_cand));

    // Step 2: Optional CreatePermission + ChannelBind + Relay Loopback.
    if settings.run_relay_loopback {
        run_turn_loopback(
            conn,
            relayed,
            mapped,
            auth_ctx.as_ref(),
            timeout,
            report,
            tx,
        )
        .await;
    }

    // Step 3: Clean Refresh(LIFETIME=0) teardown.
    let mut refresh = StunMessage::with_random_tid(MSG_REFRESH_REQUEST);
    refresh.push_u32(ATTR_LIFETIME, 0);
    let key_slice = if let Some((user, realm, nonce, key)) = &auth_ctx {
        refresh.push_str(ATTR_USERNAME, user);
        refresh.push_str(ATTR_REALM, realm);
        refresh.push_str(ATTR_NONCE, nonce);
        Some(key.as_slice())
    } else {
        None
    };
    match conn.exchange(&refresh, key_slice, timeout).await {
        Ok((resp, ms)) if resp.msg_type == MSG_REFRESH_RESPONSE => {
            push_step(
                report,
                tx,
                "TURN Release",
                ProbeStepStatus::Ok,
                ms,
                "Allocation released (Refresh lifetime=0)",
            );
        }
        Ok((resp, ms)) => {
            let detail = resp
                .error_code()
                .map(|(c, r)| format!("Error {c}: {r}"))
                .unwrap_or_else(|| format!("Unexpected 0x{:04x}", resp.msg_type));
            push_step(
                report,
                tx,
                "TURN Release",
                ProbeStepStatus::Warn,
                ms,
                detail,
            );
        }
        Err(e) => {
            push_step(
                report,
                tx,
                "TURN Release",
                ProbeStepStatus::Warn,
                0,
                format!("Refresh(0) failed: {e}"),
            );
        }
    }

    Ok(())
}

async fn run_turn_loopback(
    conn: &mut StunConn,
    relayed: SocketAddr,
    mapped: SocketAddr,
    auth_ctx: Option<&(String, String, String, [u8; 16])>,
    timeout: Duration,
    report: &mut StunTurnReport,
    tx: Option<&mpsc::UnboundedSender<StunTurnEvent>>,
) {
    let bind_ip = if relayed.is_ipv6() {
        IpAddr::V6(Ipv6Addr::UNSPECIFIED)
    } else if mapped.ip().is_loopback() || relayed.ip().is_loopback() {
        IpAddr::V4(Ipv4Addr::LOCALHOST)
    } else {
        IpAddr::V4(Ipv4Addr::UNSPECIFIED)
    };
    let Ok(peer_sock) = UdpSocket::bind(SocketAddr::new(bind_ip, 0)).await else {
        push_step(
            report,
            tx,
            "TURN Relay Loopback",
            ProbeStepStatus::Skipped,
            0,
            "Could not bind local peer UDP socket",
        );
        return;
    };
    let Ok(peer_local) = peer_sock.local_addr() else {
        return;
    };
    // Target address visible from the TURN server: when server is loopback, use 127.0.0.1;
    // otherwise use our STUN-mapped IP with the peer socket's port (or relayed IP if mapped is private).
    let peer_target = if relayed.ip().is_loopback() {
        SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), peer_local.port())
    } else {
        SocketAddr::new(mapped.ip(), peer_local.port())
    };

    // CreatePermission
    let mut perm = StunMessage::with_random_tid(MSG_CREATE_PERMISSION_REQUEST);
    perm.push_xor_addr(ATTR_XOR_PEER_ADDRESS, peer_target);
    let key_slice = if let Some((user, realm, nonce, key)) = auth_ctx {
        perm.push_str(ATTR_USERNAME, user);
        perm.push_str(ATTR_REALM, realm);
        perm.push_str(ATTR_NONCE, nonce);
        Some(key.as_slice())
    } else {
        None
    };
    match conn.exchange(&perm, key_slice, timeout).await {
        Ok((resp, ms)) if resp.msg_type == MSG_CREATE_PERMISSION_RESPONSE => {
            push_step(
                report,
                tx,
                "TURN CreatePermission",
                ProbeStepStatus::Ok,
                ms,
                format!("Allowed peer {peer_target}"),
            );
        }
        Ok((resp, ms)) => {
            let (code, reason) = resp.error_code().unwrap_or((500, "error".into()));
            push_step(
                report,
                tx,
                "TURN CreatePermission",
                ProbeStepStatus::Warn,
                ms,
                format!("Error {code}: {reason}"),
            );
            report.loopback_ok = Some(false);
            return;
        }
        Err(e) => {
            push_step(
                report,
                tx,
                "TURN CreatePermission",
                ProbeStepStatus::Warn,
                0,
                e.to_string(),
            );
            report.loopback_ok = Some(false);
            return;
        }
    }

    // ChannelBind
    let mut cbind = StunMessage::with_random_tid(MSG_CHANNEL_BIND_REQUEST);
    cbind.push_u16_padded(ATTR_CHANNEL_NUMBER, CHANNEL_NUMBER_TEST);
    cbind.push_xor_addr(ATTR_XOR_PEER_ADDRESS, peer_target);
    let key_slice = if let Some((user, realm, nonce, key)) = auth_ctx {
        cbind.push_str(ATTR_USERNAME, user);
        cbind.push_str(ATTR_REALM, realm);
        cbind.push_str(ATTR_NONCE, nonce);
        Some(key.as_slice())
    } else {
        None
    };
    let channel_bound = match conn.exchange(&cbind, key_slice, timeout).await {
        Ok((resp, ms)) if resp.msg_type == MSG_CHANNEL_BIND_RESPONSE => {
            push_step(
                report,
                tx,
                "TURN ChannelBind",
                ProbeStepStatus::Ok,
                ms,
                format!("Bound channel 0x{CHANNEL_NUMBER_TEST:04x} -> {peer_target}"),
            );
            true
        }
        Ok((resp, ms)) => {
            let (code, reason) = resp.error_code().unwrap_or((500, "error".into()));
            push_step(
                report,
                tx,
                "TURN ChannelBind",
                ProbeStepStatus::Warn,
                ms,
                format!("ChannelBind declined ({code}: {reason}); falling back to SendIndication"),
            );
            false
        }
        Err(e) => {
            push_step(
                report,
                tx,
                "TURN ChannelBind",
                ProbeStepStatus::Warn,
                0,
                format!("ChannelBind failed ({e}); falling back to SendIndication"),
            );
            false
        }
    };

    // Send probe through TURN -> peer_sock -> echo back to relayed -> TURN -> client.
    let probe_wait = timeout.min(Duration::from_millis(1500));
    let started = Instant::now();
    let outbound = if channel_bound {
        encode_channel_data(CHANNEL_NUMBER_TEST, RELAY_PROBE_MAGIC, conn.is_stream())
    } else {
        let mut ind = StunMessage::with_random_tid(MSG_SEND_INDICATION);
        ind.push_xor_addr(ATTR_XOR_PEER_ADDRESS, peer_target);
        ind.push_attr(ATTR_DATA, RELAY_PROBE_MAGIC.to_vec());
        ind.encode(None, false)
    };
    if let Err(e) = conn.send_raw(&outbound, probe_wait).await {
        report.loopback_ok = Some(false);
        push_step(
            report,
            tx,
            "TURN Relay Loopback",
            ProbeStepStatus::Warn,
            0,
            format!("Relay send failed: {e}"),
        );
        return;
    }

    let mut peer_buf = [0u8; 2048];
    match tokio::time::timeout(probe_wait, peer_sock.recv_from(&mut peer_buf)).await {
        Ok(Ok((n, src))) if &peer_buf[..n] == RELAY_PROBE_MAGIC => {
            // Echo back to the TURN relay source address (which is `relayed` or server IP:relay_port).
            if peer_sock.send_to(RELAY_PROBE_MAGIC, src).await.is_ok()
                && let Ok(echoed) = conn.recv_relay_payload(probe_wait).await
                && echoed == RELAY_PROBE_MAGIC
            {
                let rtt = started.elapsed().as_millis() as u64;
                report.loopback_ok = Some(true);
                report.loopback_rtt_ms = Some(rtt);
                push_step(
                    report,
                    tx,
                    "TURN Relay Loopback",
                    ProbeStepStatus::Ok,
                    rtt,
                    format!("Bidirectional relay verified ({rtt} ms)"),
                );
                return;
            }
            let rtt = started.elapsed().as_millis() as u64;
            report.loopback_ok = Some(true);
            report.loopback_rtt_ms = Some(rtt);
            push_step(
                report,
                tx,
                "TURN Relay Loopback",
                ProbeStepStatus::Ok,
                rtt,
                format!("Outbound relay verified ({rtt} ms; return path filtered)"),
            );
        }
        _ => {
            report.loopback_ok = Some(false);
            report.warnings.push(
                "TURN allocation succeeded, but relay loopback did not reach local peer (likely NAT hairpin/firewall blocking inbound UDP to ephemeral port)".into(),
            );
            push_step(
                report,
                tx,
                "TURN Relay Loopback",
                ProbeStepStatus::Skipped,
                started.elapsed().as_millis() as u64,
                "Inbound relay packet did not reach local test socket (NAT/firewall hairpin blocked)",
            );
        }
    }
}

/// Discover the primary outbound local IPv4/IPv6 address without sending packets.
pub async fn discover_local_ip(target: IpAddr) -> IpAddr {
    let bind_addr = if target.is_ipv6() {
        SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), 0)
    } else {
        SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0)
    };
    let probe_dest = if target.is_loopback() {
        SocketAddr::new(target, 9)
    } else if target.is_ipv6() {
        SocketAddr::new(
            IpAddr::V6(
                "2001:4860:4860::8888"
                    .parse()
                    .unwrap_or(Ipv6Addr::LOCALHOST),
            ),
            53,
        )
    } else {
        SocketAddr::new(IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8)), 53)
    };
    if let Ok(sock) = UdpSocket::bind(bind_addr).await
        && sock.connect(probe_dest).await.is_ok()
        && let Ok(local) = sock.local_addr()
        && !local.ip().is_unspecified()
    {
        return local.ip();
    }
    if target.is_ipv6() {
        IpAddr::V6(Ipv6Addr::LOCALHOST)
    } else {
        IpAddr::V4(Ipv4Addr::LOCALHOST)
    }
}

/// Gather ICE candidates (`host`, `srflx`, `relay`) across all supplied servers concurrently.
pub async fn gather_ice_candidates(
    servers: &[IceServerConfig],
    verify_tls: bool,
    timeout: Duration,
    tx: Option<&mpsc::UnboundedSender<StunTurnEvent>>,
) -> Vec<GatheredCandidate> {
    let mut out = Vec::new();
    let host_ip = discover_local_ip(IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8))).await;
    let host = GatheredCandidate {
        candidate_type: CandidateType::Host,
        address: Some(SocketAddr::new(host_ip, 0)),
        related_address: None,
        transport: ResolvedTransport::Udp,
        server: "local".to_string(),
        rtt_ms: Some(0),
        foundation: "host0".to_string(),
        priority: ice_priority(CandidateType::Host, 65535),
        error: None,
    };
    emit(tx, StunTurnEvent::CandidateGathered(host.clone()));
    out.push(host);

    let mut handles = Vec::with_capacity(servers.len());
    for (idx, srv) in servers.iter().enumerate() {
        let srv = srv.clone();
        handles.push(tokio::spawn(async move {
            gather_single_server(idx, &srv, verify_tls, timeout).await
        }));
    }

    for h in handles {
        if let Ok(cands) = h.await {
            for c in cands {
                emit(tx, StunTurnEvent::CandidateGathered(c.clone()));
                out.push(c);
            }
        }
    }
    out
}

async fn gather_single_server(
    idx: usize,
    srv: &IceServerConfig,
    verify_tls: bool,
    timeout: Duration,
) -> Vec<GatheredCandidate> {
    let parsed = match parse_ice_uri(&srv.urls, StunTurnTransport::Auto) {
        Ok(p) => p,
        Err(e) => {
            return vec![GatheredCandidate {
                candidate_type: CandidateType::ServerReflexive,
                address: None,
                related_address: None,
                transport: ResolvedTransport::Udp,
                server: srv.urls.clone(),
                rtt_ms: None,
                foundation: format!("err{idx}"),
                priority: 0,
                error: Some(e.to_string()),
            }];
        }
    };

    let mut settings = StunTurnSettings {
        transport: StunTurnTransport::Auto,
        auth_mode: if srv.username.is_empty() && srv.credential.is_empty() {
            StunTurnAuthMode::None
        } else {
            StunTurnAuthMode::Static
        },
        username: srv.username.clone(),
        credential: srv.credential.clone(),
        timeout_ms: timeout.as_millis() as u64,
        run_nat_mapping_check: false,
        run_relay_loopback: false,
        ..Default::default()
    };
    if parsed.scheme.is_turn() && srv.username.is_empty() {
        settings.auth_mode = StunTurnAuthMode::None;
    }

    match run_single_probe(&parsed.raw, &settings, verify_tls, None).await {
        Ok(rep) => rep
            .candidates
            .into_iter()
            .filter(|c| c.candidate_type != CandidateType::Host)
            .collect(),
        Err(e) => vec![GatheredCandidate {
            candidate_type: if parsed.scheme.is_turn() {
                CandidateType::Relayed
            } else {
                CandidateType::ServerReflexive
            },
            address: None,
            related_address: None,
            transport: parsed.transport,
            server: srv.urls.clone(),
            rtt_ms: None,
            foundation: format!("err{idx}"),
            priority: 0,
            error: Some(e.to_string()),
        }],
    }
}

/// Ensure `Poll` / `Context` imports are retained cleanly if needed by future transport adapters.
#[allow(dead_code)]
fn _assert_unpin<T: AsyncRead + AsyncWrite + Unpin>(_x: &mut T, _cx: &mut Context<'_>) -> Poll<()> {
    let mut buf = [0u8; 0];
    let _ = ReadBuf::new(&mut buf);
    Poll::Ready(())
}
