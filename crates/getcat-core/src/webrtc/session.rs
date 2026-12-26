//! Tokio async driver around `str0m::Rtc` enforcing the single-mutation drain invariant.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::panic::AssertUnwindSafe;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use futures::FutureExt as _;
use str0m::change::{SdpAnswer, SdpOffer, SdpPendingOffer};
use str0m::channel::ChannelId;
use str0m::crypto::CryptoProvider;
use str0m::format::Codec;
use str0m::media::{Direction, Frequency, MediaKind, MediaTime, Mid};
use str0m::net::{Protocol, Receive};
use str0m::{Candidate, Event, Input, Output, Rtc};
use tokio::net::UdpSocket;
use tokio::sync::{mpsc, watch};

use crate::http::tls_config;
use crate::model::{KeyValue, WebRtcManualRole, WebRtcMode, WebRtcSettings};
use crate::stun::{CandidateType, GatheredCandidate, IceServerConfig, gather_ice_candidates};

use super::sdp::{SdpSummary, parse_sdp_summary};
use super::whip::{delete_resource, exchange_sdp};
use super::{TrackStats, WebRtcCheckReport, WebRtcError, WebRtcStatsSnapshot};

const OPUS_SILENCE_FRAME: [u8; 3] = [0xF8, 0xFF, 0xFE];
// Minimal 1x1 VP8 keyframe bitstream accepted by RTP packetizers.
const VP8_SILENCE_KEYFRAME: [u8; 24] = [
    0x30, 0x00, 0x00, 0x9d, 0x01, 0x2a, 0x01, 0x00, 0x01, 0x00, 0x02, 0x00, 0x34, 0x25, 0xa4, 0x00,
    0x03, 0x70, 0x00, 0xfe, 0xfc, 0xf4, 0x00, 0x00,
];

fn shared_crypto_provider() -> Arc<CryptoProvider> {
    static PROVIDER: OnceLock<Arc<CryptoProvider>> = OnceLock::new();
    PROVIDER
        .get_or_init(|| Arc::new(str0m::crypto::from_feature_flags()))
        .clone()
}

/// Runtime configuration to start a WebRTC session.
#[derive(Debug, Clone)]
pub struct WebRtcSessionConfig {
    pub url: String,
    pub settings: WebRtcSettings,
    pub headers: Vec<KeyValue>,
    pub verify_tls: bool,
    pub timeout: Duration,
}

/// Commands sent from the UI/caller into a running WebRTC session.
#[derive(Debug, Clone)]
pub enum WebRtcCommand {
    ApplyRemoteSdp(String),
    AddRemoteCandidate(String),
    SendData {
        channel_id: u64,
        payload: Vec<u8>,
        is_binary: bool,
    },
    CreateDataChannel {
        label: String,
    },
    Disconnect,
}

/// Events emitted by a WebRTC session to the UI/caller.
#[derive(Debug, Clone)]
pub enum WebRtcEvent {
    GatheringCandidates,
    CandidateGathered(GatheredCandidate),
    LocalSdpReady {
        kind: String,
        sdp: String,
        summary: SdpSummary,
    },
    RemoteSdpApplied {
        kind: String,
        summary: SdpSummary,
    },
    ResourceCreated {
        resource_url: String,
        etag: Option<String>,
    },
    IceStateChanged(String),
    Connected {
        dtls_fingerprint: String,
    },
    MediaAdded {
        mid: String,
        kind: String,
        direction: String,
    },
    ChannelOpen {
        channel_id: u64,
        label: String,
    },
    ChannelData {
        channel_id: u64,
        label: String,
        binary: bool,
        payload: Vec<u8>,
    },
    ChannelClosed {
        channel_id: u64,
    },
    StatsUpdated(WebRtcStatsSnapshot),
    Log {
        level: String,
        message: String,
    },
    Error(String),
    Disconnected {
        reason: Option<String>,
    },
}

/// Capacity of the bounded WebRTC command channel.
const WEBRTC_CMD_CHANNEL_CAPACITY: usize = 128;
/// Capacity of the bounded WebRTC event channel emitted to UI/CLI consumers.
const WEBRTC_EVENT_CHANNEL_CAPACITY: usize = 256;

/// Control handle for an active WebRTC session.
#[derive(Clone)]
pub struct WebRtcSessionHandle {
    cmd_tx: mpsc::Sender<WebRtcCommand>,
    stop: watch::Sender<()>,
}

impl WebRtcSessionHandle {
    pub fn apply_remote_sdp(&self, sdp: String) -> bool {
        self.cmd_tx
            .try_send(WebRtcCommand::ApplyRemoteSdp(sdp))
            .is_ok()
    }

    pub fn add_remote_candidate(&self, candidate: String) -> bool {
        self.cmd_tx
            .try_send(WebRtcCommand::AddRemoteCandidate(candidate))
            .is_ok()
    }

    pub fn send_data(&self, channel_id: u64, payload: Vec<u8>, is_binary: bool) -> bool {
        self.cmd_tx
            .try_send(WebRtcCommand::SendData {
                channel_id,
                payload,
                is_binary,
            })
            .is_ok()
    }

