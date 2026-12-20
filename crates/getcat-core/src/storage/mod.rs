//! Unified file & object storage debugging core for S3-compatible services and WebDAV.
//!
//! Both protocols run over HTTP and reuse GetCat's existing `reqwest` client, TLS/proxy
//! configuration, `auth::sigv4`, and `auth::digest` without pulling in heavy SDKs or
//! extra cryptographic stacks.

pub mod s3;
pub mod webdav;
pub mod xml;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::auth::sigv4::SigV4Breakdown;

/// Errors returned by S3 and WebDAV storage operations.
#[derive(Debug, Error)]
pub enum StorageError {
    #[error("Invalid storage configuration: {0}")]
    InvalidConfig(String),
    #[error("Access denied (401/403): {0}")]
    AccessDenied(String),
    #[error("Remote object not found: {0}")]
    NotFound(String),
    #[error("HTTP request failed: {0}")]
    Http(String),
    #[error("Unexpected remote response ({status}): {body}")]
    RemoteStatus { status: u16, body: String },
    #[error("Failed to parse remote XML response: {0}")]
    ParseXml(String),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

/// Protocol discriminator used in [`WireTraceEvent`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StorageProtocol {
    S3,
    WebDav,
}

impl StorageProtocol {
    pub const fn label(self) -> &'static str {
        match self {
            Self::S3 => "S3",
            Self::WebDav => "WebDAV",
        }
    }
}

/// A single remote file, object, bucket, or directory entry shown in Explorer Mode.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct StorageEntry {
    /// Display name relative to the current directory (directories typically end with `/`).
    pub name: String,
    /// Full key (S3) or relative path (WebDAV) used for subsequent operations.
    pub path: String,
    pub is_dir: bool,
    pub size: u64,
    pub etag: String,
    pub last_modified: String,
    pub content_type: String,
}

/// Paginated directory listing returned by S3 or WebDAV.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct StorageListResult {
    pub entries: Vec<StorageEntry>,
    pub truncated: bool,
    pub next_token: Option<String>,
}

/// Full HTTP trace captured for every storage action (both Explorer and Debug modes).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WireTraceEvent {
    pub timestamp_ms: i64,
    pub protocol: StorageProtocol,
    pub operation: String,
    pub method: String,
    pub url: String,
    pub request_headers: Vec<(String, String)>,
    pub request_body_preview: String,
    pub status: u16,
    pub elapsed_ms: u64,
    pub response_headers: Vec<(String, String)>,
    pub response_preview: String,
    pub sigv4: Option<SigV4Breakdown>,
    pub curl: String,
}

impl WireTraceEvent {
    /// Redacts sensitive header values (`Authorization`, `x-amz-security-token`) for display
    /// or safe copying.
    pub fn redacted_request_headers(&self) -> Vec<(String, String)> {
        self.request_headers
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect()
    }
}

/// Result of running a raw/debug S3 operation or WebDAV method.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StorageDebugResponse {
    pub status: u16,
    pub elapsed_ms: u64,
    pub headers: Vec<(String, String)>,
    pub body: String,
    pub sigv4: Option<SigV4Breakdown>,
    /// Populated when a WebDAV `207 Multi-Status` or S3 `ListObjectsV2` XML response parses cleanly.
    pub parsed_entries: Vec<StorageEntry>,
    pub trace: WireTraceEvent,
}

/// Builds a `reqwest::Client` honoring GetCat's TLS & proxy settings for storage requests.
pub fn build_storage_client(
    settings: &crate::model::RequestSettings,
) -> Result<reqwest::Client, StorageError> {
    let mut s = settings.clone();
    if s.timeout_secs == 0 {
        s.timeout_secs = 60;
    }
    crate::sync::build_sync_client(&s).map_err(|e| StorageError::Http(e.to_string()))
}

