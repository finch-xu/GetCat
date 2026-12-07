//! Bring-Your-Own-Storage (BYOS) workspace synchronization engine.
//!
//! Supports S3-compatible object storage (AWS S3, MinIO, Cloudflare R2, Aliyun OSS, Tencent COS)
//! and WebDAV (Nextcloud, Synology NAS, Jianguoyun, ownCloud) with:
//! - Local-first operation (always reads/writes local workspace files first)
//! - 3-way sync ledger (`sync-state.json`) preventing lost updates and delete resurrection
//! - Optimistic concurrency (`If-Match` / `If-None-Match`)
//! - Lossless conflict reporting & resolution
//! - Optional client-side E2EE (post-quantum `ML-KEM-768 + X25519 + ChaCha20-Poly1305`)
//! - Read-only / 403 graceful fallback & sanitized connection template sharing

pub mod engine;
pub mod s3;
pub mod webdav;

use std::future::Future;
use std::pin::Pin;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::crypto::CryptoError;

#[derive(Debug, Error)]
pub enum SyncError {
    #[error("Access denied by remote storage (read-only credentials or insufficient permissions)")]
    AccessDenied,
    #[error("Remote object changed concurrently (precondition failed)")]
    PreconditionFailed,
    #[error("Remote object not found: {0}")]
    NotFound(String),
    #[error("Invalid sync configuration: {0}")]
    InvalidConfig(String),
    #[error("HTTP request failed: {0}")]
    Http(String),
    #[error("Unexpected remote response ({status}): {body}")]
    RemoteStatus { status: u16, body: String },
    #[error("Failed to parse remote XML listing: {0}")]
    ParseXml(String),
    #[error(transparent)]
    Crypto(#[from] CryptoError),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
}

/// How sync is triggered locally (controlled individually by each user).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SyncTriggerMode {
    /// Explicit Pull / Push initiated by the user.
    #[default]
    Manual,
    /// Periodic background sync + debounced push after local edits.
    Auto { interval_secs: u64 },
}

/// S3-compatible provider presets that configure sensible defaults (especially `path_style`,
/// which must be `false` / virtual-hosted style for Aliyun OSS, Tencent COS, and AWS S3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum S3ProviderPreset {
    AliyunOss,
    TencentCos,
    AwsS3,
    CloudflareR2,
    Minio,
    #[default]
    Custom,
}

impl S3ProviderPreset {
    pub const ALL: [Self; 6] = [
        Self::AliyunOss,
        Self::TencentCos,
        Self::AwsS3,
        Self::CloudflareR2,
        Self::Minio,
        Self::Custom,
    ];

    pub fn is_custom(&self) -> bool {
        matches!(self, Self::Custom)
    }

    /// Whether this provider prefers path-style (`<endpoint>/<bucket>/<key>`) over virtual-hosted
    /// style (`https://<bucket>.<host>/<key>`).
    pub const fn default_path_style(self) -> bool {
        matches!(self, Self::Minio | Self::CloudflareR2 | Self::Custom)
    }

    pub const fn endpoint_placeholder(self) -> &'static str {
        match self {
            Self::AliyunOss => "https://oss-cn-hangzhou.aliyuncs.com",
            Self::TencentCos => "https://cos.ap-shanghai.myqcloud.com",
            Self::AwsS3 => "https://s3.us-east-1.amazonaws.com",
            Self::CloudflareR2 => "https://<account-id>.r2.cloudflarestorage.com",
            Self::Minio => "https://minio.internal:9000",
            Self::Custom => "https://s3.example.com",
        }
    }

    pub const fn region_placeholder(self) -> &'static str {
        match self {
            Self::AliyunOss => "oss-cn-hangzhou",
            Self::TencentCos => "ap-shanghai",
            Self::AwsS3 => "us-east-1",
            Self::CloudflareR2 => "auto",
            Self::Minio | Self::Custom => "us-east-1",
        }
    }
}

/// Sanitized S3-compatible sync configuration (never contains AK/SK credentials).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct S3SyncConfig {
    /// Optional provider preset for UI hints and URL style defaults.
    #[serde(default, skip_serializing_if = "S3ProviderPreset::is_custom")]
    pub provider_preset: S3ProviderPreset,
    /// Base endpoint URL, e.g. `https://s3.us-east-1.amazonaws.com` or `https://minio.local:9000`.
    pub endpoint: String,
    pub bucket: String,
    /// Optional key prefix inside the bucket, e.g. `getcat/payment-api`.
    #[serde(default)]
    pub prefix: String,
    #[serde(default = "default_s3_region")]
    pub region: String,
    /// Use path-style URLs (`<endpoint>/<bucket>/<key>`); must be `false` for Aliyun OSS / Tencent COS.
    #[serde(default = "default_true")]
    pub path_style: bool,
    /// Encrypt every uploaded file client-side before `PUT`.
    #[serde(default)]
    pub e2ee: bool,
    /// Never push or delete remotely (pull-only mode for read-only team members).
    #[serde(default)]
    pub read_only: bool,
    #[serde(default)]
    pub trigger: SyncTriggerMode,
}