    pub fn create_data_channel(&self, label: String) -> bool {
        self.cmd_tx
            .try_send(WebRtcCommand::CreateDataChannel { label })
            .is_ok()
    }

    pub fn disconnect(&self) {
        // Shutdown must bypass both a full command queue and a blocked event send.
        self.stop.send_replace(());
    }
}

/// Start an interactive WebRTC session in the background, returning a control handle and event stream.
pub fn connect(
    config: WebRtcSessionConfig,
) -> (
    WebRtcSessionHandle,
    mpsc::Receiver<WebRtcEvent>,
    tokio::task::JoinHandle<()>,
) {
    let (cmd_tx, cmd_rx) = mpsc::channel(WEBRTC_CMD_CHANNEL_CAPACITY);
    let (ev_tx, ev_rx) = mpsc::channel(WEBRTC_EVENT_CHANNEL_CAPACITY);
    let (stop, mut stop_rx) = watch::channel(());
    let handle = WebRtcSessionHandle { cmd_tx, stop };

    let task = tokio::spawn(async move {
        // The driver can block on a full event queue. Keep shutdown independent
        // and reserve space for the final error and disconnect notifications.
        let Ok(mut terminal) = ev_tx.reserve_many(2).await else {
            return;
        };
        let mut resource = None;
        let outcome = tokio::select! {
            biased;
            _ = stop_rx.changed() => Ok(Ok(Some("Disconnected by user".to_string()))),
            _ = ev_tx.closed() => Ok(Ok(None)),
            result = AssertUnwindSafe(run_session(&config, cmd_rx, ev_tx.clone(), &mut resource)).catch_unwind() => result,
        };
        if let Some((client, url)) = resource {
            delete_resource(
                &client,
                &url,
                &config.settings.bearer_token,
                &config.headers,
            )
            .await;
        }
        let result = outcome.unwrap_or_else(|payload| {
            let msg = payload
                .downcast_ref::<&str>()
                .copied()
                .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
                .unwrap_or("unknown panic");
            Err(WebRtcError::Panicked(msg.to_string()))
        });
        let reason = match result {
            Ok(reason) => reason,
            Err(e) => {
                if let Some(permit) = terminal.next() {
                    permit.send(WebRtcEvent::Error(e.to_string()));
                }
                Some(e.to_string())
            }
        };
        if let Some(permit) = terminal.next() {
            permit.send(WebRtcEvent::Disconnected { reason });
        }
    });

    (handle, ev_rx, task)
}

/// Run a headless one-shot WHIP or WHEP connectivity check for CLI / CI usage.
pub async fn whip_health_check(config: WebRtcSessionConfig) -> WebRtcCheckReport {
    let url = config.url.clone();
    let mode = config.settings.mode;
    let started = Instant::now();
    let timeout = config
        .timeout
        .clamp(Duration::from_secs(1), Duration::from_secs(60));
    let (handle, mut ev_rx, mut task) = connect(config.clone());

    let mut report = WebRtcCheckReport {
        url,
        mode,
        ok: false,
        resource_url: None,
        handshake_ms: 0,
        data_channel_open: false,
        local_dtls_fingerprint: None,
        stats: WebRtcStatsSnapshot::default(),
        sdp_summary: None,
        error: None,
    };

    let deadline = tokio::time::sleep(timeout);
    tokio::pin!(deadline);
    let mut connected_at: Option<Instant> = None;

    loop {
        tokio::select! {
            _ = &mut deadline => {
                if report.error.is_none() {
                    report.error = Some(WebRtcError::Timeout.to_string());
                }
                break;
            }
            ev = ev_rx.recv() => {
                let Some(ev) = ev else { break };
                match ev {
                    WebRtcEvent::LocalSdpReady { sdp, .. } => {
                        report.sdp_summary = Some(parse_sdp_summary(&sdp));
                    }
                    WebRtcEvent::ResourceCreated { resource_url, .. } => {
                        report.resource_url = Some(resource_url);
                    }
                    WebRtcEvent::Connected { dtls_fingerprint } => {
                        report.ok = true;
                        report.handshake_ms = started.elapsed().as_millis() as u64;
                        report.local_dtls_fingerprint = Some(dtls_fingerprint);
                        connected_at = Some(Instant::now());
                        if !config.settings.enable_data_channel {
                            break;
                        }
                    }
                    WebRtcEvent::ChannelOpen { .. } => {
                        report.data_channel_open = true;
                        if report.ok {
                            break;
                        }
                    }
                    WebRtcEvent::StatsUpdated(s) => {
                        report.stats = s;
                    }
                    WebRtcEvent::Error(e) => {
                        report.error = Some(e);
                        break;
                    }
                    WebRtcEvent::Disconnected { .. } => {
                        break;
                    }
                    _ => {}
                }
            }
        }
        if let Some(at) = connected_at
            && at.elapsed() >= Duration::from_millis(800)
        {
            break;
        }
    }

    drop(ev_rx);
    handle.disconnect();
    if tokio::time::timeout(Duration::from_secs(2), &mut task)
        .await
        .is_err()
    {
        task.abort();
        let _ = task.await;
    }
    report
}

