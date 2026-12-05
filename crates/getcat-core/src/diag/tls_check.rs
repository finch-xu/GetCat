//! Direct TLS capability matrix (TLS 1.2 / 1.3 / Post-Quantum / HTTP/2 / HTTP/3)
//! and full peer X.509 certificate chain inspection.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use rustls::pki_types::ServerName;
use x509_parser::prelude::FromDer;

use crate::http::{NoVerify, ProbeOutcome, ProbeReport, traced_provider};
use crate::tls::{self, CertificateInfo};

const TLS_PROBE_TIMEOUT: Duration = Duration::from_secs(5);
const H3_PROBE_TIMEOUT: Duration = Duration::from_secs(3);

/// One entry in the server's presented X.509 certificate chain.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CertChainEntry {
    /// Position in the chain (0 = leaf, 1+ = intermediate/root).
    pub depth: usize,
    pub info: CertificateInfo,
    /// Whole days remaining until `not_after` (negative when expired).
    pub days_remaining: Option<i64>,
}

/// Complete TLS / QUIC diagnostic result for a target `host:port`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TlsDiagReport {
    pub target: String,
    pub probe: ProbeReport,
    pub http3: ProbeOutcome,
    pub cert_chain: Vec<CertChainEntry>,
}

#[derive(Debug, Clone, Copy)]
enum Variant {
    Tls12,
    Tls13,
    PostQuantum,
    Http2,
}

/// Run concurrent TLS 1.2 / 1.3 / PQ / HTTP/2 / HTTP/3 probes and extract the peer cert chain.
pub async fn run_tls_check(host: &str, ip: IpAddr, port: u16) -> Option<TlsDiagReport> {
    let name = ServerName::try_from(host.to_string()).ok()?.to_owned();
    let addr = SocketAddr::new(ip, port);
    let target = format!("{host}:{port}");

    let (tls12, tls13, post_quantum, http2, http3, cert_chain) = tokio::join!(
        handshake(addr, name.clone(), Variant::Tls12),
        handshake(addr, name.clone(), Variant::Tls13),
        handshake(addr, name.clone(), Variant::PostQuantum),
        handshake(addr, name.clone(), Variant::Http2),
        probe_http3(addr, host),
        fetch_cert_chain(addr, name, host),
    );

    Some(TlsDiagReport {
        target: target.clone(),
        probe: ProbeReport {
            target,
            tls12,
            tls13,
            post_quantum,
            http2,
        },
        http3,
        cert_chain,
    })
}

fn build_client_config(variant: Variant) -> Result<rustls::ClientConfig, String> {
    let base = traced_provider(true);
    let provider = match variant {
        Variant::PostQuantum => Arc::new(rustls::crypto::CryptoProvider {
            kx_groups: vec![rustls::crypto::aws_lc_rs::kx_group::X25519MLKEM768],
            ..(*base).clone()
        }),
        _ => base,
    };
    let versions: &[&'static rustls::SupportedProtocolVersion] = match variant {
        Variant::Tls12 => &[&rustls::version::TLS12],
        Variant::Tls13 | Variant::PostQuantum => &[&rustls::version::TLS13],
        Variant::Http2 => &[&rustls::version::TLS13, &rustls::version::TLS12],
    };
    let mut cfg = rustls::ClientConfig::builder_with_provider(provider.clone())
        .with_protocol_versions(versions)
        .map_err(|e| e.to_string())?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(NoVerify(provider)))
        .with_no_client_auth();
    cfg.alpn_protocols = match variant {
        Variant::Http2 => vec![b"h2".to_vec()],
        _ => vec![b"h2".to_vec(), b"http/1.1".to_vec()],
    };
    cfg.resumption = rustls::client::Resumption::disabled();
    Ok(cfg)
}

async fn handshake(addr: SocketAddr, name: ServerName<'static>, variant: Variant) -> ProbeOutcome {
    let cfg = match build_client_config(variant) {
        Ok(c) => Arc::new(c),
        Err(e) => return ProbeOutcome::Failed(e),
    };
    let attempt = async {
        let tcp = tokio::net::TcpStream::connect(addr)
            .await
            .map_err(|e| (false, e.to_string()))?;
        let tls = tokio_rustls::TlsConnector::from(cfg)
            .connect(name, tcp)
            .await
            .map_err(|e| (true, e.to_string()))?;
        Ok::<_, (bool, String)>(tls)
    };
    match tokio::time::timeout(TLS_PROBE_TIMEOUT, attempt).await {
        Err(_) => ProbeOutcome::Failed("timed out".to_string()),
        Ok(Err((false, e))) => ProbeOutcome::Failed(e),
        Ok(Err((true, e))) => ProbeOutcome::Unsupported(e),
        Ok(Ok(stream)) => {
            let (_, conn) = stream.get_ref();
            let detail = match variant {
                Variant::Tls12 | Variant::Tls13 => conn
                    .negotiated_cipher_suite()
                    .map(|s| format!("{:?}", s.suite()))
                    .unwrap_or_default(),
                Variant::PostQuantum => conn
                    .negotiated_key_exchange_group()
                    .map(|g| format!("{:?}", g.name()))
                    .unwrap_or_default(),
                Variant::Http2 => {
                    if conn.alpn_protocol() != Some(b"h2") {
                        return ProbeOutcome::Unsupported("ALPN did not select h2".to_string());
                    }
                    "h2".to_string()
                }
            };
            ProbeOutcome::Supported(detail)
        }
    }
}

