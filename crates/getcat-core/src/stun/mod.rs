//! Headless STUN / TURN & ICE diagnostic engine.
//!
//! Supports:
//! - RFC 5389 / 8489 STUN Binding probes over UDP, TCP, and TLS (`stun:`, `stuns:`)
//! - RFC 5766 / 6156 TURN Allocate, CreatePermission, ChannelBind, Relay Loopback, and Refresh(0)
//!   over UDP, TCP, and TLS (`turn:`, `turns:`)
//! - Static long-term credentials and TURN REST ephemeral HMAC-SHA1 credentials
//! - Multi-server Trickle ICE candidate gathering (`host`, `srflx`, `relay`)
//! - Peer TLS certificate chain inspection on `stuns:` / `turns:` connections

pub mod client;
pub mod protocol;
pub mod report;
#[cfg(test)]
mod tests;

use std::net::{IpAddr, SocketAddr};
use std::panic::AssertUnwindSafe;
use std::time::Duration;

use futures::FutureExt as _;
use serde::Serialize;
use tokio::sync::mpsc;

use crate::model::{IceServerEntry, StunTurnSettings, StunTurnTransport};
use crate::tls::CertificateInfo;

pub use client::{gather_ice_candidates, run_probe};
pub use protocol::{generate_rest_credentials, parse_ice_uri};
pub use report::{format_cli_command, format_report};

/// Errors raised while validating or running a STUN / TURN diagnostic probe.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum StunTurnError {
    #[error("Enter a STUN or TURN URI (e.g. stun:stun.l.google.com:19302)")]
    EmptyTarget,
    #[error("Invalid STUN/TURN URI: {0}")]
    InvalidUri(String),
    #[error("DNS resolution failed: {0}")]
    ResolutionFailed(String),
    #[error("Request timed out")]
    Timeout,
    #[error("Network I/O error: {0}")]
    Io(String),
    #[error("TLS handshake failed: {0}")]
    Tls(String),
    #[error("Protocol error: {0}")]
    Protocol(String),
    #[error("Authentication failed: {0}")]
    AuthFailed(String),
    #[error("Server returned error {code}: {reason}")]
    ServerError { code: u16, reason: String },
    #[error("Probe task panicked: {0}")]
    Panicked(String),
}

/// URI scheme of an ICE server target.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum IceScheme {
    Stun,
    Stuns,
    Turn,
    Turns,
}

impl IceScheme {
    pub fn is_turn(self) -> bool {
        matches!(self, IceScheme::Turn | IceScheme::Turns)
    }

    pub fn is_tls(self) -> bool {
        matches!(self, IceScheme::Stuns | IceScheme::Turns)
    }

    pub fn default_port(self) -> u16 {
        if self.is_tls() { 5349 } else { 3478 }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            IceScheme::Stun => "stun",
            IceScheme::Stuns => "stuns",
            IceScheme::Turn => "turn",
            IceScheme::Turns => "turns",
        }
    }
}

/// Concrete transport socket used for a STUN / TURN probe.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ResolvedTransport {
    #[default]
    Udp,
    Tcp,
    Tls,
}

impl ResolvedTransport {
    pub fn label(self) -> &'static str {
        match self {
            ResolvedTransport::Udp => "UDP",
            ResolvedTransport::Tcp => "TCP",
            ResolvedTransport::Tls => "TLS",
        }
    }
}

/// Parsed ICE server URI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ParsedIceUri {
    pub raw: String,
    pub scheme: IceScheme,
    pub host: String,
    pub port: u16,
    pub transport: ResolvedTransport,
    pub query_transport: Option<ResolvedTransport>,
}

/// Heuristic NAT mapping classification observed during STUN probing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum NatMappingBehavior {
    #[default]
    Unknown,
    DirectOrNoNat,
    EndpointIndependent,
    AddressOrPortDependent,
    Inconclusive,
}

impl NatMappingBehavior {
    pub fn label(self) -> &'static str {
        match self {
            NatMappingBehavior::Unknown => "Unknown",
            NatMappingBehavior::DirectOrNoNat => "Direct / No NAT",
            NatMappingBehavior::EndpointIndependent => "Endpoint-Independent (Cone)",
            NatMappingBehavior::AddressOrPortDependent => "Address/Port-Dependent (Symmetric)",
            NatMappingBehavior::Inconclusive => "Inconclusive",
        }
    }
}

/// Outcome of an individual step in the STUN / TURN probe sequence.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProbeStepStatus {
    Ok,
    Warn,
    Failed,
    Skipped,
}

impl ProbeStepStatus {
    pub fn label(self) -> &'static str {
        match self {
            ProbeStepStatus::Ok => "OK",
            ProbeStepStatus::Warn => "WARN",
            ProbeStepStatus::Failed => "FAIL",
            ProbeStepStatus::Skipped => "SKIP",
        }
    }
}

/// One traced step of a STUN / TURN probe.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ProbeStep {
    pub name: String,
    pub status: ProbeStepStatus,
    pub duration_ms: u64,
    pub detail: String,
}

/// ICE candidate kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CandidateType {
    Host,
    ServerReflexive,
    Relayed,
}

impl CandidateType {
    pub fn sdp_type(self) -> &'static str {
        match self {
            CandidateType::Host => "host",
            CandidateType::ServerReflexive => "srflx",
            CandidateType::Relayed => "relay",
        }
    }
}