struct SessionState {
    connected: bool,
    closed: bool,
    next_channel_handle: u64,
    id_to_handle: HashMap<ChannelId, u64>,
    handle_to_id: HashMap<u64, ChannelId>,
    channel_labels: HashMap<u64, String>,
    audio_mid: Option<Mid>,
    video_mid: Option<Mid>,
    stats: WebRtcStatsSnapshot,
    track_stats: HashMap<(String, String), TrackStats>,
}

impl SessionState {
    fn new() -> Self {
        Self {
            connected: false,
            closed: false,
            next_channel_handle: 1,
            id_to_handle: HashMap::new(),
            handle_to_id: HashMap::new(),
            channel_labels: HashMap::new(),
            audio_mid: None,
            video_mid: None,
            stats: WebRtcStatsSnapshot::default(),
            track_stats: HashMap::new(),
        }
    }

    fn register_channel(&mut self, id: ChannelId, label: String) -> u64 {
        if let Some(&existing) = self.id_to_handle.get(&id) {
            return existing;
        }
        let h = self.next_channel_handle;
        self.next_channel_handle += 1;
        self.id_to_handle.insert(id, h);
        self.handle_to_id.insert(h, id);
        self.channel_labels.insert(h, label);
        h
    }
}

async fn emit_event(tx: &mpsc::Sender<WebRtcEvent>, ev: WebRtcEvent) {
    // Stats are replaceable snapshots. Preserve transitions and DataChannel ordering.
    if matches!(ev, WebRtcEvent::StatsUpdated(_)) {
        let _ = tx.try_send(ev);
    } else {
        let _ = tx.send(ev).await;
    }
}

fn emit_log(tx: &mpsc::Sender<WebRtcEvent>, level: &str, message: impl Into<String>) {
    let _ = tx.try_send(WebRtcEvent::Log {
        level: level.to_string(),
        message: message.into(),
    });
}

fn build_http_client(verify_tls: bool) -> Result<reqwest::Client, WebRtcError> {
    let rustls_cfg = tls_config::plain_rustls_config(verify_tls, &[b"http/1.1"])
        .map_err(WebRtcError::Signaling)?;
    reqwest::Client::builder()
        .use_preconfigured_tls((*rustls_cfg).clone())
        .timeout(Duration::from_secs(15))
        .build()
        .map_err(|e| WebRtcError::Signaling(e.to_string()))
}

