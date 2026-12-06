//! Headless network diagnostics engine: egress/proxy check, deep DNS, dual-stack reachability,
//! TLS/QUIC capability & certificate chain inspection, and cross-platform unprivileged traceroute.

pub mod dns;
pub mod ping;
pub mod report;
pub mod target;
pub mod tls_check;
pub mod trace;

use std::collections::{BTreeMap, HashSet};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::Duration;

use tokio::sync::mpsc;

use crate::model::{DiagIpFamily, DiagSettings, ProxySettings};
use crate::tls::CertWarning;

pub use dns::{DnsRecord, DnsRecordType, DnsReport};
pub use ping::{PingSummary, ReachabilityReport};
pub use report::{format_cli_commands, format_report};
pub use target::{DiagTarget, EgressInfo, IpClassTag, classify_ip, parse_target};
pub use tls_check::{CertChainEntry, TlsDiagReport};
pub use trace::HopStat;

/// Errors raised when validating or starting a network diagnostics run.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DiagError {
    #[error("Enter an IP address, domain, or URL to diagnose")]
    EmptyTarget,
    #[error("Invalid target: {0}")]
    InvalidTarget(String),
    #[error("DNS resolution failed: {0}")]
    DnsFailed(String),
    #[error("No address matched the selected IP family")]
    NoMatchingIpFamily,
    #[error("Diagnostics background task panicked: {0}")]
    Panicked(String),
}

/// Actionable findings derived from a [`DiagSnapshot`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiagWarning {
    /// Target resolved into RFC 2544 (`198.18.0.0/15`), commonly Clash/Surge TUN Fake-IP.
    FakeIpDetected(IpAddr),
    /// Target resolved into CGNAT / Tailscale / WireGuard virtual address space (`100.64.0.0/10`).
    CgnatOrTunDetected(IpAddr),
    /// System DNS returned different addresses from the comparison public DNS server.
    DnsMismatch {
        system: Vec<IpAddr>,
        public: Vec<IpAddr>,
    },
    /// Domain exposes AAAA records and IPv4 connects, but IPv6 TCP fails.
    Ipv6Unreachable,
    /// Leaf TLS certificate triggered a security warning.
    CertIssue(CertWarning),
    /// Intermediate hop shows high loss while the destination reached 0% loss (router ICMP rate limiting).
    IntermediateRateLimited,
}

/// Complete mutable snapshot updated incrementally as streaming [`DiagEvent`]s arrive.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct DiagSnapshot {
    pub target: Option<DiagTarget>,
    pub chosen_ip: Option<IpAddr>,
    pub egress: Option<EgressInfo>,
    pub dns: Option<DnsReport>,
    pub reachability: Option<ReachabilityReport>,
    pub tls: Option<TlsDiagReport>,
    pub hops: BTreeMap<u8, HopStat>,
    pub trace_total_hops: u8,
    pub trace_reached: bool,
    pub trace_finished: bool,
    pub trace_note: Option<String>,
    pub warnings: Vec<DiagWarning>,
}

impl DiagSnapshot {
    /// Apply one streamed event and recompute diagnostic warnings.
    pub fn apply(&mut self, event: DiagEvent) {
        match event {
            DiagEvent::TargetResolved {
                target,
                egress,
                dns,
                chosen_ip,
            } => {
                self.target = Some(*target);
                self.egress = Some(*egress);
                self.dns = Some(*dns);
                self.chosen_ip = chosen_ip;
            }
            DiagEvent::DnsUpdated(dns) => {
                self.dns = Some(*dns);
            }
            DiagEvent::ReachabilityUpdated(reach) => {
                self.reachability = Some(*reach);
            }
            DiagEvent::TlsUpdated(tls) => {
                self.tls = Some(*tls);
            }
            DiagEvent::HopProbe {
                ttl,
                addr,
                rtt,
                reached_dest,
            } => {
                self.hops
                    .entry(ttl)
                    .or_insert_with(|| HopStat::new(ttl))
                    .record_probe(addr, rtt, reached_dest);
            }
            DiagEvent::HopPtr { ip, hostname } => {
                for hop in self.hops.values_mut() {
                    if hop.ips.contains(&ip) {
                        hop.hostnames.insert(ip, hostname.clone());
                    }
                }
            }
            DiagEvent::TraceFinished {
                total_hops,
                reached,
                note,
            } => {
                self.trace_total_hops = total_hops;
                self.trace_reached = reached;
                self.trace_finished = true;
                self.trace_note = note;
            }
            DiagEvent::Finished | DiagEvent::Failed(_) => {}
        }
        self.warnings = compute_warnings(self);
    }
}

