//! 发请求用的 rustls 配置：由我们自己构建，再交给 reqwest（`tls_backend_preconfigured`）。
//!
//! 自己构建有两个目的：
//! 1. 请求级的 TLS 选项（只用 1.2 / 只用 1.3、关闭后量子密钥交换）要落到 rustls 配置上；
//! 2. 包装 CryptoProvider 的随机数源、密钥交换组与 AEAD，把握手开始时刻、真实协商出的
//!    密钥交换组与加密套件记进当前请求的追踪（[`super::trace`]）。包装层只观察、原样转发，
//!    不改变任何密码学行为。
//!
//! 其余行为与 reqwest 自己构建时保持一致：校验开启时用平台根证书校验器，关闭时接受任何证书
//! （签名格式仍按算法校验）；ALPN 按 HTTP 版本偏好；客户端证书（mTLS）挂在配置上。

use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::cipher::{
    AeadKey, Iv, KeyBlockShape, MessageDecrypter, MessageEncrypter, Tls12AeadAlgorithm,
    Tls13AeadAlgorithm, UnsupportedOperationError,
};
use rustls::crypto::{
    ActiveKeyExchange, CompletedKeyExchange, CryptoProvider, GetRandomFailed, SecureRandom,
    SharedSecret, SupportedKxGroup,
};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime};
use rustls::{
    CipherSuite, CipherSuiteCommon, ConnectionTrafficSecrets, DigitallySignedStruct, NamedGroup,
    ProtocolVersion, RootCertStore, SignatureScheme, SupportedCipherSuite,
    SupportedProtocolVersion, Tls12CipherSuite, Tls13CipherSuite,
};

use super::trace;
use crate::client_cert;
use crate::model::{ClientCert, HttpVersionPref, TlsVersionPref};

/// 构建一份 rustls 客户端配置所需的全部选项。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TlsOptions {
    pub verify: bool,
    pub versions: TlsVersionPref,
    /// 是否提供后量子（ML-KEM 混合）密钥交换组
    pub post_quantum: bool,
    pub http: HttpVersionPref,
    /// Custom Root CA PEM certificate files trusted in addition to OS roots.
    pub custom_ca_certs: Vec<PathBuf>,
}

/// 带追踪包装的 CryptoProvider。`post_quantum = false` 时去掉所有 ML-KEM 组。
/// 包装对象需要 `'static`：每种组合只构建一次并常驻。
pub fn traced_provider(post_quantum: bool) -> Arc<CryptoProvider> {
    static WITH_PQ: OnceLock<Arc<CryptoProvider>> = OnceLock::new();
    static WITHOUT_PQ: OnceLock<Arc<CryptoProvider>> = OnceLock::new();
    let cell = if post_quantum { &WITH_PQ } else { &WITHOUT_PQ };
    cell.get_or_init(|| Arc::new(build_provider(post_quantum, false)))
        .clone()
}

/// HTTP/3（QUIC）用的 provider：除了记进任务级追踪，还把密钥交换组与套件写进 [`QUIC_SINK`]。
///
/// quinn 在自己的连接驱动任务里跑 rustls 握手，那里拿不到发请求任务的追踪上下文；
/// QUIC 也不走 TLS 记录层的 AEAD（包保护用 `quic::Algorithm`）。所以 QUIC 握手的参数
/// 改由这个进程级的槽位转交，握手本身由调用方串行（见 [`QUIC_SINK`]）。
pub(crate) fn quic_provider(post_quantum: bool) -> Arc<CryptoProvider> {
    static WITH_PQ: OnceLock<Arc<CryptoProvider>> = OnceLock::new();
    static WITHOUT_PQ: OnceLock<Arc<CryptoProvider>> = OnceLock::new();
    let cell = if post_quantum { &WITH_PQ } else { &WITHOUT_PQ };
    cell.get_or_init(|| Arc::new(build_provider(post_quantum, true)))
        .clone()
}

/// QUIC 握手参数的转交槽。调用方持 [`QuicSink::handshake`] 的锁完成一次握手，
/// 期间写进来的就是这次握手的参数。
///
/// 套件按「最后写入」取：初始密钥固定用 AES-128-GCM，其后的握手 / 1-RTT 密钥才是协商出的套件。
/// 别的连接恰在此时做密钥更新也会写一次——那也是 QUIC 的 TLS 1.3 套件，最坏只是套件名不准。
pub(crate) struct QuicSink {
    pub(crate) handshake: tokio::sync::Mutex<()>,
    group: std::sync::Mutex<Option<String>>,
    suite: std::sync::Mutex<Option<String>>,
}