async fn run_session(
    config: &WebRtcSessionConfig,
    mut cmd_rx: mpsc::Receiver<WebRtcCommand>,
    ev_tx: mpsc::Sender<WebRtcEvent>,
    resource: &mut Option<(reqwest::Client, String)>,
) -> Result<Option<String>, WebRtcError> {
    if matches!(config.settings.mode, WebRtcMode::Whip | WebRtcMode::Whep)
        && config.url.trim().is_empty()
    {
        return Err(WebRtcError::EmptyUrl);
    }

    let socket = UdpSocket::bind("0.0.0.0:0")
        .await
        .map_err(|e| WebRtcError::Io(e.to_string()))?;
    let bound_port = socket
        .local_addr()
        .map_err(|e| WebRtcError::Io(e.to_string()))?
        .port();

    let mut rtc = Rtc::builder()
        .set_crypto_provider(shared_crypto_provider())
        .set_stats_interval(Some(Duration::from_secs(1)))
        .build(Instant::now());

    // Add local host candidates with concrete (non-0.0.0.0) IP addresses.
    let lan_ip =
        crate::stun::client::discover_local_ip(IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8))).await;
    let lan_addr = SocketAddr::new(lan_ip, bound_port);
    if let Ok(cand) = Candidate::host(lan_addr, "udp") {
        rtc.add_local_candidate(cand);
    }
    let loopback_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), bound_port);
    if lan_ip != IpAddr::V4(Ipv4Addr::LOCALHOST)
        && let Ok(cand) = Candidate::host(loopback_addr, "udp")
    {
        rtc.add_local_candidate(cand);
    }

    // Gather srflx candidates from configured ICE servers (if any).
    let ice_configs: Vec<IceServerConfig> = config
        .settings
        .ice_servers
        .iter()
        .filter(|s| s.enabled && !s.urls.trim().is_empty())
        .map(IceServerConfig::from)
        .collect();
    if !ice_configs.is_empty() {
        let _ = ev_tx.send(WebRtcEvent::GatheringCandidates).await;
        let gathered = gather_ice_candidates(
            &ice_configs,
            config.verify_tls,
            Duration::from_millis(2500),
            None,
        )
        .await;
        for g in gathered {
            let _ = ev_tx.send(WebRtcEvent::CandidateGathered(g.clone())).await;
            if g.candidate_type == CandidateType::ServerReflexive
                && let Some(srflx_addr) = g.address
            {
                let base = if srflx_addr.is_ipv4() {
                    lan_addr
                } else {
                    srflx_addr
                };
                if let Ok(cand) = Candidate::server_reflexive(srflx_addr, base, "udp") {
                    rtc.add_local_candidate(cand);
                }
            }
        }
    }

    let mut state = SessionState::new();
    let local_socket_addr = lan_addr;
    let mut pending_offer: Option<SdpPendingOffer> = None;
    // Perform initial SDP negotiation per mode.
    match config.settings.mode {
        WebRtcMode::Whip | WebRtcMode::Whep => {
            let mut change = rtc.sdp_api();
            let mut has_any = false;
            if config.settings.enable_data_channel {
                let label = if config.settings.data_channel_label.trim().is_empty() {
                    "getcat".to_string()
                } else {
                    config.settings.data_channel_label.trim().to_string()
                };
                change.add_channel(label);
                has_any = true;
            }
            if config.settings.mode == WebRtcMode::Whep {
                change.add_media(MediaKind::Audio, Direction::RecvOnly, None, None, None);
                change.add_media(MediaKind::Video, Direction::RecvOnly, None, None, None);
                has_any = true;
            } else {
                if config.settings.synthetic_audio {
                    let mid =
                        change.add_media(MediaKind::Audio, Direction::SendOnly, None, None, None);
                    state.audio_mid = Some(mid);
                    has_any = true;
                }
                if config.settings.synthetic_video {
                    let mid =
                        change.add_media(MediaKind::Video, Direction::SendOnly, None, None, None);
                    state.video_mid = Some(mid);
                    has_any = true;
                }
            }
            if !has_any {
                return Err(WebRtcError::NoMediaOrDataChannel);
            }

            let (offer, pending) = change
                .apply()
                .ok_or_else(|| WebRtcError::InvalidSdp("no changes produced offer".into()))?;
            let offer_sdp = offer.to_sdp_string();
            let _ = ev_tx
                .send(WebRtcEvent::LocalSdpReady {
                    kind: "offer".to_string(),
                    sdp: offer_sdp.clone(),
                    summary: parse_sdp_summary(&offer_sdp),
                })
                .await;
            emit_log(
                &ev_tx,
                "info",
                format!(
                    "Sending {} offer to {}",
                    config.settings.mode.label(),
                    config.url.trim()
                ),
            );

            let client = build_http_client(config.verify_tls)?;
            let whip_resp = exchange_sdp(
                &client,
                &config.url,
                &offer_sdp,
                &config.settings.bearer_token,
                &config.headers,
            )
            .await?;

            if let Some(res_url) = &whip_resp.resource_url {
                *resource = Some((client, res_url.clone()));
                let _ = ev_tx
                    .send(WebRtcEvent::ResourceCreated {
                        resource_url: res_url.clone(),
                        etag: whip_resp.etag.clone(),
                    })
                    .await;
            }

            let answer = SdpAnswer::from_sdp_string(&whip_resp.answer_sdp)
                .map_err(|e| WebRtcError::InvalidSdp(e.to_string()))?;
            let _ = ev_tx
                .send(WebRtcEvent::RemoteSdpApplied {
                    kind: "answer".to_string(),
                    summary: parse_sdp_summary(&whip_resp.answer_sdp),
                })
                .await;
            rtc.sdp_api()
                .accept_answer(pending, answer)
                .map_err(|e| WebRtcError::InvalidSdp(e.to_string()))?;
        }
        WebRtcMode::ManualSdp => match config.settings.manual_role {
            WebRtcManualRole::Offerer => {
                let mut change = rtc.sdp_api();
                let mut has_any = false;
                if config.settings.enable_data_channel {
                    let label = if config.settings.data_channel_label.trim().is_empty() {
                        "getcat".to_string()
                    } else {
                        config.settings.data_channel_label.trim().to_string()
                    };
                    change.add_channel(label);
                    has_any = true;
                }
                if config.settings.synthetic_audio {
                    let mid =
                        change.add_media(MediaKind::Audio, Direction::SendRecv, None, None, None);
                    state.audio_mid = Some(mid);
                    has_any = true;
                }
                if config.settings.synthetic_video {
                    let mid =
                        change.add_media(MediaKind::Video, Direction::SendRecv, None, None, None);
                    state.video_mid = Some(mid);
                    has_any = true;
                }
                if !has_any {
                    return Err(WebRtcError::NoMediaOrDataChannel);
                }
                let (offer, pending) = change
                    .apply()
                    .ok_or_else(|| WebRtcError::InvalidSdp("no changes produced offer".into()))?;
                pending_offer = Some(pending);
                let offer_sdp = offer.to_sdp_string();
                let _ = ev_tx
                    .send(WebRtcEvent::LocalSdpReady {
                        kind: "offer".to_string(),
                        sdp: offer_sdp,
                        summary: parse_sdp_summary(&offer.to_sdp_string()),
                    })
                    .await;
                emit_log(
                    &ev_tx,
                    "info",
                    "Local SDP Offer ready; paste remote Answer to connect",
                );
            }
            WebRtcManualRole::Answerer => {
                if !config.settings.remote_sdp.trim().is_empty() {
                    let offer = SdpOffer::from_sdp_string(config.settings.remote_sdp.trim())
                        .map_err(|e| WebRtcError::InvalidSdp(e.to_string()))?;
                    let _ = ev_tx
                        .send(WebRtcEvent::RemoteSdpApplied {
                            kind: "offer".to_string(),
                            summary: parse_sdp_summary(&config.settings.remote_sdp),
                        })
                        .await;
                    let answer = rtc
                        .sdp_api()
                        .accept_offer(offer)
                        .map_err(|e| WebRtcError::InvalidSdp(e.to_string()))?;
                    let answer_sdp = answer.to_sdp_string();
                    let _ = ev_tx
                        .send(WebRtcEvent::LocalSdpReady {
                            kind: "answer".to_string(),
                            sdp: answer_sdp.clone(),
                            summary: parse_sdp_summary(&answer_sdp),
                        })
                        .await;
                    emit_log(
                        &ev_tx,
                        "info",
                        "Remote Offer accepted; Local SDP Answer ready",
                    );
                } else {
                    emit_log(
                        &ev_tx,
                        "info",
                        "Waiting for remote SDP Offer to generate Answer",
                    );
                }
            }
        },
    }

    // Drain initial outputs after setup/negotiation (single-mutation invariant).
    let mut next_timeout = drain_rtc(&mut rtc, &socket, &ev_tx, &mut state).await?;
    let mut recv_buf = vec![0u8; 4096];

    let mut audio_tick = tokio::time::interval(Duration::from_millis(20));
    audio_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut video_tick = tokio::time::interval(Duration::from_millis(33));
    video_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut audio_samples: u64 = 0;
    let mut video_frames: u64 = 0;
    let mut disconnect_reason: Option<String> = None;

    while !state.closed {
        let now = Instant::now();
        let sleep_dur = next_timeout
            .saturating_duration_since(now)
            .clamp(Duration::from_millis(1), Duration::from_secs(5));
        let timer = tokio::time::sleep(sleep_dur);
        tokio::pin!(timer);

        tokio::select! {
            _ = &mut timer => {
                if let Err(e) = rtc.handle_input(Input::Timeout(Instant::now())) {
                    disconnect_reason = Some(e.to_string());
                    break;
                }
                next_timeout = drain_rtc(&mut rtc, &socket, &ev_tx, &mut state).await?;
            }
            recv_res = socket.recv_from(&mut recv_buf) => {
                match recv_res {
                    Ok((n, source)) => {
                        let contents = match (&recv_buf[..n]).try_into() {
                            Ok(c) => c,
                            Err(e) => {
                                emit_log(&ev_tx, "warn", format!("Dropped malformed UDP packet: {e}"));
                                continue;
                            }
                        };
                        let input = Input::Receive(
                            Instant::now(),
                            Receive {
                                proto: Protocol::Udp,
                                source,
                                destination: local_socket_addr,
                                contents,
                            },
                        );
                        if let Err(e) = rtc.handle_input(input) {
                            emit_log(&ev_tx, "warn", format!("RTC input error: {e}"));
                        }
                        next_timeout = drain_rtc(&mut rtc, &socket, &ev_tx, &mut state).await?;
                    }
                    Err(e)
                        if matches!(
                            e.kind(),
                            std::io::ErrorKind::ConnectionReset
                                | std::io::ErrorKind::ConnectionRefused
                                | std::io::ErrorKind::Interrupted
                        ) =>
                    {
                        // Windows surfaces ICMP Port Unreachable from failed ICE candidate
                        // probes as WSAECONNRESET (`ErrorKind::ConnectionReset`) on the
                        // shared unconnected UDP socket; ignore it so live candidate pairs survive.
                        continue;
                    }
                    Err(e) => {
                        return Err(WebRtcError::Io(e.to_string()));
                    }
                }
            }
            _ = audio_tick.tick(), if state.connected && state.audio_mid.is_some() => {
                if let Some(mid) = state.audio_mid
                    && let Some(writer) = rtc.writer(mid)
                {
                    let pt = writer
                        .payload_params()
                        .find(|p| p.spec().codec == Codec::Opus)
                        .or_else(|| writer.payload_params().next())
                        .map(|p| p.pt());
                    if let Some(pt) = pt {
                        let mtime = MediaTime::new(audio_samples, Frequency::FORTY_EIGHT_KHZ);
                        audio_samples = audio_samples.saturating_add(960);
                        let _ = writer.write(pt, Instant::now(), mtime, OPUS_SILENCE_FRAME.to_vec());
                        next_timeout = drain_rtc(&mut rtc, &socket, &ev_tx, &mut state).await?;
                    }
                }
            }
            _ = video_tick.tick(), if state.connected && state.video_mid.is_some() => {
                if let Some(mid) = state.video_mid
                    && let Some(writer) = rtc.writer(mid)
                {
                    let pt = writer
                        .payload_params()
                        .find(|p| p.spec().codec == Codec::Vp8)
                        .or_else(|| writer.payload_params().next())
                        .map(|p| p.pt());
                    if let Some(pt) = pt {
                        let mtime = MediaTime::new(video_frames * 3000, Frequency::NINETY_KHZ);
                        video_frames = video_frames.saturating_add(1);
                        let _ = writer.write(pt, Instant::now(), mtime, VP8_SILENCE_KEYFRAME.to_vec());
                        next_timeout = drain_rtc(&mut rtc, &socket, &ev_tx, &mut state).await?;
                    }
                }
            }
            cmd = cmd_rx.recv() => {
                let Some(cmd) = cmd else {
                    disconnect_reason = Some("Session closed".to_string());
                    break;
                };
                match cmd {
                    WebRtcCommand::Disconnect => {
                        disconnect_reason = Some("Disconnected by user".to_string());
                        break;
                    }
                    WebRtcCommand::ApplyRemoteSdp(raw_sdp) => {
                        let trimmed = raw_sdp.trim();
                        if trimmed.is_empty() {
                            emit_log(&ev_tx, "warn", "Remote SDP is empty");
                            continue;
                        }
                        if let Some(pending) = pending_offer.take() {
                            match SdpAnswer::from_sdp_string(trimmed) {
                                Ok(answer) => {
                                    let _ = ev_tx
                                        .send(WebRtcEvent::RemoteSdpApplied {
                                            kind: "answer".to_string(),
                                            summary: parse_sdp_summary(trimmed),
                                        })
                                        .await;
                                    if let Err(e) = rtc.sdp_api().accept_answer(pending, answer) {
                                        let _ = ev_tx.send(WebRtcEvent::Error(e.to_string())).await;
                                    } else {
                                        emit_log(&ev_tx, "info", "Remote SDP Answer applied");
                                    }
                                    next_timeout = drain_rtc(&mut rtc, &socket, &ev_tx, &mut state).await?;
                                }
                                Err(e) => {
                                    pending_offer = Some(pending);
                                    let _ = ev_tx
                                        .send(WebRtcEvent::Error(format!("Invalid SDP Answer: {e}")))
                                        .await;
                                }
                            }
                        } else {
                            match SdpOffer::from_sdp_string(trimmed) {
                                Ok(offer) => {
                                    let _ = ev_tx
                                        .send(WebRtcEvent::RemoteSdpApplied {
                                            kind: "offer".to_string(),
                                            summary: parse_sdp_summary(trimmed),
                                        })
                                        .await;
                                    match rtc.sdp_api().accept_offer(offer) {
                                        Ok(answer) => {
                                            let answer_sdp = answer.to_sdp_string();
                                            let _ = ev_tx
                                                .send(WebRtcEvent::LocalSdpReady {
                                                    kind: "answer".to_string(),
                                                    sdp: answer_sdp.clone(),
                                                    summary: parse_sdp_summary(&answer_sdp),
                                                })
                                                .await;
                                            emit_log(&ev_tx, "info", "Remote Offer accepted; Answer generated");
                                        }
                                        Err(e) => {
                                            let _ = ev_tx.send(WebRtcEvent::Error(e.to_string())).await;
                                        }
                                    }
                                    next_timeout = drain_rtc(&mut rtc, &socket, &ev_tx, &mut state).await?;
                                }
                                Err(e) => {
                                    let _ = ev_tx
                                        .send(WebRtcEvent::Error(format!("Invalid SDP Offer: {e}")))
                                        .await;
                                }
                            }
                        }
                    }
                    WebRtcCommand::AddRemoteCandidate(raw_cand) => {
                        let trimmed = raw_cand.trim().strip_prefix("a=").unwrap_or(raw_cand.trim());
                        match Candidate::from_sdp_string(trimmed) {
                            Ok(c) => {
                                rtc.add_remote_candidate(c);
                                emit_log(&ev_tx, "info", format!("Added remote candidate: {trimmed}"));
                                next_timeout = drain_rtc(&mut rtc, &socket, &ev_tx, &mut state).await?;
                            }
                            Err(e) => {
                                emit_log(&ev_tx, "warn", format!("Invalid remote candidate: {e}"));
                            }
                        }
                    }
                    WebRtcCommand::SendData { channel_id, payload, is_binary } => {
                        let Some(&cid) = state.handle_to_id.get(&channel_id) else {
                            emit_log(&ev_tx, "warn", format!("Channel #{channel_id} is not open"));
                            continue;
                        };
                        if let Some(mut ch) = rtc.channel(cid) {
                            match ch.write(is_binary, &payload) {
                                Ok(true) => {}
                                Ok(false) => {
                                    emit_log(&ev_tx, "warn", "DataChannel write buffer full");
                                }
                                Err(e) => {
                                    emit_log(&ev_tx, "error", format!("DataChannel write failed: {e}"));
                                }
                            }
                            next_timeout = drain_rtc(&mut rtc, &socket, &ev_tx, &mut state).await?;
                        }
                    }
                    WebRtcCommand::CreateDataChannel { label } => {
                        let clean = if label.trim().is_empty() {
                            "getcat".to_string()
                        } else {
                            label.trim().to_string()
                        };
                        let cid = rtc.direct_api().create_data_channel(str0m::channel::ChannelConfig {
                            label: clean.clone(),
                            ..Default::default()
                        });
                        let h = state.register_channel(cid, clean.clone());
                        emit_log(&ev_tx, "info", format!("Created DataChannel '{clean}' (#{h})"));
                        next_timeout = drain_rtc(&mut rtc, &socket, &ev_tx, &mut state).await?;
                    }
                }
            }
        }
    }

    Ok(disconnect_reason)
}