/// One gathered ICE candidate (or failed gathering record when `error` is set).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct GatheredCandidate {
    pub candidate_type: CandidateType,
    pub address: Option<SocketAddr>,
    pub related_address: Option<SocketAddr>,
    pub transport: ResolvedTransport,
    pub server: String,
    pub rtt_ms: Option<u64>,
    pub foundation: String,
    pub priority: u32,
    pub error: Option<String>,
}

impl GatheredCandidate {
    /// Format as an SDP `candidate:...` attribute value when an address was gathered.
    pub fn to_sdp_attribute(&self) -> Option<String> {
        let addr = self.address?;
        let proto = match self.transport {
            ResolvedTransport::Udp => "udp",
            ResolvedTransport::Tcp | ResolvedTransport::Tls => "tcp",
        };
        let mut line = format!(
            "candidate:{} 1 {proto} {} {} {} typ {}",
            self.foundation,
            self.priority,
            addr.ip(),
            addr.port(),
            self.candidate_type.sdp_type()
        );
        if let Some(rel) = self.related_address {
            line.push_str(&format!(" raddr {} rport {}", rel.ip(), rel.port()));
        }
        Some(line)
    }
}

/// Runtime ICE server configuration passed into [`gather_ice_candidates`].
#[derive(Clone, PartialEq, Eq)]
pub struct IceServerConfig {
    pub urls: String,
    pub username: String,
    pub credential: String,
}

impl std::fmt::Debug for IceServerConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IceServerConfig")
            .field("urls", &self.urls)
            .field("username", &self.username)
            .field("credential", &crate::model::redact_secret(&self.credential))
            .finish()
    }
}

impl From<&IceServerEntry> for IceServerConfig {
    fn from(entry: &IceServerEntry) -> Self {
        Self {
            urls: entry.urls.clone(),
            username: entry.username.clone(),
            credential: entry.credential.clone(),
        }
    }
}

/// Complete report produced by [`run_probe`].
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize)]
pub struct StunTurnReport {
    pub target: String,
    pub parsed: Option<ParsedIceUri>,
    pub resolved_ip: Option<IpAddr>,
    pub transport: ResolvedTransport,
    pub software: Option<String>,
    pub mapped_address: Option<SocketAddr>,
    pub relayed_address: Option<SocketAddr>,
    pub lifetime_secs: Option<u32>,
    pub nat_mapping: NatMappingBehavior,
    pub nat_note: Option<String>,
    pub binding_rtt_ms: Option<u64>,
    pub allocate_rtt_ms: Option<u64>,
    pub loopback_rtt_ms: Option<u64>,
    pub loopback_ok: Option<bool>,
    pub tls_cert: Option<CertificateInfo>,
    pub effective_username: Option<String>,
    pub steps: Vec<ProbeStep>,
    pub candidates: Vec<GatheredCandidate>,
    pub warnings: Vec<String>,
}

/// Streaming events emitted during a STUN / TURN probe.
#[derive(Debug, Clone)]
pub enum StunTurnEvent {
    TargetParsed {
        parsed: ParsedIceUri,
        resolved_ip: IpAddr,
    },
    StepCompleted(ProbeStep),
    CandidateGathered(GatheredCandidate),
    TlsCertCaptured(CertificateInfo),
    Finished(Box<StunTurnReport>),
}

/// Execute [`run_probe`] inside `catch_unwind` so a panic surfaces as [`StunTurnError::Panicked`].
pub async fn run_probe_guarded(
    url: String,
    settings: StunTurnSettings,
    verify_tls: bool,
    tx: mpsc::UnboundedSender<StunTurnEvent>,
) -> Result<StunTurnReport, StunTurnError> {
    match AssertUnwindSafe(run_probe(&url, &settings, verify_tls, Some(&tx)))
        .catch_unwind()
        .await
    {
        Ok(res) => res,
        Err(payload) => {
            let msg = payload
                .downcast_ref::<&str>()
                .copied()
                .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
                .unwrap_or("unknown panic");
            Err(StunTurnError::Panicked(msg.to_string()))
        }
    }
}

/// Compute a deterministic ICE candidate priority per RFC 8445 §5.1.2.1.
pub fn ice_priority(kind: CandidateType, local_pref: u32) -> u32 {
    let type_pref: u32 = match kind {
        CandidateType::Host => 126,
        CandidateType::ServerReflexive => 100,
        CandidateType::Relayed => 0,
    };
    (1 << 24) * type_pref + (1 << 8) * (local_pref & 0xffff) + 255
}

/// Clamp probe timeout from settings into a safe runtime duration.
pub(crate) fn effective_timeout(timeout_ms: u64) -> Duration {
    Duration::from_millis(timeout_ms.clamp(500, 60_000))
}

/// Map [`StunTurnTransport`] override and scheme/query into a concrete [`ResolvedTransport`].
pub(crate) fn resolve_transport(
    scheme: IceScheme,
    query_transport: Option<ResolvedTransport>,
    override_transport: StunTurnTransport,
) -> ResolvedTransport {
    match override_transport {
        StunTurnTransport::Udp => ResolvedTransport::Udp,
        StunTurnTransport::Tcp => ResolvedTransport::Tcp,
        StunTurnTransport::Tls => ResolvedTransport::Tls,
        StunTurnTransport::Auto => {
            if scheme.is_tls() {
                ResolvedTransport::Tls
            } else {
                query_transport.unwrap_or(ResolvedTransport::Udp)
            }
        }
    }
}