pub(crate) static QUIC_SINK: QuicSink = QuicSink {
    handshake: tokio::sync::Mutex::const_new(()),
    group: std::sync::Mutex::new(None),
    suite: std::sync::Mutex::new(None),
};

impl QuicSink {
    /// 清空（握手开始前，持锁调用）。
    pub(crate) fn reset(&self) {
        *self.group.lock().unwrap_or_else(|e| e.into_inner()) = None;
        *self.suite.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    /// 取出 (密钥交换组, 套件)。
    pub(crate) fn take(&self) -> (Option<String>, Option<String>) {
        (
            self.group.lock().unwrap_or_else(|e| e.into_inner()).take(),
            self.suite.lock().unwrap_or_else(|e| e.into_inner()).take(),
        )
    }

    fn set_group(&self, name: String) {
        *self.group.lock().unwrap_or_else(|e| e.into_inner()) = Some(name);
    }

    fn set_suite(&self, name: String) {
        *self.suite.lock().unwrap_or_else(|e| e.into_inner()) = Some(name);
    }
}

fn note_group(quic: bool, name: String) {
    if quic {
        QUIC_SINK.set_group(name.clone());
    }
    trace::key_exchange(name);
}

fn build_provider(post_quantum: bool, quic: bool) -> CryptoProvider {
    let base = rustls::crypto::aws_lc_rs::default_provider();
    // rustls 不开 `prefer-post-quantum` feature 时把 X25519MLKEM768 排在最后：ClientHello 只为
    // 首选组带 key share，服务器于是选 X25519，实际上从不走后量子。这里显式把它提到最前，
    // 与 Chrome / Firefox 的默认一致；关闭后量子时则整个去掉 ML-KEM 组。
    let pq_first = rustls::crypto::aws_lc_rs::kx_group::X25519MLKEM768;
    let mut groups: Vec<&'static dyn SupportedKxGroup> = base
        .kx_groups
        .iter()
        .copied()
        .filter(|g| !trace::is_post_quantum_group(&group_name(g.name())))
        .collect();
    if post_quantum {
        groups.insert(0, pq_first);
    }
    let kx_groups = groups
        .into_iter()
        .map(|g| &*Box::leak(Box::new(TracedKx(g, quic))) as &'static dyn SupportedKxGroup)
        .collect();
    let cipher_suites = base
        .cipher_suites
        .iter()
        .map(|cs| trace_suite(*cs, quic))
        .collect();
    CryptoProvider {
        cipher_suites,
        kx_groups,
        secure_random: Box::leak(Box::new(TracedRandom(base.secure_random))),
        ..base
    }
}

/// 按选项构建 rustls 客户端配置。`identity_pem` 是客户端证书链 + 私钥（PEM）。
pub fn client_config(
    opts: &TlsOptions,
    identity_pem: Option<&[u8]>,
) -> Result<rustls::ClientConfig, String> {
    let h3 = opts.http == HttpVersionPref::Http3;
    let provider = if h3 {
        quic_provider(opts.post_quantum)
    } else {
        traced_provider(opts.post_quantum)
    };
    let versions: &[&'static SupportedProtocolVersion] = match opts.versions {
        // QUIC 只有 TLS 1.3
        _ if h3 && opts.versions == TlsVersionPref::Tls12 => {
            return Err("HTTP/3 requires TLS 1.3".to_string());
        }
        _ if h3 => &[&rustls::version::TLS13],
        TlsVersionPref::Auto => &[&rustls::version::TLS13, &rustls::version::TLS12],
        TlsVersionPref::Tls12 => &[&rustls::version::TLS12],
        TlsVersionPref::Tls13 => &[&rustls::version::TLS13],
    };
    let builder = rustls::ClientConfig::builder_with_provider(provider.clone())
        .with_protocol_versions(versions)
        .map_err(|e| e.to_string())?;
    let verifier = build_verifier(opts.verify, &opts.custom_ca_certs, provider)?;
    let builder = builder
        .dangerous()
        .with_custom_certificate_verifier(verifier);
    let mut config = match identity_pem {
        Some(pem) => {
            let (chain, key) = parse_identity(pem)?;
            builder
                .with_client_auth_cert(chain, key)
                .map_err(|e| e.to_string())?
        }
        None => builder.with_no_client_auth(),
    };
    config.alpn_protocols = match opts.http {
        HttpVersionPref::Auto => vec![b"h2".to_vec(), b"http/1.1".to_vec()],
        HttpVersionPref::Http1 => vec![b"http/1.1".to_vec()],
        HttpVersionPref::Http2 => vec![b"h2".to_vec()],
        HttpVersionPref::Http3 => vec![b"h3".to_vec()],
    };
    Ok(config)
}

/// Builds a non-traced `rustls::ClientConfig` using the workspace `aws-lc-rs` crypto provider
/// and platform verifier (or skip-verify), with optional ALPN protocols (e.g. `b"h2"` for gRPC).
pub(crate) fn plain_rustls_config(
    verify: bool,
    alpn: &[&[u8]],
) -> Result<Arc<rustls::ClientConfig>, String> {
    plain_rustls_config_with(verify, alpn, &[], None)
}

/// Builds a non-traced `rustls::ClientConfig` supporting custom Root CA PEMs and optional mTLS
/// client identity PEM. Shared across WebSocket, GraphQL subscriptions, gRPC, and MQTT.
pub(crate) fn plain_rustls_config_with(
    verify: bool,
    alpn: &[&[u8]],
    custom_ca_certs: &[PathBuf],
    identity_pem: Option<&[u8]>,
) -> Result<Arc<rustls::ClientConfig>, String> {
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let builder = rustls::ClientConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()
        .map_err(|e| e.to_string())?;
    let verifier = build_verifier(verify, custom_ca_certs, provider)?;
    let builder = builder
        .dangerous()
        .with_custom_certificate_verifier(verifier);
    let mut config = match identity_pem {
        Some(pem) => {
            let (chain, key) = parse_identity(pem)?;
            builder
                .with_client_auth_cert(chain, key)
                .map_err(|e| e.to_string())?
        }
        None => builder.with_no_client_auth(),
    };
    if !alpn.is_empty() {
        config.alpn_protocols = alpn.iter().map(|p| p.to_vec()).collect();
    }
    Ok(Arc::new(config))
}

/// Selects and loads the host-matched mTLS client certificate (exact host match wins over wildcard).
pub(crate) fn select_client_identity(
    host: &str,
    client_certs: &[ClientCert],
) -> Result<Option<Vec<u8>>, String> {
    let host = host.trim().trim_start_matches('[').trim_end_matches(']');
    if host.is_empty() || client_certs.is_empty() {
        return Ok(None);
    }
    let exact = client_certs.iter().find(|c| {
        let pattern = c.host.trim();
        !pattern.is_empty()
            && !pattern.starts_with("*.")
            && client_cert::host_matches(pattern, host)
    });
    let chosen = exact.or_else(|| {
        client_certs
            .iter()
            .find(|c| !c.host.trim().is_empty() && client_cert::host_matches(&c.host, host))
    });
    match chosen {
        None => Ok(None),
        Some(cert) => client_cert::load_identity_pem(cert)
            .map(Some)
            .map_err(|e| format!("client certificate ({}) — {e}", cert.host.trim())),
    }
}

/// Loads one or more PEM files into a `RootCertStore`. Fails with a descriptive error if any
/// configured file cannot be read, contains invalid PEM, or has zero certificates.
pub(crate) fn load_custom_root_store(paths: &[PathBuf]) -> Result<Option<RootCertStore>, String> {
    if paths.is_empty() {
        return Ok(None);
    }
    let mut store = RootCertStore::empty();
    for path in paths {
        if path.as_os_str().is_empty() {
            return Err("custom CA certificate path is empty".to_string());
        }
        let bytes = std::fs::read(path)
            .map_err(|e| format!("failed to read custom CA '{}': {e}", path.display()))?;
        let certs = CertificateDer::pem_slice_iter(&bytes)
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("failed to parse custom CA PEM '{}': {e}", path.display()))?;
        if certs.is_empty() {
            return Err(format!(
                "custom CA '{}' contains no PEM certificates",
                path.display()
            ));
        }
        for cert in certs {
            store.add(cert).map_err(|e| {
                format!("invalid certificate in custom CA '{}': {e}", path.display())
            })?;
        }
    }
    Ok(Some(store))
}

fn build_verifier(
    verify: bool,
    custom_ca_certs: &[PathBuf],
    provider: Arc<CryptoProvider>,
) -> Result<Arc<dyn ServerCertVerifier>, String> {
    if !verify {
        return Ok(Arc::new(NoVerify(provider)));
    }
    let platform = Arc::new(
        rustls_platform_verifier::Verifier::new(provider.clone()).map_err(|e| e.to_string())?,
    );
    let Some(custom_store) = load_custom_root_store(custom_ca_certs)? else {
        return Ok(platform);
    };
    let custom = rustls::client::WebPkiServerVerifier::builder_with_provider(
        Arc::new(custom_store),
        provider,
    )
    .build()
    .map_err(|e| format!("failed to build custom CA verifier: {e}"))?;
    Ok(Arc::new(CompositeCertVerifier { custom, platform }))
}

/// Trusts both user-supplied custom Root CA PEMs (via `WebPkiServerVerifier`) and the OS trust
/// store (via `rustls-platform-verifier`).
#[derive(Debug)]
struct CompositeCertVerifier {
    custom: Arc<dyn ServerCertVerifier>,
    platform: Arc<rustls_platform_verifier::Verifier>,
}

impl ServerCertVerifier for CompositeCertVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        match self.custom.verify_server_cert(
            end_entity,
            intermediates,
            server_name,
            ocsp_response,
            now,
        ) {
            Ok(verified) => Ok(verified),
            Err(custom_err) => match self.platform.verify_server_cert(
                end_entity,
                intermediates,
                server_name,
                ocsp_response,
                now,
            ) {
                Ok(verified) => Ok(verified),
                Err(platform_err) => {
                    if matches!(
                        custom_err,
                        rustls::Error::InvalidCertificate(rustls::CertificateError::UnknownIssuer)
                    ) {
                        Err(platform_err)
                    } else {
                        Err(custom_err)
                    }
                }
            },
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.custom.verify_tls12_signature(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.custom.verify_tls13_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.custom.supported_verify_schemes()
    }
}

/// PEM（证书链 + 私钥，顺序不限）拆成 rustls 要的形状。
pub fn parse_identity(
    pem: &[u8],
) -> Result<(Vec<CertificateDer<'static>>, PrivateKeyDer<'static>), String> {
    let chain = CertificateDer::pem_slice_iter(pem)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("invalid certificate PEM: {e}"))?;
    if chain.is_empty() {
        return Err("no certificate found in PEM".to_string());
    }
    let key =
        PrivateKeyDer::from_pem_slice(pem).map_err(|e| format!("invalid private key: {e}"))?;
    Ok((chain, key))
}