/// Drain every `Output` from `rtc` until `Output::Timeout` (required after every `Rtc` mutation).
async fn drain_rtc(
    rtc: &mut Rtc,
    socket: &UdpSocket,
    ev_tx: &mpsc::Sender<WebRtcEvent>,
    state: &mut SessionState,
) -> Result<Instant, WebRtcError> {
    loop {
        match rtc.poll_output() {
            Ok(Output::Timeout(t)) => return Ok(t),
            Ok(Output::Transmit(pkt)) => {
                let _ = socket.send_to(&pkt.contents, pkt.destination).await;
            }
            Ok(Output::Event(ev)) => {
                handle_rtc_event(rtc, ev, ev_tx, state).await;
            }
            Err(e) => return Err(WebRtcError::Connection(e.to_string())),
        }
    }
}

async fn handle_rtc_event(
    rtc: &mut Rtc,
    ev: Event,
    ev_tx: &mpsc::Sender<WebRtcEvent>,
    state: &mut SessionState,
) {
    match ev {
        Event::Connected => {
            state.connected = true;
            let fp = rtc.direct_api().local_dtls_fingerprint().to_string();
            emit_event(
                ev_tx,
                WebRtcEvent::Connected {
                    dtls_fingerprint: fp,
                },
            )
            .await;
            emit_log(ev_tx, "info", "ICE + DTLS connected");
        }
        Event::IceConnectionStateChange(ice_state) => {
            let label = format!("{ice_state:?}");
            emit_event(ev_tx, WebRtcEvent::IceStateChanged(label.clone())).await;
            emit_log(ev_tx, "info", format!("ICE state -> {label}"));
        }
        Event::MediaAdded(m) => {
            if m.kind == MediaKind::Audio
                && state.audio_mid.is_none()
                && matches!(m.direction, Direction::SendOnly | Direction::SendRecv)
            {
                state.audio_mid = Some(m.mid);
            }
            if m.kind == MediaKind::Video
                && state.video_mid.is_none()
                && matches!(m.direction, Direction::SendOnly | Direction::SendRecv)
            {
                state.video_mid = Some(m.mid);
            }
            emit_event(
                ev_tx,
                WebRtcEvent::MediaAdded {
                    mid: m.mid.to_string(),
                    kind: format!("{:?}", m.kind),
                    direction: format!("{:?}", m.direction),
                },
            )
            .await;
        }
        Event::MediaChanged(m) => {
            emit_log(
                ev_tx,
                "info",
                format!("Media {} direction -> {:?}", m.mid, m.direction),
            );
        }
        Event::MediaData(md) => {
            let key = (md.mid.to_string(), "ingress".to_string());
            let entry = state.track_stats.entry(key).or_insert_with(|| TrackStats {
                mid: md.mid.to_string(),
                direction: "ingress".to_string(),
                packets: 0,
                bytes: 0,
                rtt_ms: None,
                loss_pct: None,
                jitter: None,
                nacks: 0,
                plis: 0,
            });
            entry.packets = entry.packets.saturating_add(1);
            entry.bytes = entry.bytes.saturating_add(md.data.len() as u64);
        }
        Event::ChannelOpen(id, label) => {
            let h = state.register_channel(id, label.clone());
            emit_event(
                ev_tx,
                WebRtcEvent::ChannelOpen {
                    channel_id: h,
                    label: label.clone(),
                },
            )
            .await;
            emit_log(
                ev_tx,
                "info",
                format!("DataChannel '{label}' (#{h}) opened"),
            );
        }
        Event::ChannelData(cd) => {
            let h = state
                .id_to_handle
                .get(&cd.id)
                .copied()
                .unwrap_or_else(|| state.register_channel(cd.id, "data".to_string()));
            let label = state
                .channel_labels
                .get(&h)
                .cloned()
                .unwrap_or_else(|| "data".to_string());
            emit_event(
                ev_tx,
                WebRtcEvent::ChannelData {
                    channel_id: h,
                    label,
                    binary: cd.binary,
                    payload: cd.data,
                },
            )
            .await;
        }
        Event::ChannelClose(id) => {
            if let Some(h) = state.id_to_handle.remove(&id) {
                state.handle_to_id.remove(&h);
                state.channel_labels.remove(&h);
                emit_event(ev_tx, WebRtcEvent::ChannelClosed { channel_id: h }).await;
                emit_log(ev_tx, "info", format!("DataChannel #{h} closed"));
            }
        }
        Event::PeerStats(ps) => {
            state.stats.peer_bytes_rx = ps.peer_bytes_rx;
            state.stats.peer_bytes_tx = ps.peer_bytes_tx;
            state.stats.media_bytes_rx = ps.bytes_rx;
            state.stats.media_bytes_tx = ps.bytes_tx;
            state.stats.rtt_ms = ps
                .rtt
                .or_else(|| {
                    ps.selected_candidate_pair
                        .as_ref()
                        .and_then(|p| p.current_round_trip_time)
                })
                .map(|d| d.as_secs_f64() * 1000.0);
            state.stats.bwe_tx_bps = ps.bwe_tx.map(|b| b.as_u64());
            state.stats.egress_loss_pct = ps.egress_loss_fraction.map(|f| f * 100.0);
            state.stats.ingress_loss_pct = ps.ingress_loss_fraction.map(|f| f * 100.0);
            if let Some(pair) = &ps.selected_candidate_pair {
                state.stats.local_candidate = Some(pair.local.addr.to_string());
                state.stats.remote_candidate = Some(pair.remote.addr.to_string());
                state.stats.candidate_pair_protocol = Some(format!("{:?}", pair.protocol));
            }
            state.stats.tracks = state.track_stats.values().cloned().collect();
            emit_event(ev_tx, WebRtcEvent::StatsUpdated(state.stats.clone())).await;
        }
        Event::MediaIngressStats(ms) => {
            let key = (ms.mid.to_string(), "ingress".to_string());
            state.track_stats.insert(
                key,
                TrackStats {
                    mid: ms.mid.to_string(),
                    direction: "ingress".to_string(),
                    packets: ms.packets,
                    bytes: ms.bytes,
                    rtt_ms: ms.rtt.map(|d| d.as_secs_f64() * 1000.0),
                    loss_pct: ms.loss.map(|f| f * 100.0),
                    jitter: Some(ms.jitter),
                    nacks: ms.nacks,
                    plis: ms.plis,
                },
            );
            state.stats.tracks = state.track_stats.values().cloned().collect();
            emit_event(ev_tx, WebRtcEvent::StatsUpdated(state.stats.clone())).await;
        }
        Event::MediaEgressStats(ms) => {
            let key = (ms.mid.to_string(), "egress".to_string());
            state.track_stats.insert(
                key,
                TrackStats {
                    mid: ms.mid.to_string(),
                    direction: "egress".to_string(),
                    packets: ms.packets,
                    bytes: ms.bytes,
                    rtt_ms: ms.rtt.map(|d| d.as_secs_f64() * 1000.0),
                    loss_pct: ms.loss.map(|f| f * 100.0),
                    jitter: ms.remote.as_ref().map(|r| r.jitter),
                    nacks: ms.nacks,
                    plis: ms.plis,
                },
            );
            state.stats.tracks = state.track_stats.values().cloned().collect();
            emit_event(ev_tx, WebRtcEvent::StatsUpdated(state.stats.clone())).await;
        }
        Event::Closed => {
            state.closed = true;
            emit_log(ev_tx, "info", "Remote closed WebRTC session");
        }
        _ => {}
    }
}

