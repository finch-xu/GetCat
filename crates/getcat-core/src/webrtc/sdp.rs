//! Lightweight SDP parser for inspecting WebRTC offers and answers in UI and CLI reports.

use serde::Serialize;

/// Parsed summary of a WebRTC SDP offer or answer.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize)]
pub struct SdpSummary {
    pub origin: Option<String>,
    pub ice_ufrag: Option<String>,
    pub ice_pwd_present: bool,
    pub fingerprint: Option<String>,
    pub setup_role: Option<String>,
    pub candidates: Vec<String>,
    pub media_sections: Vec<SdpMediaSection>,
}

/// One `m=` media section inside an SDP.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize)]
pub struct SdpMediaSection {
    pub kind: String,
    pub port: u16,
    pub proto: String,
    pub mid: Option<String>,
    pub direction: Option<String>,
    pub codecs: Vec<String>,
}

/// Parse key structural fields from an SDP string for display and diagnostics.
pub fn parse_sdp_summary(sdp: &str) -> SdpSummary {
    let mut summary = SdpSummary::default();
    let mut current: Option<SdpMediaSection> = None;

    for raw_line in sdp.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(origin) = line.strip_prefix("o=") {
            summary.origin = Some(origin.to_string());
        } else if let Some(rest) = line.strip_prefix("m=") {
            if let Some(sec) = current.take() {
                summary.media_sections.push(sec);
            }
            let mut parts = rest.split_whitespace();
            let kind = parts.next().unwrap_or_default().to_string();
            let port = parts
                .next()
                .and_then(|p| p.parse::<u16>().ok())
                .unwrap_or(0);
            let proto = parts.next().unwrap_or_default().to_string();
            current = Some(SdpMediaSection {
                kind,
                port,
                proto,
                mid: None,
                direction: None,
                codecs: Vec::new(),
            });
        } else if let Some(ufrag) = line.strip_prefix("a=ice-ufrag:") {
            if summary.ice_ufrag.is_none() {
                summary.ice_ufrag = Some(ufrag.to_string());
            }
        } else if line.starts_with("a=ice-pwd:") {
            summary.ice_pwd_present = true;
        } else if let Some(fp) = line.strip_prefix("a=fingerprint:") {
            if summary.fingerprint.is_none() {
                summary.fingerprint = Some(fp.to_string());
            }
        } else if let Some(setup) = line.strip_prefix("a=setup:") {
            if let Some(sec) = &mut current {
                if summary.setup_role.is_none() {
                    summary.setup_role = Some(setup.to_string());
                }
                let _ = sec;
            } else {
                summary.setup_role = Some(setup.to_string());
            }
        } else if let Some(cand) = line.strip_prefix("a=candidate:") {
            summary.candidates.push(cand.to_string());
        } else if let Some(sec) = &mut current {
            if let Some(mid) = line.strip_prefix("a=mid:") {
                sec.mid = Some(mid.to_string());
            } else if matches!(
                line,
                "a=sendrecv" | "a=sendonly" | "a=recvonly" | "a=inactive"
            ) {
                sec.direction = Some(line[2..].to_string());
            } else if let Some(rtpmap) = line.strip_prefix("a=rtpmap:")
                && let Some((_pt, codec)) = rtpmap.split_once(' ')
                && !codec.starts_with("rtx/")
                && !sec.codecs.iter().any(|c| c == codec)
            {
                sec.codecs.push(codec.to_string());
            }
        }
    }

    if let Some(sec) = current {
        summary.media_sections.push(sec);
    }

    summary
}
