//! 连接安全检测（请求选项里的「连接安全检测」）：对目标主机额外握手几次，探测它支持什么。
//!
//! 每一项都是一次独立的 TLS 握手（不发 HTTP 请求），只提供被测的那一种能力：
//! - TLS 1.2 / TLS 1.3：只提供该版本；
//! - 后量子：只提供 X25519MLKEM768 一个密钥交换组，服务器不支持就会握手失败；
//! - HTTP/2：ALPN 只提供 h2，看服务器是否选中。
//!
//! 探测不校验证书（问的是「支持什么」，证书问题在「证书」一节单独体检），也不带客户端证书。
//! 走代理的请求不探测：探测是直连，代理环境下直连要么不通，要么绕开了用户以为在走的代理。

use std::sync::Arc;
use std::time::Duration;

use rustls::pki_types::ServerName;
use url::Url;

use super::tls_config::{NoVerify, traced_provider};
use crate::model::{ProxyMode, ProxySettings};

/// 单次握手的超时。
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(8);

/// 一项探测的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProbeOutcome {
    /// 支持；附带协商到的细节（套件 / 密钥交换组 / ALPN）
    Supported(String),
    /// 握手被拒（服务器不支持）；附带原因
    Unsupported(String),
    /// 网络错误、超时等，无法判断
    Failed(String),
}