fn default_s3_region() -> String {
    "us-east-1".into()
}

fn default_true() -> bool {
    true
}

/// Sanitized WebDAV sync configuration (never contains username/password).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebDavSyncConfig {
    /// Full base directory URL, e.g. `https://dav.company.com/remote.php/dav/files/team/api`.
    pub base_url: String,
    /// Encrypt every uploaded file client-side before `PUT`.
    #[serde(default)]
    pub e2ee: bool,
    /// Never push or delete remotely.
    #[serde(default)]
    pub read_only: bool,
    #[serde(default)]
    pub trigger: SyncTriggerMode,
}

/// Sanitized remote storage configuration stored in `workspaces.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "backend", rename_all = "snake_case")]
pub enum SyncConfig {
    S3(S3SyncConfig),
    WebDav(WebDavSyncConfig),
}

impl SyncConfig {
    pub fn e2ee(&self) -> bool {
        match self {
            SyncConfig::S3(c) => c.e2ee,
            SyncConfig::WebDav(c) => c.e2ee,
        }
    }

    pub fn read_only(&self) -> bool {
        match self {
            SyncConfig::S3(c) => c.read_only,
            SyncConfig::WebDav(c) => c.read_only,
        }
    }

    pub fn trigger(&self) -> SyncTriggerMode {
        match self {
            SyncConfig::S3(c) => c.trigger,
            SyncConfig::WebDav(c) => c.trigger,
        }
    }

    pub fn summary(&self) -> String {
        match self {
            SyncConfig::S3(c) => {
                let prefix = c.prefix.trim().trim_matches('/');
                if prefix.is_empty() {
                    c.bucket.clone()
                } else {
                    format!("{}/{prefix}", c.bucket)
                }
            }
            SyncConfig::WebDav(c) => c.base_url.clone(),
        }
    }
}

/// Private per-user sync credentials stored strictly in the OS keystore (never written to
/// `workspaces.json` or shared files).
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "backend", rename_all = "snake_case")]
pub enum SyncCredentials {
    S3 {
        access_key: String,
        secret_key: String,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        session_token: String,
    },
    WebDav {
        username: String,
        password: String,
    },
}

impl std::fmt::Debug for SyncCredentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SyncCredentials::S3 { access_key, .. } => f
                .debug_struct("SyncCredentials::S3")
                .field("access_key", access_key)
                .finish_non_exhaustive(),
            SyncCredentials::WebDav { username, .. } => f
                .debug_struct("SyncCredentials::WebDav")
                .field("username", username)
                .finish_non_exhaustive(),
        }
    }
}

/// Sanitized, credential-free connection template that a team lead can copy and share with
/// teammates so they can join an S3 or WebDAV workspace with one paste.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncConnectionTemplate {
    pub version: u8,
    pub workspace_name: String,
    pub config: SyncConfig,
}

impl SyncConnectionTemplate {
    pub fn new(workspace_name: impl Into<String>, config: SyncConfig) -> Self {
        Self {
            version: 1,
            workspace_name: workspace_name.into(),
            config,
        }
    }

    pub fn to_json_pretty(&self) -> Result<String, SyncError> {
        Ok(serde_json::to_string_pretty(self)?)
    }

    pub fn from_json(text: &str) -> Result<Self, SyncError> {
        let tpl: Self = serde_json::from_str(text)?;
        if tpl.version != 1 {
            return Err(SyncError::InvalidConfig(format!(
                "unsupported template version {}",
                tpl.version
            )));
        }
        Ok(tpl)
    }
}

/// Metadata for a single file on the remote storage backend.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteObject {
    /// Forward-slash relative path inside the workspace shared root (e.g. `requests/01J.json`).
    pub path: String,
    /// Normalized ETag (unquoted).
    pub etag: String,
    pub size: u64,
}

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Pluggable remote object/file storage backend.
pub trait SyncBackend: Send + Sync {
    fn list(&self) -> BoxFuture<'_, Result<Vec<RemoteObject>, SyncError>>;
    fn get<'a>(&'a self, path: &'a str) -> BoxFuture<'a, Result<(Vec<u8>, String), SyncError>>;
    fn put<'a>(
        &'a self,
        path: &'a str,
        bytes: Vec<u8>,
        if_match: Option<&'a str>,
        if_none_match: bool,
    ) -> BoxFuture<'a, Result<String, SyncError>>;
    fn delete<'a>(
        &'a self,
        path: &'a str,
        if_match: Option<&'a str>,
    ) -> BoxFuture<'a, Result<(), SyncError>>;
}