/// Incremental progress events emitted by [`run`].
#[derive(Debug, Clone)]
pub enum DiagEvent {
    TargetResolved {
        target: Box<DiagTarget>,
        egress: Box<EgressInfo>,
        dns: Box<DnsReport>,
        chosen_ip: Option<IpAddr>,
    },
    DnsUpdated(Box<DnsReport>),
    ReachabilityUpdated(Box<ReachabilityReport>),
    TlsUpdated(Box<TlsDiagReport>),
    HopProbe {
        ttl: u8,
        addr: Option<IpAddr>,
        rtt: Option<Duration>,
        reached_dest: bool,
    },
    HopPtr {
        ip: IpAddr,
        hostname: String,
    },
    TraceFinished {
        total_hops: u8,
        reached: bool,
        note: Option<String>,
    },
    Finished,
    Failed(DiagError),
}

/// Derive high-signal warnings from the current diagnostic snapshot.
pub fn compute_warnings(snap: &DiagSnapshot) -> Vec<DiagWarning> {
    let mut warnings = Vec::new();

    if let Some(ip) = snap.chosen_ip {
        match classify_ip(ip) {
            IpClassTag::FakeIp => warnings.push(DiagWarning::FakeIpDetected(ip)),
            IpClassTag::CarrierNatOrTun => warnings.push(DiagWarning::CgnatOrTunDetected(ip)),
            _ => {}
        }
    }

    if let Some(dns) = &snap.dns
        && !dns.system_ips.is_empty()
        && !dns.public_ips.is_empty()
    {
        let has_overlap = dns.system_ips.iter().any(|ip| dns.public_ips.contains(ip));
        let sys_private_or_fake = dns.system_ips.iter().any(|&ip| {
            matches!(
                classify_ip(ip),
                IpClassTag::FakeIp | IpClassTag::PrivateLan | IpClassTag::CarrierNatOrTun
            )
        });
        let pub_public = dns
            .public_ips
            .iter()
            .any(|&ip| classify_ip(ip) == IpClassTag::Public);
        // Only flag mismatch when system DNS resolves to private/Fake-IP while public DNS resolves
        // publicly (avoids false positives on geo-steered CDN anycast pools).
        if !has_overlap && sys_private_or_fake && pub_public {
            warnings.push(DiagWarning::DnsMismatch {
                system: dns.system_ips.clone(),
                public: dns.public_ips.clone(),
            });
        }
    }

    if let Some(reach) = &snap.reachability
        && let (Some(v4), Some(v6)) = (&reach.tcp_v4, &reach.tcp_v6)
        && v4.received > 0
        && v6.received == 0
    {
        warnings.push(DiagWarning::Ipv6Unreachable);
    }

    if let Some(tls) = &snap.tls
        && let Some(leaf) = tls.cert_chain.first()
    {
        for &w in &leaf.info.warnings {
            warnings.push(DiagWarning::CertIssue(w));
        }
    }

    if snap.trace_finished && snap.trace_reached {
        let dest_zero_loss = snap
            .hops
            .values()
            .find(|h| h.reached_dest)
            .is_some_and(|h| h.received > 0 && h.loss_pct() < 1.0);
        let has_high_mid_loss = snap
            .hops
            .values()
            .any(|h| !h.reached_dest && h.sent > 0 && h.loss_pct() >= 50.0);
        if dest_zero_loss && has_high_mid_loss {
            warnings.push(DiagWarning::IntermediateRateLimited);
        }
    }

    warnings
}

fn select_ip(ips: &[IpAddr], family: DiagIpFamily) -> Option<IpAddr> {
    match family {
        DiagIpFamily::Ipv4 => ips.iter().copied().find(IpAddr::is_ipv4),
        DiagIpFamily::Ipv6 => ips.iter().copied().find(IpAddr::is_ipv6),
        DiagIpFamily::Auto => ips
            .iter()
            .copied()
            .find(IpAddr::is_ipv4)
            .or_else(|| ips.first().copied()),
    }
}