impl ProbeOutcome {
    pub fn is_supported(&self) -> bool {
        matches!(self, ProbeOutcome::Supported(_))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbeReport {
    /// host:port
    pub target: String,
    pub tls12: ProbeOutcome,
    pub tls13: ProbeOutcome,
    pub post_quantum: ProbeOutcome,
    pub http2: ProbeOutcome,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ProbeError {
    #[error("only https URLs can be probed")]
    NotHttps,
    #[error("the request goes through a proxy; probing would bypass it")]
    Proxied,
    #[error("invalid host: {0}")]
    InvalidHost(String),
}

/// 这个 URL 在当前代理设置下会不会直连（只有直连才探测）。与 reqwest 的判定同源（hyper-util 的 matcher）。
pub fn goes_direct(url: &Url, proxy: &ProxySettings) -> bool {
    let Ok(uri) = url.as_str().parse::<http::Uri>() else {
        return false;
    };
    let matcher = match proxy.mode {
        ProxyMode::None => return true,
        ProxyMode::System => hyper_util::client::proxy::matcher::Matcher::from_system(),
        ProxyMode::Manual => hyper_util::client::proxy::matcher::Matcher::builder()
            .all(proxy.url.trim().to_string())
            .no(proxy.no_proxy.trim().to_string())
            .build_lossy(),
    };
    matcher.intercept(&uri).is_none()
}

/// 对 `url` 的主机跑全部探测（并发）。
pub async fn probe(url: &Url, proxy: &ProxySettings) -> Result<ProbeReport, ProbeError> {
    if url.scheme() != "https" {
        return Err(ProbeError::NotHttps);
    }
    if !goes_direct(url, proxy) {
        return Err(ProbeError::Proxied);
    }
    let host = url
        .host_str()
        .ok_or_else(|| ProbeError::InvalidHost(url.to_string()))?
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_string();
    let port = url.port_or_known_default().unwrap_or(443);
    let name = ServerName::try_from(host.clone())
        .map_err(|_| ProbeError::InvalidHost(host.clone()))?
        .to_owned();
    let target = format!("{host}:{port}");

    let tls12 = probe_tls_variant(
        (host.as_str(), port),
        name.clone(),
        ProbeVariant::Tls12,
        PROBE_TIMEOUT,
    );
    let tls13 = probe_tls_variant(
        (host.as_str(), port),
        name.clone(),
        ProbeVariant::Tls13,
        PROBE_TIMEOUT,
    );
    let pq = probe_tls_variant(
        (host.as_str(), port),
        name.clone(),
        ProbeVariant::PostQuantum,
        PROBE_TIMEOUT,
    );
    let h2 = probe_tls_variant(
        (host.as_str(), port),
        name,
        ProbeVariant::Http2,
        PROBE_TIMEOUT,
    );
    let (tls12, tls13, post_quantum, http2) = tokio::join!(tls12, tls13, pq, h2);
    Ok(ProbeReport {
        target,
        tls12,
        tls13,
        post_quantum,
        http2,
    })
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum ProbeVariant {
    Tls12,
    Tls13,
    PostQuantum,
    Http2,
}

fn config(variant: ProbeVariant) -> Result<rustls::ClientConfig, String> {
    let base = traced_provider(true);
    let provider = match variant {
        ProbeVariant::PostQuantum => Arc::new(rustls::crypto::CryptoProvider {
            kx_groups: vec![rustls::crypto::aws_lc_rs::kx_group::X25519MLKEM768],
            ..(*base).clone()
        }),
        _ => base,
    };
    let versions: &[&'static rustls::SupportedProtocolVersion] = match variant {
        ProbeVariant::Tls12 => &[&rustls::version::TLS12],
        ProbeVariant::Tls13 | ProbeVariant::PostQuantum => &[&rustls::version::TLS13],
        ProbeVariant::Http2 => &[&rustls::version::TLS13, &rustls::version::TLS12],
    };
    let mut config = rustls::ClientConfig::builder_with_provider(provider.clone())
        .with_protocol_versions(versions)
        .map_err(|e| e.to_string())?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(NoVerify(provider)))
        .with_no_client_auth();
    config.alpn_protocols = match variant {
        ProbeVariant::Http2 => vec![b"h2".to_vec()],
        _ => vec![b"h2".to_vec(), b"http/1.1".to_vec()],
    };
    // 每项探测都要完整握手，不能用上一项留下的会话恢复
    config.resumption = rustls::client::Resumption::disabled();
    Ok(config)
}

pub(crate) async fn probe_tls_variant(
    target: impl tokio::net::ToSocketAddrs,
    name: ServerName<'static>,
    variant: ProbeVariant,
    timeout: Duration,
) -> ProbeOutcome {
    let config = match config(variant) {
        Ok(c) => Arc::new(c),
        Err(e) => return ProbeOutcome::Failed(e),
    };
    let attempt = async {
        let tcp = tokio::net::TcpStream::connect(target)
            .await
            .map_err(|e| (false, e.to_string()))?;
        let tls = tokio_rustls::TlsConnector::from(config)
            .connect(name, tcp)
            .await
            .map_err(|e| (true, e.to_string()))?;
        Ok::<_, (bool, String)>(tls)
    };
    match tokio::time::timeout(timeout, attempt).await {
        Err(_) => ProbeOutcome::Failed("timed out".to_string()),
        // TCP 都连不上：判断不了支不支持
        Ok(Err((false, e))) => ProbeOutcome::Failed(e),
        // 握手阶段被拒：服务器不支持这一项
        Ok(Err((true, e))) => ProbeOutcome::Unsupported(e),
        Ok(Ok(stream)) => {
            let (_, conn) = stream.get_ref();
            let detail = match variant {
                ProbeVariant::Tls12 | ProbeVariant::Tls13 => conn
                    .negotiated_cipher_suite()
                    .map(|s| format!("{:?}", s.suite()))
                    .unwrap_or_default(),
                ProbeVariant::PostQuantum => conn
                    .negotiated_key_exchange_group()
                    .map(|g| format!("{:?}", g.name()))
                    .unwrap_or_default(),
                ProbeVariant::Http2 => {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_direct_connections_are_probed() {
        let url = Url::parse("https://api.example.com/").unwrap();
        let none = ProxySettings {
            mode: ProxyMode::None,
            ..Default::default()
        };
        assert!(goes_direct(&url, &none));
        let manual = ProxySettings {
            mode: ProxyMode::Manual,
            url: "http://127.0.0.1:8888".into(),
            no_proxy: String::new(),
        };
        assert!(!goes_direct(&url, &manual));
        let excepted = ProxySettings {
            no_proxy: "example.com".into(),
            ..manual
        };
        assert!(goes_direct(&url, &excepted));
    }

    #[tokio::test]
    async fn plain_http_is_rejected() {
        let url = Url::parse("http://example.com/").unwrap();
        let none = ProxySettings {
            mode: ProxyMode::None,
            ..Default::default()
        };
        assert_eq!(probe(&url, &none).await, Err(ProbeError::NotHttps));
    }
}
