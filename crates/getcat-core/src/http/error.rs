//! 请求错误分类：把 reqwest 的错误链映射成用户可理解的类别。
//!
//! `Display` 是英文的技术文案（日志与测试用）；界面上的种类标签与说明由 app 层按变体翻译。

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RequestError {
    #[error("URL must not be empty")]
    EmptyUrl,
    #[error("Invalid URL: {0}")]
    InvalidUrl(String),
    #[error("Invalid header: {0}")]
    InvalidHeader(String),
    #[error("{0}")]
    Unsupported(String),
    #[error("DNS lookup failed: {0}")]
    Dns(String),
    #[error("Connection refused: {0}")]
    ConnectionRefused(String),
    #[error("TLS error: {0}")]
    Tls(String),
    #[error("Connection timed out")]
    Timeout,
    #[error("Couldn't write temp file: {0}")]
    Spill(String),
    #[error("Couldn't read file: {0}")]
    FileBody(String),
    #[error("GraphQL variables must be a JSON object: {0}")]
    InvalidGraphQlVariables(String),
    #[error("Cancelled")]
    Cancelled,
    #[error("Client certificate: {0}")]
    ClientCert(String),
    #[error("OAuth 2.0: {0}")]
    OAuth(#[from] crate::auth::oauth2::OAuthError),
    #[error("Pre-request script error: {0}")]
    PreScript(String),
    #[error("Network error: {0}")]
    Other(String),
}

/// 完整错误链（含顶层）——只用于展示文本。
fn error_chain(e: &dyn std::error::Error) -> String {
    let mut parts = vec![e.to_string()];
    parts.extend(source_parts(e));
    parts.join(": ")
}

/// 仅 source 链，**不含**顶层 `e.to_string()`——用于关键词分类。
/// reqwest 会把 ` for url (<url>)` 拼进顶层文本，若拿它做关键词匹配，
/// 请求 `https://dns.google/resolve` 会被误判成 DNS 失败、
/// `http://localhost:1/tls-status` 会被误判成 TLS 错误。
fn source_chain(e: &dyn std::error::Error) -> String {
    source_parts(e).join(": ")
}

fn source_parts(e: &dyn std::error::Error) -> Vec<String> {
    let mut parts = Vec::new();
    let mut cur = e.source();
    while let Some(s) = cur {
        parts.push(s.to_string());
        cur = s.source();
    }
    parts
}

fn has_io_error_kind(e: &dyn std::error::Error, kind: std::io::ErrorKind) -> bool {
    let mut cur = e.source();
    while let Some(s) = cur {
        if let Some(io_err) = s.downcast_ref::<std::io::Error>()
            && io_err.kind() == kind
        {
            return true;
        }
        cur = s.source();
    }
    false
}

fn classify_connect_error(e: &dyn std::error::Error, chain: String) -> RequestError {
    let lower = source_chain(e).to_ascii_lowercase();
    // "fatal alert" is a TLS alert (protocol/cipher mismatch, etc.) whose rustls text omits "tls".
    if lower.contains("certificate")
        || lower.contains("tls")
        || lower.contains("handshake")
        || lower.contains("alert")
    {
        return RequestError::Tls(chain);
    }
    if lower.contains("dns")
        || lower.contains("lookup")
        || lower.contains("resolve")
        || lower.contains("nodename")
        || lower.contains("name or service not known")
    {
        return RequestError::Dns(chain);
    }
    // Check structured `io::ErrorKind` first so localized OS error messages (e.g. Chinese
    // Windows Winsock error 10061) are still classified as ConnectionRefused.
    if has_io_error_kind(e, std::io::ErrorKind::ConnectionRefused) || lower.contains("refused") {
        return RequestError::ConnectionRefused(chain);
    }
    RequestError::Other(chain)
}

impl From<reqwest::Error> for RequestError {
    fn from(e: reqwest::Error) -> Self {
        if e.is_timeout() {
            return RequestError::Timeout;
        }
        let chain = error_chain(&e);
        // Only classify Dns/Tls/ConnectionRefused for connect-stage failures, inspecting sources.
        if e.is_connect() {
            return classify_connect_error(&e, chain);
        }
        RequestError::Other(chain)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fmt;

    #[derive(Debug)]
    struct Wrapper {
        msg: &'static str,
        source: Box<dyn std::error::Error + Send + Sync>,
    }

    impl fmt::Display for Wrapper {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str(self.msg)
        }
    }

    impl std::error::Error for Wrapper {
        fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
            Some(self.source.as_ref())
        }
    }

    #[test]
    fn localized_windows_connection_refused_is_classified_by_io_error_kind() {
        // Mirrors non-English Windows FormatMessage output for WSAECONNREFUSED (os error 10061),
        // which does not contain the English word "refused".
        let io_err = std::io::Error::new(
            std::io::ErrorKind::ConnectionRefused,
            "由于目标计算机积极拒绝，无法连接。 (os error 10061)",
        );
        let connect_err = Wrapper {
            msg: "tcp connect error",
            source: Box::new(io_err),
        };
        let top = Wrapper {
            msg: "error sending request for url (http://127.0.0.1:59999/)",
            source: Box::new(connect_err),
        };

        let classified = classify_connect_error(&top, error_chain(&top));
        assert!(
            matches!(classified, RequestError::ConnectionRefused(_)),
            "expected ConnectionRefused, got {classified:?}"
        );
    }
}