/// 关闭证书校验时用：接受任何证书，握手签名仍按算法校验（防止明显损坏的握手被当成成功）。
#[derive(Debug)]
pub(crate) struct NoVerify(pub(crate) Arc<CryptoProvider>);

impl rustls::client::danger::ServerCertVerifier for NoVerify {
    fn verify_server_cert(
        &self,
        _end_entity: &rustls::pki_types::CertificateDer<'_>,
        _intermediates: &[rustls::pki_types::CertificateDer<'_>],
        _server_name: &rustls::pki_types::ServerName<'_>,
        _ocsp_response: &[u8],
        _now: rustls::pki_types::UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        Ok(rustls::client::danger::ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &rustls::pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.0.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &rustls::pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.0.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

// ---------------------------------------------------------------------------
// 追踪包装：只观察、原样转发
// ---------------------------------------------------------------------------

fn group_name(g: NamedGroup) -> String {
    format!("{g:?}")
}

fn suite_name(s: CipherSuite) -> String {
    format!("{s:?}")
}

/// 随机数源：rustls 生成 ClientHello 的 client random 时第一次取随机数，以此作为 TLS 握手的起点。
#[derive(Debug)]
struct TracedRandom(&'static dyn SecureRandom);

impl SecureRandom for TracedRandom {
    fn fill(&self, buf: &mut [u8]) -> Result<(), GetRandomFailed> {
        trace::tls_start();
        self.0.fill(buf)
    }

    fn fips(&self) -> bool {
        self.0.fips()
    }
}

#[derive(Debug)]
struct TracedKx(&'static dyn SupportedKxGroup, bool);

impl SupportedKxGroup for TracedKx {
    fn start(&self) -> Result<Box<dyn ActiveKeyExchange>, rustls::Error> {
        trace::tls_start();
        let inner = self.0.start()?;
        Ok(Box::new(TracedActive {
            inner,
            name: self.0.name(),
            quic: self.1,
        }))
    }

    fn start_and_complete(
        &self,
        peer_pub_key: &[u8],
    ) -> Result<CompletedKeyExchange, rustls::Error> {
        self.0.start_and_complete(peer_pub_key)
    }

    fn ffdhe_group(&self) -> Option<rustls::ffdhe_groups::FfdheGroup<'static>> {
        self.0.ffdhe_group()
    }

    fn name(&self) -> NamedGroup {
        self.0.name()
    }

    fn fips(&self) -> bool {
        self.0.fips()
    }

    fn usable_for_version(&self, version: ProtocolVersion) -> bool {
        self.0.usable_for_version(version)
    }
}

struct TracedActive {
    inner: Box<dyn ActiveKeyExchange>,
    name: NamedGroup,
    quic: bool,
}

impl ActiveKeyExchange for TracedActive {
    fn complete(self: Box<Self>, peer_pub_key: &[u8]) -> Result<SharedSecret, rustls::Error> {
        note_group(self.quic, group_name(self.name));
        self.inner.complete(peer_pub_key)
    }

    fn complete_for_tls_version(
        self: Box<Self>,
        peer_pub_key: &[u8],
        tls_version: &SupportedProtocolVersion,
    ) -> Result<SharedSecret, rustls::Error> {
        note_group(self.quic, group_name(self.name));
        self.inner
            .complete_for_tls_version(peer_pub_key, tls_version)
    }

    fn hybrid_component(&self) -> Option<(NamedGroup, &[u8])> {
        self.inner.hybrid_component()
    }

    /// 服务器选了混合组里的经典分量（如 X25519）：记经典组的名字，这次没有用上后量子。
    fn complete_hybrid_component(
        self: Box<Self>,
        peer_pub_key: &[u8],
    ) -> Result<SharedSecret, rustls::Error> {
        if let Some((classical, _)) = self.inner.hybrid_component() {
            note_group(self.quic, group_name(classical));
        }
        self.inner.complete_hybrid_component(peer_pub_key)
    }

    fn pub_key(&self) -> &[u8] {
        self.inner.pub_key()
    }

    fn ffdhe_group(&self) -> Option<rustls::ffdhe_groups::FfdheGroup<'static>> {
        self.inner.ffdhe_group()
    }

    fn group(&self) -> NamedGroup {
        self.inner.group()
    }
}

fn trace_suite(cs: SupportedCipherSuite, quic: bool) -> SupportedCipherSuite {
    match cs {
        SupportedCipherSuite::Tls13(s) => {
            let aead: &'static dyn Tls13AeadAlgorithm = Box::leak(Box::new(TracedAead13 {
                inner: s.aead_alg,
                suite: s.common.suite,
            }));
            SupportedCipherSuite::Tls13(Box::leak(Box::new(Tls13CipherSuite {
                common: common(&s.common),
                hkdf_provider: s.hkdf_provider,
                aead_alg: aead,
                // QUIC 的包保护走这里而不是上面的 AEAD：装载包密钥时记下套件
                quic: match s.quic {
                    Some(inner) if quic => Some(Box::leak(Box::new(TracedQuic {
                        inner,
                        suite: s.common.suite,
                    }))),
                    other => other,
                },
            })))
        }
        SupportedCipherSuite::Tls12(s) => {
            let aead: &'static dyn Tls12AeadAlgorithm = Box::leak(Box::new(TracedAead12 {
                inner: s.aead_alg,
                suite: s.common.suite,
            }));
            SupportedCipherSuite::Tls12(Box::leak(Box::new(Tls12CipherSuite {
                common: common(&s.common),
                prf_provider: s.prf_provider,
                kx: s.kx,
                sign: s.sign,
                aead_alg: aead,
            })))
        }
    }
}

