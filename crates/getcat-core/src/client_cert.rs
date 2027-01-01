//! mTLS 客户端证书：按主机选择身份。
//!
//! 设置里是一张「主机 → 证书」表；构建 client 时为每一条各建一组带身份的 client，发送时按
//! URL 的主机挑（精确匹配优先，其次 `*.example.com` 通配，最先配置的胜出）。证书文件在构建时
//! 读取——读不出来不会静默地不带证书发送，而是让匹配到这一条的请求报
//! [`RequestError::ClientCert`]。
//!
//! reqwest 的 rustls 后端只接受 PEM 身份，PKCS#12 在这里先解出私钥与证书链再转成 PEM。

use std::path::Path;

use url::Url;

use crate::http::{HttpClients, RequestError};
use crate::model::{ClientCert, ClientCertKind};

/// 主机名是否匹配一条证书配置的主机模式。`*.example.com` 匹配任意层级的子域名，但不匹配
/// `example.com` 本身；比较忽略大小写与末尾的点。
pub fn host_matches(pattern: &str, host: &str) -> bool {
    let pattern = pattern.trim().trim_end_matches('.').to_ascii_lowercase();
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    if pattern.is_empty() {
        return false;
    }
    match pattern.strip_prefix("*.") {
        Some(suffix) => host.len() > suffix.len() + 1 && host.ends_with(&format!(".{suffix}")),
        None => pattern == host,
    }
}

/// 读出一条配置的身份（PEM 证书链 + 私钥）。错误文案面向用户，带上文件路径。
pub fn load_identity_pem(cert: &ClientCert) -> Result<Vec<u8>, String> {
    let read = |path: &Path| {
        if path.as_os_str().is_empty() {
            return Err("no file selected".to_string());
        }
        std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))
    };
    match &cert.kind {
        ClientCertKind::Pem { cert, key } => {
            let mut pem = read(cert)?;
            if !pem.ends_with(b"\n") {
                pem.push(b'\n');
            }
            pem.extend(read(key)?);
            Ok(pem)
        }
        ClientCertKind::Pkcs12 { path, password } => {
            let data = read(path)?;
            let store = p12_keystore::KeyStore::from_pkcs12(
                &data,
                password,
                p12_keystore::Pkcs12ImportPolicy::Relaxed,
            )
            .map_err(|e| format!("{}: {e}", path.display()))?;
            let (_, chain) = store
                .private_key_chain()
                .ok_or_else(|| format!("{}: no private key found", path.display()))?;
            if chain.certs().is_empty() {
                return Err(format!("{}: no certificate found", path.display()));
            }
            let mut pem = String::new();
            for cert in chain.certs() {
                pem.push_str(&pem_block("CERTIFICATE", cert.as_der()));
            }
            pem.push_str(&pem_block("PRIVATE KEY", chain.key().as_der()));
            Ok(pem.into_bytes())
        }
    }
}

fn pem_block(label: &str, der: &[u8]) -> String {
    let b64 = crate::import::curl::base64(der);
    let mut out = format!("-----BEGIN {label}-----\n");
    for line in b64.as_bytes().chunks(64) {
        out.push_str(std::str::from_utf8(line).unwrap_or_default());
        out.push('\n');
    }
    out.push_str(&format!("-----END {label}-----\n"));
    out
}

/// 一条证书配置对应的 client 组；身份读不出来时保留错误，发送时再报。
struct CertClients {
    host: String,
    clients: Result<HttpClients, String>,
}

/// 默认 client 组 + 按主机的带身份 client 组。
#[derive(Clone)]
pub struct ClientSet {
    default: HttpClients,
    certs: std::sync::Arc<[CertClients]>,
}

impl ClientSet {
    pub fn new(
        default: HttpClients,
        certs: Vec<(String, Result<HttpClients, String>)>,
    ) -> ClientSet {
        ClientSet {
            default,
            certs: std::sync::Arc::from(
                certs
                    .into_iter()
                    .map(|(host, clients)| CertClients { host, clients })
                    .collect::<Vec<_>>(),
            ),
        }
    }

    /// 按 URL 的主机挑 client 组：精确匹配优先于通配；匹配到的证书读取失败时报错。
    pub fn select(&self, url: &Url) -> Result<&HttpClients, RequestError> {
        let host = url.host_str().unwrap_or_default();
        let host = host.trim_start_matches('[').trim_end_matches(']');
        let exact = self
            .certs
            .iter()
            .find(|c| !c.host.trim().starts_with("*.") && host_matches(&c.host, host));
        let chosen = exact.or_else(|| self.certs.iter().find(|c| host_matches(&c.host, host)));
        match chosen {
            None => Ok(&self.default),
            Some(c) => c
                .clients
                .as_ref()
                .map_err(|e| RequestError::ClientCert(format!("{} — {e}", c.host.trim()))),
        }
    }