/// Run the full diagnostic suite concurrently, streaming [`DiagEvent`]s to `tx`.
pub async fn run(
    raw_target: String,
    settings: DiagSettings,
    proxy: ProxySettings,
    tx: mpsc::Sender<DiagEvent>,
) {
    let target = match parse_target(&raw_target) {
        Ok(t) => t,
        Err(e) => {
            let _ = tx.send(DiagEvent::Failed(e)).await;
            return;
        }
    };

    let (system_ips, system_elapsed, system_error) = if let Some(ip) = target.ip_literal {
        (vec![ip], Duration::ZERO, None)
    } else {
        dns::lookup_system(&target.host, target.port).await
    };

    let v4_dest: Option<Ipv4Addr> = system_ips.iter().find_map(|ip| match ip {
        IpAddr::V4(v4) => Some(*v4),
        IpAddr::V6(_) => None,
    });
    let v6_dest: Option<Ipv6Addr> = system_ips.iter().find_map(|ip| match ip {
        IpAddr::V6(v6) => Some(*v6),
        IpAddr::V4(_) => None,
    });

    let chosen_ip = select_ip(&system_ips, settings.ip_family);
    let egress = target::probe_egress(
        v4_dest,
        v6_dest,
        target.port,
        &target.url_for_proxy,
        &proxy,
        chosen_ip,
    );

    let initial_dns = DnsReport {
        system_ips: system_ips.clone(),
        system_elapsed,
        system_error: system_error.clone(),
        public_dns_server: settings.public_dns.clone(),
        ..Default::default()
    };

    let _ = tx
        .send(DiagEvent::TargetResolved {
            target: Box::new(target.clone()),
            egress: Box::new(egress),
            dns: Box::new(initial_dns.clone()),
            chosen_ip,
        })
        .await;

    // Deep DNS records + public DNS comparison run even if system DNS failed so the user can see
    // whether public DNS resolves the domain.
    let dns_task = {
        let tx = tx.clone();
        let host = target.host.clone();
        let ip_literal = target.ip_literal;
        let resolve_ptr = settings.resolve_ptr;
        async move {
            let enriched =
                dns::enrich_dns_report(initial_dns, &host, ip_literal, resolve_ptr).await;
            let _ = tx.send(DiagEvent::DnsUpdated(Box::new(enriched))).await;
        }
    };

    let Some(primary_ip) = chosen_ip else {
        dns_task.await;
        let err = if let Some(msg) = system_error {
            DiagError::DnsFailed(msg)
        } else {
            DiagError::NoMatchingIpFamily
        };
        let _ = tx.send(DiagEvent::Failed(err)).await;
        return;
    };

    let reach_task = {
        let tx = tx.clone();
        let port = target.port;
        async move {
            let tcp_timeout = Duration::from_millis(2000);
            let icmp_timeout = Duration::from_millis(1200);
            let (tcp_v4, tcp_v6, icmp_v4, icmp_v6) = tokio::join!(
                async {
                    match v4_dest {
                        Some(ip) => {
                            Some(ping::tcp_ping(IpAddr::V4(ip), port, 3, tcp_timeout).await)
                        }
                        None => None,
                    }
                },
                async {
                    match v6_dest {
                        Some(ip) => {
                            Some(ping::tcp_ping(IpAddr::V6(ip), port, 3, tcp_timeout).await)
                        }
                        None => None,
                    }
                },
                async {
                    match v4_dest {
                        Some(ip) => ping::icmp_ping(IpAddr::V4(ip), 3, icmp_timeout).await,
                        None => None,
                    }
                },
                async {
                    match v6_dest {
                        Some(ip) => ping::icmp_ping(IpAddr::V6(ip), 3, icmp_timeout).await,
                        None => None,
                    }
                },
            );
            let _ = tx
                .send(DiagEvent::ReachabilityUpdated(Box::new(
                    ReachabilityReport {
                        port,
                        tcp_v4,
                        tcp_v6,
                        icmp_v4,
                        icmp_v6,
                    },
                )))
                .await;
        }
    };

    let tls_task = {
        let tx = tx.clone();
        let host = target.host.clone();
        let port = target.port;
        let run_tls = target.tls_candidate;
        Box::pin(async move {
            if run_tls && let Some(report) = tls_check::run_tls_check(&host, primary_ip, port).await
            {
                let _ = tx.send(DiagEvent::TlsUpdated(Box::new(report))).await;
            }
        })
    };

    let trace_task = {
        let tx = tx.clone();
        let max_hops = settings.max_hops;
        let probes_per_hop = settings.probes_per_hop;
        let resolve_ptr = settings.resolve_ptr;
        let ptr_fallback: Option<SocketAddr> = settings
            .public_dns
            .trim()
            .parse::<IpAddr>()
            .ok()
            .map(|ip| SocketAddr::new(ip, 53));
        async move {
            let (hop_tx, mut hop_rx) = mpsc::channel::<DiagEvent>(128);
            let trace_fut = trace::run_traceroute(
                primary_ip,
                max_hops,
                probes_per_hop,
                Duration::from_millis(1000),
                hop_tx,
            );
            let forward_fut = async {
                let mut seen_ptr = HashSet::new();
                let mut ptr_tasks = Vec::new();
                let ptr_server = resolve_ptr
                    .then(|| {
                        dns::system_nameservers()
                            .into_iter()
                            .next()
                            .map(|s| SocketAddr::new(s, 53))
                            .or(ptr_fallback)
                    })
                    .flatten();
                while let Some(ev) = hop_rx.recv().await {
                    if let DiagEvent::HopProbe { addr: Some(ip), .. } = &ev
                        && resolve_ptr
                        && seen_ptr.insert(*ip)
                    {
                        let ip = *ip;
                        let ptr_tx = tx.clone();
                        ptr_tasks.push(tokio::spawn(async move {
                            if let Some(hostname) = dns::lookup_ptr(ip, ptr_server).await {
                                let _ = ptr_tx.send(DiagEvent::HopPtr { ip, hostname }).await;
                            }
                        }));
                    }
                    let _ = tx.send(ev).await;
                }
                for h in ptr_tasks {
                    let _ = h.await;
                }
            };
            let ((total_hops, reached, note), _) = tokio::join!(trace_fut, forward_fut);
            let _ = tx
                .send(DiagEvent::TraceFinished {
                    total_hops,
                    reached,
                    note,
                })
                .await;
        }
    };

    tokio::join!(dns_task, reach_task, tls_task, trace_task);
    let _ = tx.send(DiagEvent::Finished).await;
}