fn common(c: &CipherSuiteCommon) -> CipherSuiteCommon {
    CipherSuiteCommon {
        suite: c.suite,
        hash_provider: c.hash_provider,
        confidentiality_limit: c.confidentiality_limit,
    }
}

/// TLS 1.3 AEAD：装载加密密钥时记下套件。
struct TracedAead13 {
    inner: &'static dyn Tls13AeadAlgorithm,
    suite: CipherSuite,
}

impl Tls13AeadAlgorithm for TracedAead13 {
    fn encrypter(&self, key: AeadKey, iv: Iv) -> Box<dyn MessageEncrypter> {
        trace::cipher_suite(suite_name(self.suite), true);
        self.inner.encrypter(key, iv)
    }

    fn decrypter(&self, key: AeadKey, iv: Iv) -> Box<dyn MessageDecrypter> {
        self.inner.decrypter(key, iv)
    }

    fn key_len(&self) -> usize {
        self.inner.key_len()
    }

    fn extract_keys(
        &self,
        key: AeadKey,
        iv: Iv,
    ) -> Result<ConnectionTrafficSecrets, UnsupportedOperationError> {
        self.inner.extract_keys(key, iv)
    }

    fn fips(&self) -> bool {
        self.inner.fips()
    }
}

/// TLS 1.2 AEAD：同上。
struct TracedAead12 {
    inner: &'static dyn Tls12AeadAlgorithm,
    suite: CipherSuite,
}

