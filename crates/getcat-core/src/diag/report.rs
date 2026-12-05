//! Export helpers for diagnostic Markdown reports and equivalent CLI commands.

use crate::model::{DiagIpFamily, DiagSettings};

use super::DiagSnapshot;
use super::target::IpClassTag;
use crate::http::ProbeOutcome;

/// Format a [`DiagSnapshot`] as a clean Markdown report suitable for tickets or chat.
pub fn format_report(snapshot: &DiagSnapshot) -> String {
    let mut out = String::new();
    let title = snapshot
        .target
        .as_ref()
        .map(|t| t.raw.as_str())
        .unwrap_or("Network Diagnostics");
    out.push_str(&format!("# Network Diagnostics: {title}\n\n"));

    if let Some(target) = &snapshot.target {
        out.push_str(&format!(
            "- **Host**: `{}` (port `{}`)\n",
            target.host, target.port
        ));
    }
    if let Some(ip) = snapshot.chosen_ip {
        out.push_str(&format!("- **Target IP**: `{ip}`\n"));
    }
    if let Some(egress) = &snapshot.egress {
        let proxy_label = if egress.proxy_active {
            egress
                .proxy_summary
                .as_deref()
                .unwrap_or("Proxy active")
                .to_string()
        } else {
            "Direct".to_string()
        };
        out.push_str(&format!("- **Proxy**: {proxy_label}\n"));
        if let Some(v4) = egress.local_ipv4 {
            out.push_str(&format!("- **Local IPv4**: `{v4}`\n"));
        }
        if let Some(v6) = egress.local_ipv6 {
            out.push_str(&format!("- **Local IPv6**: `{v6}`\n"));
        }
    }

    if let Some(reach) = &snapshot.reachability {
        out.push_str("\n## Reachability\n\n");
        for (label, summary) in [
            ("TCP IPv4", reach.tcp_v4.as_ref()),
            ("TCP IPv6", reach.tcp_v6.as_ref()),
            ("ICMP IPv4", reach.icmp_v4.as_ref()),
            ("ICMP IPv6", reach.icmp_v6.as_ref()),
        ] {
            if let Some(s) = summary {
                let stats = match (s.min_ms(), s.avg_ms(), s.max_ms()) {
                    (Some(min), Some(avg), Some(max)) => {
                        format!(
                            "{min:.1} / {avg:.1} / {max:.1} ms (loss {:.0}%)",
                            s.loss_pct()
                        )
                    }
                    _ => format!("unreachable (loss {:.0}%)", s.loss_pct()),
                };
                out.push_str(&format!("- **{label}** (`{}`): {stats}\n", s.ip));
            }
        }
    }

    if let Some(dns) = &snapshot.dns {
        out.push_str("\n## DNS\n\n");
        let sys_list: Vec<String> = dns.system_ips.iter().map(ToString::to_string).collect();
        out.push_str(&format!(
            "- **System DNS** ({:.1} ms): {}\n",
            dns.system_elapsed.as_secs_f64() * 1000.0,
            if sys_list.is_empty() {
                "—".to_string()
            } else {
                sys_list.join(", ")
            }
        ));
        if !dns.public_ips.is_empty() {
            let pub_list: Vec<String> = dns.public_ips.iter().map(ToString::to_string).collect();
            out.push_str(&format!(
                "- **Public DNS ({})**: {}\n",
                dns.public_dns_server,
                pub_list.join(", ")
            ));
        }
        if !dns.records.is_empty() {
            out.push_str("\n| Type | Name | Value | TTL |\n| --- | --- | --- | --- |\n");
            for rec in &dns.records {
                out.push_str(&format!(
                    "| {} | `{}` | `{}` | {}s |\n",
                    rec.record_type.label(),
                    rec.name,
                    rec.value,
                    rec.ttl
                ));
            }
        }
    }

    if let Some(tls) = &snapshot.tls {
        out.push_str("\n## TLS & Protocols\n\n");
        let fmt = |o: &ProbeOutcome| match o {
            ProbeOutcome::Supported(d) if !d.is_empty() => format!("Supported ({d})"),
            ProbeOutcome::Supported(_) => "Supported".to_string(),
            ProbeOutcome::Unsupported(_) => "Unsupported".to_string(),
            ProbeOutcome::Failed(e) => format!("Failed ({e})"),
        };
        out.push_str(&format!("- **TLS 1.2**: {}\n", fmt(&tls.probe.tls12)));
        out.push_str(&format!("- **TLS 1.3**: {}\n", fmt(&tls.probe.tls13)));
        out.push_str(&format!(
            "- **Post-Quantum**: {}\n",
            fmt(&tls.probe.post_quantum)
        ));
        out.push_str(&format!("- **HTTP/2**: {}\n", fmt(&tls.probe.http2)));
        out.push_str(&format!("- **HTTP/3 (QUIC)**: {}\n", fmt(&tls.http3)));
        for entry in &tls.cert_chain {
            let days = entry
                .days_remaining
                .map(|d| format!(" ({d} days left)"))
                .unwrap_or_default();
            out.push_str(&format!(
                "- **Cert #{}**: {} — Issuer: {} — Valid until {}{days}\n",
                entry.depth + 1,
                entry.info.subject,
                entry.info.issuer,
                entry.info.not_after
            ));
        }
    }

    if !snapshot.hops.is_empty() {
        out.push_str("\n## Traceroute\n\n");
        out.push_str("| # | Hop | Loss | Min / Avg / Max |\n| --- | --- | --- | --- |\n");
        for hop in snapshot.hops.values() {
            let node = if hop.ips.is_empty() {
                "*".to_string()
            } else {
                hop.ips
                    .iter()
                    .map(|ip| match hop.hostnames.get(ip) {
                        Some(name) => format!("{name} ({ip})"),
                        None => ip.to_string(),
                    })
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            let tag = match hop.ip_tag {
                Some(IpClassTag::PrivateLan) => " [LAN]",
                Some(IpClassTag::CarrierNatOrTun) => " [CGNAT/TUN]",
                Some(IpClassTag::FakeIp) => " [Fake-IP]",
                _ => "",
            };
            let rtt = match (hop.min_ms(), hop.avg_ms(), hop.max_ms()) {
                (Some(min), Some(avg), Some(max)) => format!("{min:.1} / {avg:.1} / {max:.1} ms"),
                _ => "*".to_string(),
            };
            out.push_str(&format!(
                "| {} | `{}{}` | {:.0}% | {} |\n",
                hop.ttl,
                node,
                tag,
                hop.loss_pct(),
                rtt
            ));
        }
    }

    out
}

/// Generate equivalent diagnostic shell commands for the CodeGen drawer.
pub fn format_cli_commands(raw_target: &str, settings: &DiagSettings, windows: bool) -> String {
    let target = super::parse_target(raw_target).ok();
    let host = target
        .as_ref()
        .map(|t| t.host.as_str())
        .unwrap_or("api.example.com");
    let port = target.as_ref().map(|t| t.port).unwrap_or(443);
    let max_hops = settings.max_hops.clamp(1, 64);

    if windows {
        let fam = match settings.ip_family {
            DiagIpFamily::Ipv4 => " -4",
            DiagIpFamily::Ipv6 => " -6",
            DiagIpFamily::Auto => "",
        };
        format!(
            "nslookup {host}\n\
             tracert -d -h {max_hops}{fam} {host}\n\
             curl.exe -Iv https://{host}:{port}/"
        )
    } else {
        let trace_cmd = match settings.ip_family {
            DiagIpFamily::Ipv6 => format!("traceroute6 -n -m {max_hops} {host}"),
            _ => format!("traceroute -n -m {max_hops} {host}"),
        };
        format!(
            "dig +noall +answer {host} A AAAA CNAME HTTPS\n\
             {trace_cmd}\n\
             curl -Iv https://{host}:{port}/"
        )
    }
}