/// Probe UDP QUIC + HTTP/3 ALPN support directly using `quinn`.
async fn probe_http3(addr: SocketAddr, host: &str) -> ProbeOutcome {
    let base = traced_provider(true);
    let mut tls = match rustls::ClientConfig::builder_with_provider(base.clone())
        .with_protocol_versions(&[&rustls::version::TLS13])
    {
        Ok(b) => b
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(NoVerify(base)))
            .with_no_client_auth(),
        Err(e) => return ProbeOutcome::Failed(e.to_string()),
    };
    tls.alpn_protocols = vec![b"h3".to_vec()];
    tls.resumption = rustls::client::Resumption::disabled();

    let quic_tls = match quinn::crypto::rustls::QuicClientConfig::try_from(tls) {
        Ok(c) => c,
        Err(e) => return ProbeOutcome::Failed(e.to_string()),
    };
    let client_cfg = quinn::ClientConfig::new(Arc::new(quic_tls));
    let bind_addr: SocketAddr = if addr.is_ipv4() {
        SocketAddr::from((Ipv4Addr::UNSPECIFIED, 0))
    } else {
        SocketAddr::from((Ipv6Addr::UNSPECIFIED, 0))
    };
    let mut endpoint = match quinn::Endpoint::client(bind_addr) {
        Ok(ep) => ep,
        Err(e) => return ProbeOutcome::Failed(e.to_string()),
    };
    endpoint.set_default_client_config(client_cfg);

    let connecting = match endpoint.connect(addr, host) {
        Ok(c) => c,
        Err(e) => {
            endpoint.close(0u32.into(), b"err");
            return ProbeOutcome::Failed(e.to_string());
        }
    };
    let outcome = match tokio::time::timeout(H3_PROBE_TIMEOUT, connecting).await {
        Ok(Ok(conn)) => {
            conn.close(0u32.into(), b"done");
            ProbeOutcome::Supported("h3 (QUIC)".to_string())
        }
        Ok(Err(e)) => ProbeOutcome::Unsupported(e.to_string()),
        Err(_) => ProbeOutcome::Unsupported("QUIC handshake timed out".to_string()),
    };
    endpoint.close(0u32.into(), b"done");
    outcome
}

/// Connect once with TLS 1.3 + 1.2 and parse every certificate in the server's peer chain.
async fn fetch_cert_chain(
    addr: SocketAddr,
    name: ServerName<'static>,
    host: &str,
) -> Vec<CertChainEntry> {
    let base = traced_provider(true);
    let Ok(builder) = rustls::ClientConfig::builder_with_provider(base.clone())
        .with_protocol_versions(&[&rustls::version::TLS13, &rustls::version::TLS12])
    else {
        return Vec::new();
    };
    let mut cfg = builder
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(NoVerify(base)))
        .with_no_client_auth();
    cfg.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    cfg.resumption = rustls::client::Resumption::disabled();

    let attempt = async {
        let tcp = tokio::net::TcpStream::connect(addr).await.ok()?;
        let stream = tokio_rustls::TlsConnector::from(Arc::new(cfg))
            .connect(name, tcp)
            .await
            .ok()?;
        let (_, conn) = stream.get_ref();
        let certs = conn.peer_certificates()?;
        let now_ts = time::OffsetDateTime::now_utc().unix_timestamp();
        let mut chain = Vec::with_capacity(certs.len());
        for (depth, cert) in certs.iter().enumerate() {
            // Only the leaf certificate is checked against the target hostname.
            let check_host = if depth == 0 { host } else { "" };
            if let Some(info) = tls::inspect(cert.as_ref(), check_host) {
                let days_remaining =
                    x509_parser::certificate::X509Certificate::from_der(cert.as_ref())
                        .ok()
                        .map(|(_, parsed)| {
                            let not_after = parsed.validity().not_after.timestamp();
                            (not_after - now_ts).div_euclid(86_400)
                        });
                chain.push(CertChainEntry {
                    depth,
                    info,
                    days_remaining,
                });
            }
        }
        Some(chain)
    };

    tokio::time::timeout(TLS_PROBE_TIMEOUT, attempt)
        .await
        .ok()
        .flatten()
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;

    #[tokio::test]
    async fn tls_check_inspects_local_rustls_server_and_cert_chain() {
        let cert = rcgen::generate_simple_self_signed(vec!["localhost".into(), "127.0.0.1".into()])
            .unwrap();
        let cert_der = rustls::pki_types::CertificateDer::from(cert.cert.der().to_vec());
        let key_der =
            rustls::pki_types::PrivateKeyDer::try_from(cert.signing_key.serialize_der()).unwrap();

        let provider = traced_provider(true);
        let mut server_cfg = rustls::ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![cert_der], key_der)
            .unwrap();
        server_cfg.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
        let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(server_cfg));

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            for _ in 0..8 {
                if let Ok((stream, _)) = listener.accept().await {
                    let acceptor = acceptor.clone();
                    tokio::spawn(async move {
                        let _ = acceptor.accept(stream).await;
                    });
                }
            }
        });

        let report = run_tls_check("127.0.0.1", IpAddr::V4(Ipv4Addr::LOCALHOST), port)
            .await
            .expect("TLS report should succeed against local server");
        assert!(
            report.probe.tls13.is_supported(),
            "{:?}",
            report.probe.tls13
        );
        assert!(
            report.probe.tls12.is_supported(),
            "{:?}",
            report.probe.tls12
        );
        assert!(
            report.probe.http2.is_supported(),
            "{:?}",
            report.probe.http2
        );
        assert_eq!(report.cert_chain.len(), 1);
        assert_eq!(report.cert_chain[0].depth, 0);
        assert!(report.cert_chain[0].days_remaining.is_some());
    }
}
