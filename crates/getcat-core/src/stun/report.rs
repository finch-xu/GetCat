//! Markdown report formatter and CLI command codegen for STUN / TURN probes.

use crate::model::{RequestDraft, StunTurnAuthMode, StunTurnTransport};

use super::StunTurnReport;

/// Format a [`StunTurnReport`] into a readable Markdown report.
pub fn format_report(report: &StunTurnReport) -> String {
    let mut out = String::new();
    out.push_str(&format!("# STUN / TURN Probe: {}\n\n", report.target));
    out.push_str(&format!("- **Transport**: {}\n", report.transport.label()));
    if let Some(ip) = report.resolved_ip {
        out.push_str(&format!("- **Server IP**: `{ip}`\n"));
    }
    if let Some(sw) = &report.software {
        out.push_str(&format!("- **Software**: `{sw}`\n"));
    }
    if let Some(user) = &report.effective_username {
        out.push_str(&format!("- **Effective Username**: `{user}`\n"));
    }
    if let Some(mapped) = report.mapped_address {
        let rtt = report
            .binding_rtt_ms
            .map(|ms| format!(" ({ms} ms)"))
            .unwrap_or_default();
        out.push_str(&format!("- **Mapped Address (srflx)**: `{mapped}`{rtt}\n"));
    }
    if let Some(relayed) = report.relayed_address {
        let rtt = report
            .allocate_rtt_ms
            .map(|ms| format!(" ({ms} ms)"))
            .unwrap_or_default();
        let life = report
            .lifetime_secs
            .map(|s| format!(", lifetime {s}s"))
            .unwrap_or_default();
        out.push_str(&format!(
            "- **Relayed Address (TURN)**: `{relayed}`{rtt}{life}\n"
        ));
    }
    out.push_str(&format!(
        "- **NAT Mapping**: {}\n",
        report.nat_mapping.label()
    ));
    if let Some(note) = &report.nat_note {
        out.push_str(&format!("  - {note}\n"));
    }
    if let Some(ok) = report.loopback_ok {
        let rtt = report
            .loopback_rtt_ms
            .map(|ms| format!(" ({ms} ms)"))
            .unwrap_or_default();
        out.push_str(&format!(
            "- **Relay Loopback**: {}{rtt}\n",
            if ok { "Verified" } else { "Failed / Blocked" }
        ));
    }

    if let Some(cert) = &report.tls_cert {
        out.push_str(&format!(
            "\n## TLS Certificate\n\n- **Subject**: `{}`\n- **Issuer**: `{}`\n- **SHA-256**: `{}`\n",
            cert.subject, cert.issuer, cert.sha256_fingerprint
        ));
    }

    if !report.steps.is_empty() {
        out.push_str(
            "\n## Probe Steps\n\n| Step | Status | Duration | Detail |\n|---|---|---:|---|\n",
        );
        for step in &report.steps {
            out.push_str(&format!(
                "| {} | {} | {} ms | {} |\n",
                step.name,
                step.status.label(),
                step.duration_ms,
                step.detail.replace('|', "\\|")
            ));
        }
    }

    if !report.candidates.is_empty() {
        out.push_str("\n## Gathered ICE Candidates\n\n");
        for cand in &report.candidates {
            if let Some(sdp) = cand.to_sdp_attribute() {
                out.push_str(&format!("- `{sdp}` ({})\n", cand.server));
            } else if let Some(err) = &cand.error {
                out.push_str(&format!("- `{}` failed: {err}\n", cand.server));
            }
        }
    }

    if !report.warnings.is_empty() {
        out.push_str("\n## Warnings\n\n");
        for w in &report.warnings {
            out.push_str(&format!("- {w}\n"));
        }
    }

    out
}

/// Format an equivalent `getcat-cli stun` command for the given draft.
pub fn format_cli_command(draft: &RequestDraft) -> String {
    let url = if draft.url.trim().is_empty() {
        "stun:stun.l.google.com:19302"
    } else {
        draft.url.trim()
    };
    let mut parts = vec![
        "getcat-cli".to_string(),
        "stun".to_string(),
        shell_quote(url),
    ];
    let st = &draft.stun_turn;
    match st.transport {
        StunTurnTransport::Auto => {}
        StunTurnTransport::Udp => parts.push("--transport udp".into()),
        StunTurnTransport::Tcp => parts.push("--transport tcp".into()),
        StunTurnTransport::Tls => parts.push("--transport tls".into()),
    }
    match st.auth_mode {
        StunTurnAuthMode::None => {}
        StunTurnAuthMode::Static => {
            parts.push("--auth static".into());
            if !st.username.is_empty() {
                parts.push(format!("--username {}", shell_quote(&st.username)));
            }
            if !st.credential.is_empty() {
                parts.push(format!("--credential {}", shell_quote(&st.credential)));
            }
        }
        StunTurnAuthMode::RestSecret => {
            parts.push("--auth rest".into());
            if !st.username.is_empty() {
                parts.push(format!("--username {}", shell_quote(&st.username)));
            }
            if !st.credential.is_empty() {
                parts.push(format!("--credential {}", shell_quote(&st.credential)));
            }
            if st.rest_ttl_secs != 3600 {
                parts.push(format!("--rest-ttl {}", st.rest_ttl_secs));
            }
        }
    }
    if st.timeout_ms != 5000 {
        parts.push(format!("--timeout {}", st.timeout_ms));
    }
    if !st.run_nat_mapping_check {
        parts.push("--no-nat-check".into());
    }
    if !st.run_relay_loopback {
        parts.push("--no-loopback".into());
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