impl Tls12AeadAlgorithm for TracedAead12 {
    fn encrypter(&self, key: AeadKey, iv: &[u8], extra: &[u8]) -> Box<dyn MessageEncrypter> {
        trace::cipher_suite(suite_name(self.suite), false);
        self.inner.encrypter(key, iv, extra)
    }

    fn decrypter(&self, key: AeadKey, iv: &[u8]) -> Box<dyn MessageDecrypter> {
        self.inner.decrypter(key, iv)
    }

    fn key_block_shape(&self) -> KeyBlockShape {
        self.inner.key_block_shape()
    }

    fn extract_keys(
        &self,
        key: AeadKey,
        iv: &[u8],
        explicit: &[u8],
    ) -> Result<ConnectionTrafficSecrets, UnsupportedOperationError> {
        self.inner.extract_keys(key, iv, explicit)
    }

    fn fips(&self) -> bool {
        self.inner.fips()
    }
}

/// QUIC 包保护算法：装载包密钥时把套件写进 [`QUIC_SINK`]（最后一次写入的是协商出的套件）。
struct TracedQuic {
    inner: &'static dyn rustls::quic::Algorithm,
    suite: CipherSuite,
}

impl rustls::quic::Algorithm for TracedQuic {
    fn packet_key(&self, key: AeadKey, iv: Iv) -> Box<dyn rustls::quic::PacketKey> {
        QUIC_SINK.set_suite(suite_name(self.suite));
        self.inner.packet_key(key, iv)
    }

    fn header_protection_key(&self, key: AeadKey) -> Box<dyn rustls::quic::HeaderProtectionKey> {
        self.inner.header_protection_key(key)
    }

    fn aead_key_len(&self) -> usize {
        self.inner.aead_key_len()
    }

    fn fips(&self) -> bool {
        self.inner.fips()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provider_keeps_or_drops_post_quantum_groups() {
        let names = |p: &CryptoProvider| -> Vec<String> {
            p.kx_groups.iter().map(|g| group_name(g.name())).collect()
        };
        let with = traced_provider(true);
        let without = traced_provider(false);
        // 后量子混合组排第一，ClientHello 才会为它带 key share
        assert_eq!(names(&with)[0], "X25519MLKEM768");
        assert!(
            !names(&without)
                .iter()
                .any(|n| trace::is_post_quantum_group(n))
        );
        // 经典组都还在
        assert!(names(&without).iter().any(|n| n == "X25519"));
        // 套件没少
        let base = rustls::crypto::aws_lc_rs::default_provider();
        assert_eq!(with.cipher_suites.len(), base.cipher_suites.len());
        // 同一组合只构建一次
        assert!(Arc::ptr_eq(&with, &traced_provider(true)));
    }
}