    pub fn default_clients(&self) -> &HttpClients {
        &self.default
    }

    /// Clears the in-memory custom DNS cache across the default and all per-cert client groups.
    pub fn clear_dns_cache(&self) {
        self.default.clear_dns_cache();
        for cert in self.certs.iter() {
            if let Ok(clients) = &cert.clients {
                clients.clear_dns_cache();
            }
        }
    }
}

impl From<HttpClients> for ClientSet {
    fn from(default: HttpClients) -> Self {
        ClientSet::new(default, Vec::new())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::{build_client_set, execute, prepare};
    use crate::model::{HttpVersionPref, Method, RequestDraft, RequestSettings};
    use rcgen::{
        BasicConstraints, CertificateParams, DnType, ExtendedKeyUsagePurpose, IsCa, Issuer, KeyPair,
    };
    use std::path::PathBuf;
    use std::sync::Arc;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[test]
    fn host_patterns() {
        assert!(host_matches("api.example.com", "API.example.com"));
        assert!(host_matches("*.example.com", "a.example.com"));
        assert!(host_matches("*.example.com", "a.b.example.com"));
        assert!(!host_matches("*.example.com", "example.com"));
        assert!(!host_matches("*.example.com", "badexample.com"));
        assert!(!host_matches("example.com", "a.example.com"));
        assert!(!host_matches("", "example.com"));
    }

    struct Pki {
        ca_der: Vec<u8>,
        server_der: Vec<u8>,
        server_key_der: Vec<u8>,
        client_pem: String,
        client_der: Vec<u8>,
        client_key_pem: String,
        client_key_der: Vec<u8>,
    }

    fn pki() -> Pki {
        let ca_key = KeyPair::generate().unwrap();
        let mut ca_params = CertificateParams::new(Vec::<String>::new()).unwrap();
        ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        ca_params
            .distinguished_name
            .push(DnType::CommonName, "GetCat Test CA");
        let ca_cert = ca_params.self_signed(&ca_key).unwrap();
        let issuer = Issuer::new(ca_params, ca_key);

        let server_key = KeyPair::generate().unwrap();
        let server = CertificateParams::new(vec!["localhost".to_string()])
            .unwrap()
            .signed_by(&server_key, &issuer)
            .unwrap();

        let client_key = KeyPair::generate().unwrap();
        let mut client_params = CertificateParams::new(Vec::<String>::new()).unwrap();
        client_params
            .distinguished_name
            .push(DnType::CommonName, "getcat-client");
        client_params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ClientAuth];
        let client = client_params.signed_by(&client_key, &issuer).unwrap();
        Pki {
            ca_der: ca_cert.der().to_vec(),
            server_der: server.der().to_vec(),
            server_key_der: server_key.serialize_der(),
            client_pem: client.pem(),
            client_der: client.der().to_vec(),
            client_key_pem: client_key.serialize_pem(),
            client_key_der: client_key.serialize_der(),
        }
    }

    /// 只接受由测试 CA 签发的客户端证书的 HTTPS 服务器；返回端口与「握手成功次数」接收端。
    async fn mtls_server(pki: &Pki) -> (u16, tokio::sync::mpsc::UnboundedReceiver<()>) {
        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let mut roots = rustls::RootCertStore::empty();
        roots.add(pki.ca_der.clone().into()).unwrap();
        let verifier = rustls::server::WebPkiClientVerifier::builder_with_provider(
            Arc::new(roots),
            provider.clone(),
        )
        .build()
        .unwrap();
        let config = rustls::ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_client_cert_verifier(verifier)
            .with_single_cert(
                vec![pki.server_der.clone().into()],
                rustls::pki_types::PrivateKeyDer::Pkcs8(pki.server_key_der.clone().into()),
            )
            .unwrap();
        let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        tokio::spawn(async move {
            while let Ok((tcp, _)) = listener.accept().await {
                let acceptor = acceptor.clone();
                let tx = tx.clone();
                tokio::spawn(async move {
                    let Ok(mut tls) = acceptor.accept(tcp).await else {
                        return;
                    };
                    let _ = tx.send(());
                    let mut buf = [0u8; 4096];
                    let _ = tls.read(&mut buf).await;
                    let _ = tls
                        .write_all(
                            b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
                        )
                        .await;
                    let _ = tls.shutdown().await;
                });
            }
        });
        (port, rx)
    }

    fn settings(certs: Vec<ClientCert>) -> RequestSettings {
        RequestSettings {
            // 服务端证书由测试 CA 签发，不在系统信任链里
            verify_tls: false,
            client_certs: certs,
            ..RequestSettings::default()
        }
    }

    async fn get(set: &ClientSet, port: u16) -> Result<u16, RequestError> {
        let draft = RequestDraft {
            method: Method::Get,
            url: format!("https://localhost:{port}/"),
            ..Default::default()
        };
        let req = prepare(&draft)?;
        let client = set.select(&req.url)?.get(HttpVersionPref::Http1).clone();
        execute(&client, req, None).await.map(|r| r.meta.status)
    }