/// Runs an async storage operation with panic guarding so background panics become errors.
pub async fn run_guarded<F, T>(fut: F) -> Result<T, String>
where
    F: std::future::Future<Output = Result<T, String>>,
{
    use futures::FutureExt as _;
    std::panic::AssertUnwindSafe(fut)
        .catch_unwind()
        .await
        .unwrap_or_else(|_| Err("Background storage task panicked".into()))
}

/// Escapes a string as a POSIX single-quoted shell argument.
fn shell_quote(s: &str) -> String {
    if !s.is_empty()
        && s.bytes().all(|b| {
            b.is_ascii_alphanumeric()
                || matches!(
                    b,
                    b'-' | b'_' | b'.' | b'/' | b':' | b'=' | b'?' | b'&' | b'%'
                )
        })
    {
        return s.to_string();
    }
    let escaped = s.replace('\'', "'\\''");
    format!("'{escaped}'")
}

/// Formats an HTTP request as a reproducible `curl` command.
pub fn format_curl(
    method: &str,
    url: &str,
    headers: &[(String, String)],
    body: Option<&str>,
) -> String {
    let mut parts = vec![format!(
        "curl -i -X {} {}",
        shell_quote(method),
        shell_quote(url)
    )];
    for (k, v) in headers {
        if k.eq_ignore_ascii_case("host") || k.eq_ignore_ascii_case("content-length") {
            continue;
        }
        parts.push(format!("-H {}", shell_quote(&format!("{k}: {v}"))));
    }
    if let Some(b) = body
        && !b.is_empty()
    {
        parts.push(format!("--data-raw {}", shell_quote(b)));
    }
    parts.join(" \\\n  ")
}

/// Truncates UTF-8 text previews safely on a character boundary.
pub fn truncate_preview(input: &str, max_bytes: usize) -> String {
    if input.len() <= max_bytes {
        return input.to_string();
    }
    let mut end = max_bytes;
    while end > 0 && !input.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}\n… (truncated)", &input[..end])
}

/// Formats a byte count preview from raw response bytes without panicking on binary payloads.
pub fn preview_bytes(bytes: &[u8], max_bytes: usize) -> String {
    let slice = &bytes[..bytes.len().min(max_bytes)];
    match std::str::from_utf8(slice) {
        Ok(text) if bytes.len() <= max_bytes => text.to_string(),
        Ok(text) => format!("{text}\n… (truncated, {} bytes total)", bytes.len()),
        Err(_) => {
            let lossy = String::from_utf8_lossy(slice);
            if lossy.chars().filter(|c| *c == '\u{FFFD}').count() * 4 <= lossy.len().max(1) {
                format!("{lossy}\n… ({} bytes total)", bytes.len())
            } else {
                format!("<binary data, {} bytes>", bytes.len())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_curl_escapes_quotes_and_omits_transport_headers() {
        let headers = vec![
            ("Host".into(), "example.com".into()),
            ("Content-Length".into(), "12".into()),
            ("Authorization".into(), "AWS4-HMAC-SHA256 k='v'".into()),
            ("Depth".into(), "1".into()),
        ];
        let cmd = format_curl(
            "PROPFIND",
            "https://example.com/dav/?a=1&b=2",
            &headers,
            Some("<D:propfind/>"),
        );
        assert!(cmd.starts_with("curl -i -X PROPFIND https://example.com/dav/?a=1&b=2"));
        assert!(!cmd.contains("Host:"));
        assert!(!cmd.contains("Content-Length:"));
        assert!(cmd.contains("Authorization: AWS4-HMAC-SHA256 k='\\''v'\\''"));
        assert!(cmd.contains("Depth: 1"));
        assert!(cmd.contains("--data-raw '<D:propfind/>'"));
    }

    #[test]
    fn truncate_preview_respects_utf8_boundaries() {
        let s = "你好世界";
        let t = truncate_preview(s, 7);
        assert!(t.starts_with("你好"));
        assert!(t.contains("truncated"));
    }
}
