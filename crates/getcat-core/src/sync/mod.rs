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

pub(crate) use crate::storage::xml::{extract_xml_blocks, extract_xml_text, normalize_etag};