#[cfg(test)]
mod delivery_tests {
    use super::*;

    #[tokio::test]
    async fn closed_channels_release_all_mappings() {
        let mut rtc = Rtc::builder()
            .set_crypto_provider(shared_crypto_provider())
            .build(Instant::now());
        let mut state = SessionState::new();
        let (tx, mut rx) = mpsc::channel(4);
        let id = rtc.direct_api().create_data_channel(Default::default());
        let handle = state.register_channel(id, "chat".to_string());
        handle_rtc_event(&mut rtc, Event::ChannelClose(id), &tx, &mut state).await;
        assert!(
            matches!(rx.recv().await, Some(WebRtcEvent::ChannelClosed {channel_id}) if channel_id == handle)
        );
        assert!(state.id_to_handle.is_empty());
        assert!(state.handle_to_id.is_empty());
        assert!(state.channel_labels.is_empty());
    }

    #[tokio::test]
    async fn disconnect_bypasses_saturated_command_queue() {
        let (handle, mut events, task) = connect(WebRtcSessionConfig {
            url: String::new(),
            settings: WebRtcSettings {
                mode: WebRtcMode::ManualSdp,
                manual_role: WebRtcManualRole::Answerer,
                ..Default::default()
            },
            headers: Vec::new(),
            verify_tls: true,
            timeout: Duration::from_secs(2),
        });
        // On the current-thread runtime the task cannot drain commands before our first await.
        for _ in 0..WEBRTC_CMD_CHANNEL_CAPACITY {
            assert!(handle.apply_remote_sdp("invalid".into()));
        }
        assert!(!handle.apply_remote_sdp("invalid".into()));
        handle.disconnect();
        tokio::time::timeout(Duration::from_secs(2), task)
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(
            events.recv().await,
            Some(WebRtcEvent::Disconnected { .. })
        ));
    }

    #[tokio::test]
    async fn critical_events_survive_a_full_queue_in_order() {
        let (tx, mut rx) = mpsc::channel(1);
        emit_log(&tx, "info", "first");
        let producer = async move {
            for event in [
                WebRtcEvent::Connected {
                    dtls_fingerprint: String::new(),
                },
                WebRtcEvent::ChannelOpen {
                    channel_id: 7,
                    label: "chat".into(),
                },
                WebRtcEvent::ChannelData {
                    channel_id: 7,
                    label: "chat".into(),
                    binary: false,
                    payload: b"hello".to_vec(),
                },
                WebRtcEvent::ChannelClosed { channel_id: 7 },
            ] {
                emit_event(&tx, event).await;
            }
        };
        let consumer = async move {
            assert!(matches!(rx.recv().await, Some(WebRtcEvent::Log { .. })));
            assert!(matches!(
                rx.recv().await,
                Some(WebRtcEvent::Connected { .. })
            ));
            assert!(matches!(
                rx.recv().await,
                Some(WebRtcEvent::ChannelOpen { channel_id: 7, .. })
            ));
            assert!(
                matches!(rx.recv().await,Some(WebRtcEvent::ChannelData{payload,..}) if payload==b"hello")
            );
            assert!(matches!(
                rx.recv().await,
                Some(WebRtcEvent::ChannelClosed { channel_id: 7 })
            ));
        };
        tokio::join!(biased; producer,consumer);
    }
}