/// Panic-safe entrypoint for background UI tasks: catches any unwind inside [`run`] and surfaces
/// it as [`DiagEvent::Failed`] instead of crashing the host application.
pub async fn run_guarded(
    raw_target: String,
    settings: DiagSettings,
    proxy: ProxySettings,
    tx: mpsc::Sender<DiagEvent>,
) {
    use futures::FutureExt;
    use std::panic::AssertUnwindSafe;

    let err_tx = tx.clone();
    if let Err(payload) =
        Box::pin(AssertUnwindSafe(run(raw_target, settings, proxy, tx)).catch_unwind()).await
    {
        let msg = payload
            .downcast_ref::<&str>()
            .map(|s| (*s).to_string())
            .or_else(|| payload.downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "unexpected panic".to_string());
        let _ = err_tx
            .send(DiagEvent::Failed(DiagError::Panicked(msg)))
            .await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;

    #[test]
    fn computes_fake_ip_and_rate_limit_warnings() {
        let mut snap = DiagSnapshot {
            chosen_ip: Some(IpAddr::V4(Ipv4Addr::new(198, 18, 0, 5))),
            dns: Some(DnsReport {
                system_ips: vec![IpAddr::V4(Ipv4Addr::new(198, 18, 0, 5))],
                public_ips: vec![IpAddr::V4(Ipv4Addr::new(1, 1, 1, 1))],
                public_dns_server: "1.1.1.1".into(),
                ..Default::default()
            }),
            trace_finished: true,
            trace_reached: true,
            ..Default::default()
        };
        let mut mid = HopStat::new(2);
        mid.record_probe(None, None, false);
        mid.record_probe(None, None, false);
        let mut end = HopStat::new(3);
        end.record_probe(
            Some(IpAddr::V4(Ipv4Addr::new(198, 18, 0, 5))),
            Some(Duration::from_millis(5)),
            true,
        );
        snap.hops.insert(2, mid);
        snap.hops.insert(3, end);

        let warnings = compute_warnings(&snap);
        assert!(
            warnings
                .iter()
                .any(|w| matches!(w, DiagWarning::FakeIpDetected(_)))
        );
        assert!(
            warnings
                .iter()
                .any(|w| matches!(w, DiagWarning::DnsMismatch { .. }))
        );
        assert!(
            warnings
                .iter()
                .any(|w| matches!(w, DiagWarning::IntermediateRateLimited))
        );
    }

    #[tokio::test]
    async fn full_diagnostics_run_against_loopback_hits_no_external_network() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            for _ in 0..4 {
                let _ = listener.accept().await;
            }
        });

        let (tx, mut rx) = mpsc::channel(64);
        run(
            format!("http://127.0.0.1:{port}/health"),
            DiagSettings::default(),
            ProxySettings::default(),
            tx,
        )
        .await;

        let mut snap = DiagSnapshot::default();
        let mut finished = false;
        while let Some(ev) = rx.recv().await {
            if matches!(ev, DiagEvent::Finished) {
                finished = true;
            }
            snap.apply(ev);
        }
        assert!(finished);
        assert_eq!(snap.chosen_ip, Some(IpAddr::V4(Ipv4Addr::LOCALHOST)));
        assert!(snap.trace_reached);
        assert_eq!(snap.hops.len(), 1);
        assert!(
            snap.reachability
                .as_ref()
                .and_then(|r| r.tcp_v4.as_ref())
                .unwrap()
                .received
                == 3
        );
        let md = format_report(&snap);
        assert!(md.contains("127.0.0.1"));
    }
}