/// Builds a `reqwest::Client` configured with `settings` (TLS verification & proxy) for BYOS sync.
pub fn build_sync_client(
    settings: &crate::model::RequestSettings,
) -> Result<reqwest::Client, SyncError> {
    let mut builder = reqwest::Client::builder()
        .danger_accept_invalid_certs(!settings.verify_tls)
        .timeout(std::time::Duration::from_secs(
            if settings.timeout_secs > 0 {
                settings.timeout_secs
            } else {
                60
            },
        ));
    match settings.proxy.mode {
        crate::model::ProxyMode::System => {}
        crate::model::ProxyMode::None => {
            builder = builder.no_proxy();
        }
        crate::model::ProxyMode::Manual => {
            let url = settings.proxy.url.trim();
            if !url.is_empty()
                && !url.contains("{{")
                && let Ok(mut proxy) = reqwest::Proxy::all(url)
            {
                if !settings.proxy.no_proxy.trim().is_empty() {
                    proxy = proxy.no_proxy(reqwest::NoProxy::from_string(
                        settings.proxy.no_proxy.trim(),
                    ));
                }
                builder = builder.proxy(proxy);
            }
        }
    }
    builder.build().map_err(|e| SyncError::Http(e.to_string()))
}

/// Strips optional surrounding double quotes and weak `W/` prefix from an HTTP ETag header.
pub(crate) fn normalize_etag(raw: &str) -> String {
    let trimmed = raw.trim();
    let without_weak = trimmed.strip_prefix("W/").unwrap_or(trimmed);
    without_weak.trim_matches('"').to_string()
}

/// Minimal XML tag text extractor for S3 `ListObjectsV2` and WebDAV `PROPFIND` responses
/// without pulling in a full XML parser dependency.
pub(crate) fn extract_xml_blocks<'a>(xml: &'a str, tag: &str) -> Vec<&'a str> {
    let mut blocks = Vec::new();
    let mut rest = xml;
    let open_plain = format!("<{tag}>");
    let open_ns = format!(":{tag}>");
    let open_attr = format!("<{tag} ");
    let close_plain = format!("</{tag}>");
    let close_ns = format!(":{tag}>");

    while !rest.is_empty() {
        let start = find_open_tag(rest, &open_plain, &open_ns, &open_attr);
        let Some((content_start, after_open)) = start else {
            break;
        };
        let after = &rest[after_open..];
        let end = find_close_tag(after, &close_plain, &close_ns);
        let Some((content_end, next_offset)) = end else {
            break;
        };
        blocks.push(&rest[content_start..after_open + content_end]);
        rest = &after[next_offset..];
    }
    blocks
}

fn find_open_tag(
    xml: &str,
    open_plain: &str,
    open_ns: &str,
    open_attr: &str,
) -> Option<(usize, usize)> {
    let mut best: Option<(usize, usize)> = None;
    if let Some(pos) = xml.find(open_plain) {
        best = Some((pos + open_plain.len(), pos + open_plain.len()));
    }
    if let Some(pos) = xml.find(open_attr)
        && let Some(gt) = xml[pos..].find('>')
    {
        let end = pos + gt + 1;
        if best.is_none_or(|(b, _)| end < b) {
            best = Some((end, end));
        }
    }
    let mut search_from = 0;
    while let Some(rel) = xml[search_from..].find(open_ns) {
        let idx = search_from + rel;
        if let Some(lt) = xml[..idx].rfind('<')
            && !xml[lt..idx].starts_with("</")
            && !xml[lt..idx].contains('>')
        {
            let end = idx + open_ns.len();
            if best.is_none_or(|(b, _)| end < b) {
                best = Some((end, end));
            }
            break;
        }
        search_from = idx + open_ns.len();
    }
    best
}

fn find_close_tag(xml: &str, close_plain: &str, close_ns: &str) -> Option<(usize, usize)> {
    let mut best: Option<(usize, usize)> = None;
    if let Some(pos) = xml.find(close_plain) {
        best = Some((pos, pos + close_plain.len()));
    }
    let mut search_from = 0;
    while let Some(rel) = xml[search_from..].find(close_ns) {
        let idx = search_from + rel;
        if let Some(lt) = xml[..idx].rfind("</")
            && !xml[lt..idx].contains('>')
        {
            let end = idx + close_ns.len();
            if best.is_none_or(|(b, _)| lt < b) {
                best = Some((lt, end));
            }
            break;
        }
        search_from = idx + close_ns.len();
    }
    best
}

pub(crate) fn extract_xml_text(xml: &str, tag: &str) -> Option<String> {
    extract_xml_blocks(xml, tag)
        .into_iter()
        .next()
        .map(unescape_xml)
}

fn unescape_xml(s: &str) -> String {
    s.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
}