    fn write(dir: &tempfile::TempDir, name: &str, bytes: &[u8]) -> PathBuf {
        let path = dir.path().join(name);
        std::fs::write(&path, bytes).unwrap();
        path
    }

    #[tokio::test]
    async fn pem_identity_is_presented_to_matching_host_only() {
        let pki = pki();
        let (port, mut handshakes) = mtls_server(&pki).await;
        let dir = tempfile::tempdir().unwrap();
        let cert = write(&dir, "client.crt", pki.client_pem.as_bytes());
        let key = write(&dir, "client.key", pki.client_key_pem.as_bytes());
        let with_cert = build_client_set(
            &settings(vec![ClientCert {
                host: "localhost".into(),
                kind: ClientCertKind::Pem { cert, key },
            }]),
            None,
        );
        assert_eq!(get(&with_cert, port).await.unwrap(), 200);
        assert!(handshakes.try_recv().is_ok());

        // 证书配给了别的主机：不带证书，服务端拒绝握手
        let other_host = build_client_set(
            &settings(vec![ClientCert {
                host: "*.example.com".into(),
                kind: ClientCertKind::Pem {
                    cert: dir.path().join("client.crt"),
                    key: dir.path().join("client.key"),
                },
            }]),
            None,
        );
        assert!(get(&other_host, port).await.is_err());
        assert!(handshakes.try_recv().is_err(), "没有客户端证书不应握手成功");
    }

    #[tokio::test]
    async fn pkcs12_identity_works() {
        let pki = pki();
        let (port, _handshakes) = mtls_server(&pki).await;
        let mut store = p12_keystore::KeyStore::new();
        let chain = p12_keystore::PrivateKeyChain::new(
            vec![1u8; 20],
            p12_keystore::PrivateKey::from_der(&pki.client_key_der).unwrap(),
            [p12_keystore::Certificate::from_der(&pki.client_der).unwrap()],
        );
        store.add_entry(
            "client",
            p12_keystore::KeyStoreEntry::PrivateKeyChain(chain),
        );
        let p12 = store.writer("pw").write().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let path = write(&dir, "client.p12", &p12);
        let set = build_client_set(
            &settings(vec![ClientCert {
                host: "LOCALHOST".into(),
                kind: ClientCertKind::Pkcs12 {
                    path: path.clone(),
                    password: "pw".into(),
                },
            }]),
            None,
        );
        assert_eq!(get(&set, port).await.unwrap(), 200);

        let wrong_password = build_client_set(
            &settings(vec![ClientCert {
                host: "localhost".into(),
                kind: ClientCertKind::Pkcs12 {
                    path,
                    password: "nope".into(),
                },
            }]),
            None,
        );
        assert!(matches!(
            get(&wrong_password, port).await,
            Err(RequestError::ClientCert(_))
        ));
    }

    /// 证书文件读不出来：匹配到的请求明确报错，不会静默地不带证书发送。
    #[tokio::test]
    async fn unreadable_certificate_is_an_explicit_error() {
        let set = build_client_set(
            &settings(vec![ClientCert {
                host: "localhost".into(),
                kind: ClientCertKind::Pem {
                    cert: PathBuf::from("/definitely/missing.crt"),
                    key: PathBuf::from("/definitely/missing.key"),
                },
            }]),
            None,
        );
        let err = get(&set, 1).await.unwrap_err();
        let RequestError::ClientCert(message) = err else {
            panic!("{err:?}");
        };
        assert!(message.contains("missing.crt"), "{message}");
        // 不匹配的主机照常用默认 client
        let url = Url::parse("https://other.test/").unwrap();
        assert!(set.select(&url).is_ok());
    }

    #[test]
    fn exact_host_wins_over_wildcard() {
        let set = build_client_set(
            &settings(vec![
                ClientCert {
                    host: "*.example.com".into(),
                    kind: ClientCertKind::Pem {
                        cert: PathBuf::from("/missing/wild.crt"),
                        key: PathBuf::from("/missing/wild.key"),
                    },
                },
                ClientCert {
                    host: "api.example.com".into(),
                    kind: ClientCertKind::Pem {
                        cert: PathBuf::from("/missing/exact.crt"),
                        key: PathBuf::from("/missing/exact.key"),
                    },
                },
            ]),
            None,
        );
        let err = set
            .select(&Url::parse("https://api.example.com/").unwrap())
            .err()
            .unwrap();
        assert!(err.to_string().contains("exact.crt"), "{err}");
        let err = set
            .select(&Url::parse("https://www.example.com/").unwrap())
            .err()
            .unwrap();
        assert!(err.to_string().contains("wild.crt"), "{err}");
    }
}
