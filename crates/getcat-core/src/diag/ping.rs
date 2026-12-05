//! Dual-stack TCP connect latency and unprivileged ICMP echo probes.

use std::net::{IpAddr, SocketAddr};
use std::time::{Duration, Instant};

use tokio::net::TcpStream;

use super::trace;

/// Aggregated latency and loss statistics for a series of reachability probes.
#[derive(Debug, Clone, PartialEq)]
pub struct PingSummary {
    pub ip: IpAddr,
    pub sent: u8,
    pub received: u8,
    pub rtts_ms: Vec<f64>,
    pub last_error: Option<String>,
}

impl PingSummary {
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

    pub fn max_ms(&self) -> Option<f64> {
        self.rtts_ms.iter().copied().max_by(|a, b| a.total_cmp(b))
    }

    pub fn avg_ms(&self) -> Option<f64> {
        if self.rtts_ms.is_empty() {
            return None;
        }
        Some(self.rtts_ms.iter().sum::<f64>() / self.rtts_ms.len() as f64)
    }

    /// Mean absolute difference between consecutive samples.
    pub fn jitter_ms(&self) -> Option<f64> {
        if self.rtts_ms.len() < 2 {
            return None;
        }
        let sum: f64 = self.rtts_ms.windows(2).map(|w| (w[1] - w[0]).abs()).sum();
        Some(sum / (self.rtts_ms.len() - 1) as f64)
    }
}

/// Dual-stack TCP and ICMP reachability results.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ReachabilityReport {
    pub port: u16,
    pub tcp_v4: Option<PingSummary>,
    pub tcp_v6: Option<PingSummary>,
    pub icmp_v4: Option<PingSummary>,
    pub icmp_v6: Option<PingSummary>,
}

impl ReachabilityReport {
    /// Best (lowest average) TCP RTT across IPv4 and IPv6.
    pub fn best_tcp(&self) -> Option<&PingSummary> {
        [self.tcp_v4.as_ref(), self.tcp_v6.as_ref()]
            .into_iter()
            .flatten()
            .filter(|s| s.received > 0)
            .min_by(|a, b| {
                a.avg_ms()
                    .unwrap_or(f64::MAX)
                    .total_cmp(&b.avg_ms().unwrap_or(f64::MAX))
            })
    }

    /// Best (lowest average) ICMP RTT across IPv4 and IPv6.
    pub fn best_icmp(&self) -> Option<&PingSummary> {
        [self.icmp_v4.as_ref(), self.icmp_v6.as_ref()]
            .into_iter()
            .flatten()
            .filter(|s| s.received > 0)
            .min_by(|a, b| {
                a.avg_ms()
                    .unwrap_or(f64::MAX)
                    .total_cmp(&b.avg_ms().unwrap_or(f64::MAX))
            })
    }
}

/// Measure TCP three-way handshake latency to `(ip, port)` across `rounds` attempts.
pub async fn tcp_ping(ip: IpAddr, port: u16, rounds: u8, timeout: Duration) -> PingSummary {
    let rounds = rounds.clamp(1, 10);
    let addr = SocketAddr::new(ip, port);
    let mut rtts_ms = Vec::with_capacity(rounds as usize);
    let mut last_error = None;

    for i in 0..rounds {
        if i > 0 {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let started = Instant::now();
        match tokio::time::timeout(timeout, TcpStream::connect(addr)).await {
            Ok(Ok(_stream)) => {
                rtts_ms.push(started.elapsed().as_secs_f64() * 1000.0);
            }
            Ok(Err(e)) => {
                last_error = Some(e.to_string());
            }
            Err(_) => {
                last_error = Some("timed out".to_string());
            }
        }
    }

    PingSummary {
        ip,
        sent: rounds,
        received: rtts_ms.len() as u8,
        rtts_ms,
        last_error,
    }
}

/// Measure unprivileged ICMP echo latency to `ip` across `rounds` attempts.
/// Returns `None` if the OS disallows unprivileged ICMP echo sockets.
pub async fn icmp_ping(ip: IpAddr, rounds: u8, timeout: Duration) -> Option<PingSummary> {
    trace::icmp_echo_ping(ip, rounds.clamp(1, 10), timeout).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;
    use tokio::net::TcpListener;

    #[tokio::test]
    async fn tcp_ping_measures_local_listener_rtt() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            for _ in 0..3 {
                let _ = listener.accept().await;
            }
        });

        let summary = tcp_ping(
            IpAddr::V4(Ipv4Addr::LOCALHOST),
            port,
            3,
            Duration::from_secs(1),
        )
        .await;
        assert_eq!(summary.sent, 3);
        assert_eq!(summary.received, 3);
        assert_eq!(summary.loss_pct(), 0.0);
        assert!(summary.avg_ms().is_some());
        assert!(summary.min_ms().unwrap() <= summary.max_ms().unwrap());
        assert!(summary.jitter_ms().is_some());
    }
}
