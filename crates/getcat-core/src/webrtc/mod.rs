//! Headless WebRTC testing engine built on `str0m` (Sans-IO) + `aws-lc-rs`.
//!
//! Supports:
//! - WHIP / WHEP HTTP SDP signaling (RFC 9725) with Bearer auth and `Link` ICE-server parsing
//! - Manual SDP Offerer / Answerer negotiation and Trickle ICE candidate injection
//! - Full ICE + DTLS + SCTP DataChannel messaging (text & binary)
//! - Optional synthetic Opus / VP8 RTP test stream transmission (no mic/camera/video rendering)
//! - Live `PeerStats`, `MediaIngressStats`, and `MediaEgressStats` reporting
//! - Headless one-shot `whip_health_check` for `getcat-cli`

pub mod sdp;
pub mod session;
#[cfg(test)]
mod tests;
pub mod whip;

use serde::Serialize;

use crate::model::{RequestDraft, WebRtcManualRole, WebRtcMode};

pub use sdp::{SdpMediaSection, SdpSummary, parse_sdp_summary};
pub use session::{
    WebRtcCommand, WebRtcEvent, WebRtcSessionConfig, WebRtcSessionHandle, connect,
    whip_health_check,
};

/// Errors raised while configuring, signaling, or running a WebRTC session.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum WebRtcError {
    #[error("Enter a WHIP/WHEP URL")]
    EmptyUrl,
    #[error("Invalid URL: {0}")]
    InvalidUrl(String),
    #[error("Enable DataChannel or at least one synthetic media track before creating an offer")]
    NoMediaOrDataChannel,
    #[error("Signaling error: {0}")]
    Signaling(String),
    #[error("Invalid SDP: {0}")]
    InvalidSdp(String),
    #[error("ICE/DTLS connection failed: {0}")]
    Connection(String),
    #[error("Session timed out")]
    Timeout,
    #[error("I/O error: {0}")]
    Io(String),
    #[error("Session task panicked: {0}")]
    Panicked(String),
}

/// Snapshot of live WebRTC transport and RTP/RTCP statistics.
#[derive(Debug, Clone, PartialEq, Default, Serialize)]
pub struct WebRtcStatsSnapshot {
    pub peer_bytes_rx: u64,
    pub peer_bytes_tx: u64,
    pub media_bytes_rx: u64,
    pub media_bytes_tx: u64,
    pub rtt_ms: Option<f64>,
    pub bwe_tx_bps: Option<u64>,
    pub egress_loss_pct: Option<f32>,
    pub ingress_loss_pct: Option<f32>,
    pub local_candidate: Option<String>,
    pub remote_candidate: Option<String>,
    pub candidate_pair_protocol: Option<String>,
    pub tracks: Vec<TrackStats>,
}

/// Per-track RTP/RTCP statistics.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TrackStats {
    pub mid: String,
    pub direction: String,
    pub packets: u64,
    pub bytes: u64,
    pub rtt_ms: Option<f64>,
    pub loss_pct: Option<f32>,
    pub jitter: Option<u32>,
    pub nacks: u64,
    pub plis: u64,
}

/// Result of a headless CLI/CI WHIP or WHEP health check.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct WebRtcCheckReport {
    pub url: String,
    pub mode: WebRtcMode,
    pub ok: bool,
    pub resource_url: Option<String>,
    pub handshake_ms: u64,
    pub data_channel_open: bool,
    pub local_dtls_fingerprint: Option<String>,
    pub stats: WebRtcStatsSnapshot,
    pub sdp_summary: Option<SdpSummary>,
    pub error: Option<String>,
}

/// Format an equivalent `getcat-cli webrtc` (or `curl` WHIP) command for the given draft.
pub fn format_cli_command(draft: &RequestDraft) -> String {
    let rtc = &draft.webrtc;
    let url = if draft.url.trim().is_empty() {
        "https://rtc.example.com/whip"
    } else {
        draft.url.trim()
    };
    if rtc.mode == WebRtcMode::ManualSdp {
        let role = match rtc.manual_role {
            WebRtcManualRole::Offerer => "offerer",
            WebRtcManualRole::Answerer => "answerer",
        };
        return format!(
            "# Manual SDP mode ({role}): exchange SDP in the GetCat WebRTC workspace.\n# Local DataChannel: {} (\"{}\")",
            rtc.enable_data_channel, rtc.data_channel_label
        );
    }

    let mode = match rtc.mode {
        WebRtcMode::Whip => "whip",
        WebRtcMode::Whep => "whep",
        WebRtcMode::ManualSdp => "whip",
    };
    let mut parts = vec![
        "getcat-cli".to_string(),
        "webrtc".to_string(),
        shell_quote(url),
        format!("--mode {mode}"),
    ];
    if !rtc.bearer_token.trim().is_empty() {
        parts.push(format!("--token {}", shell_quote(rtc.bearer_token.trim())));
    }
    for srv in rtc
        .ice_servers
        .iter()
        .filter(|s| s.enabled && !s.urls.trim().is_empty())
    {
        parts.push(format!("--ice-server {}", shell_quote(srv.urls.trim())));
    }
    if !rtc.enable_data_channel {
        parts.push("--no-data-channel".into());
    }
    if rtc.synthetic_audio {
        parts.push("--synthetic-audio".into());
    }
    if rtc.synthetic_video {
        parts.push("--synthetic-video".into());
    }
    parts.join(" ")
}

fn shell_quote(s: &str) -> String {
    if s.chars().all(|c| {
        c.is_ascii_alphanumeric() || matches!(c, ':' | '.' | '-' | '_' | '/' | '?' | '=' | '&')
    }) {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', "'\"'\"'"))
    }
}
