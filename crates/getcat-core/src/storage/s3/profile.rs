//! Provider presets, R2 jurisdiction endpoints, capability flags, and URL builders
//! grounded in official AWS S3, Cloudflare R2, Aliyun OSS, and Tencent COS specs.

use percent_encoding::{AsciiSet, CONTROLS, utf8_percent_encode};
use serde::{Deserialize, Serialize};
use url::Url;

use crate::auth::sigv4;
use crate::storage::StorageError;
use crate::sync::S3ProviderPreset;

pub(crate) const S3_QUERY_ENCODE_SET: &AsciiSet = &CONTROLS
    .add(b' ')
    .add(b'"')
    .add(b'#')
    .add(b'%')
    .add(b'&')
    .add(b'+')
    .add(b'=')
    .add(b'?');

/// Cloudflare R2 legal/compliance jurisdiction endpoint selector.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum S3Jurisdiction {
    #[default]
    Default,
    Eu,
    FedRamp,
    Us,
}

impl S3Jurisdiction {
    pub const ALL: [Self; 4] = [Self::Default, Self::Eu, Self::FedRamp, Self::Us];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Default => "Default",
            Self::Eu => "EU",
            Self::FedRamp => "FedRAMP",
            Self::Us => "US",
        }
    }

    pub const fn subdomain_segment(self) -> &'static str {
        match self {
            Self::Default => "",
            Self::Eu => "eu.",
            Self::FedRamp => "fedramp.",
            Self::Us => "us.",
        }
    }
}

/// Official S3 API capability matrix used to hide unsupported actions in Simple Mode
/// and surface non-blocking warnings in Debug Mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProviderCapabilities {
    pub supports_acl: bool,
    pub supports_versioning: bool,
    pub supports_object_lock: bool,
    pub supports_tagging: bool,
    pub supports_select: bool,
    pub supports_sse_kms: bool,
    pub supports_path_style: bool,
    pub supports_virtual_hosted: bool,
    pub requires_public_domain_for_cdn: bool,
}

impl Default for ProviderCapabilities {
    fn default() -> Self {
        Self {
            supports_acl: true,
            supports_versioning: true,
            supports_object_lock: true,
            supports_tagging: true,
            supports_select: true,
            supports_sse_kms: true,
            supports_path_style: true,
            supports_virtual_hosted: true,
            requires_public_domain_for_cdn: false,
        }
    }
}

/// S3 operations exposed in Debug Mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum S3Operation {
    ListBuckets,
    #[default]
    ListObjectsV2,
    GetObject,
    PutObject,
    HeadObject,
    DeleteObject,
    CopyObject,
    GetBucketCors,
    PutObjectAcl,
    PutObjectTagging,
}

impl S3Operation {
    pub const ALL: [Self; 10] = [
        Self::ListBuckets,
        Self::ListObjectsV2,
        Self::GetObject,
        Self::PutObject,
        Self::HeadObject,
        Self::DeleteObject,
        Self::CopyObject,
        Self::GetBucketCors,
        Self::PutObjectAcl,
        Self::PutObjectTagging,
    ];

    pub const fn method(self) -> &'static str {
        match self {
            Self::ListBuckets | Self::ListObjectsV2 | Self::GetObject | Self::GetBucketCors => {
                "GET"
            }
            Self::HeadObject => "HEAD",
            Self::PutObject | Self::CopyObject | Self::PutObjectAcl | Self::PutObjectTagging => {
                "PUT"
            }
            Self::DeleteObject => "DELETE",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::ListBuckets => "ListBuckets",
            Self::ListObjectsV2 => "ListObjectsV2",
            Self::GetObject => "GetObject",
            Self::PutObject => "PutObject",
            Self::HeadObject => "HeadObject",
            Self::DeleteObject => "DeleteObject",
            Self::CopyObject => "CopyObject",
            Self::GetBucketCors => "GetBucketCors",
            Self::PutObjectAcl => "PutObjectAcl",
            Self::PutObjectTagging => "PutObjectTagging",
        }
    }

    pub const fn needs_bucket(self) -> bool {
        !matches!(self, Self::ListBuckets)
    }

    pub const fn needs_key(self) -> bool {
        matches!(
            self,
            Self::GetObject
                | Self::PutObject
                | Self::HeadObject
                | Self::DeleteObject
                | Self::CopyObject
                | Self::PutObjectAcl
                | Self::PutObjectTagging
        )
    }

    pub const fn accepts_body(self) -> bool {
        matches!(
            self,
            Self::PutObject | Self::PutObjectAcl | Self::PutObjectTagging
        )
    }

    /// Default query string appended when executing this operation in Debug Mode.
    pub fn default_query(self, prefix: &str) -> Option<String> {
        match self {
            Self::ListObjectsV2 => {
                let mut q = "list-type=2".to_string();
                let p = prefix.trim();
                if !p.is_empty() {
                    q.push_str("&prefix=");
                    q.push_str(&utf8_percent_encode(p, S3_QUERY_ENCODE_SET).to_string());
                }
                Some(q)
            }
            Self::GetBucketCors => Some("cors=".to_string()),
            Self::PutObjectAcl => Some("acl=".to_string()),
            Self::PutObjectTagging => Some("tagging=".to_string()),
            _ => None,
        }
    }
}

/// Returns the capability matrix for `preset`.
pub const fn capabilities(preset: S3ProviderPreset) -> ProviderCapabilities {
    match preset {
        S3ProviderPreset::AwsS3 => ProviderCapabilities {
            supports_acl: true,
            supports_versioning: true,
            supports_object_lock: true,
            supports_tagging: true,
            supports_select: true,
            supports_sse_kms: true,
            supports_path_style: false,
            supports_virtual_hosted: true,
            requires_public_domain_for_cdn: false,
        },
        S3ProviderPreset::CloudflareR2 => ProviderCapabilities {
            supports_acl: false,
            supports_versioning: false,
            supports_object_lock: false,
            supports_tagging: false,
            supports_select: false,
            supports_sse_kms: false,
            supports_path_style: true,
            supports_virtual_hosted: true,
            requires_public_domain_for_cdn: true,
        },
        S3ProviderPreset::AliyunOss => ProviderCapabilities {
            supports_acl: true,
            supports_versioning: true,
            supports_object_lock: false,
            supports_tagging: true,
            supports_select: true,
            supports_sse_kms: true,
            supports_path_style: false,
            supports_virtual_hosted: true,
            requires_public_domain_for_cdn: false,
        },
        S3ProviderPreset::TencentCos => ProviderCapabilities {
            supports_acl: true,
            supports_versioning: true,
            supports_object_lock: false,
            supports_tagging: true,
            supports_select: true,
            supports_sse_kms: true,
            supports_path_style: false,
            supports_virtual_hosted: true,
            requires_public_domain_for_cdn: false,
        },
        S3ProviderPreset::Minio | S3ProviderPreset::Custom => ProviderCapabilities {
            supports_acl: true,
            supports_versioning: true,
            supports_object_lock: true,
            supports_tagging: true,
            supports_select: false,
            supports_sse_kms: false,
            supports_path_style: true,
            supports_virtual_hosted: true,
            requires_public_domain_for_cdn: false,
        },
    }
}

/// Returns an i18n key explaining why `op` may fail on `preset` in Debug Mode, if applicable.
pub const fn compatibility_warning_key(
    preset: S3ProviderPreset,
    op: S3Operation,
) -> Option<&'static str> {
    let caps = capabilities(preset);
    match op {
        S3Operation::PutObjectAcl if !caps.supports_acl => Some("storage.compat_r2_acl"),
        S3Operation::PutObjectTagging if !caps.supports_tagging => {
            Some("storage.compat_r2_tagging")
        }
        _ => None,
    }
}

/// Computes the canonical endpoint URL for a provider preset.
pub fn compute_endpoint(
    preset: S3ProviderPreset,
    region: &str,
    account_id: &str,
    jurisdiction: S3Jurisdiction,
) -> String {
    match preset {
        S3ProviderPreset::AwsS3 => {
            let r = if region.trim().is_empty() {
                "us-east-1"
            } else {
                region.trim()
            };
            format!("https://s3.{r}.amazonaws.com")
        }
        S3ProviderPreset::CloudflareR2 => {
            let acct = if account_id.trim().is_empty() {
                "<account-id>"
            } else {
                account_id.trim()
            };
            format!(
                "https://{acct}.{}r2.cloudflarestorage.com",
                jurisdiction.subdomain_segment()
            )
        }
        S3ProviderPreset::AliyunOss => {
            let r = if region.trim().is_empty() {
                "oss-cn-hangzhou"
            } else {
                region.trim()
            };
            let normalized = r.strip_prefix("oss-").unwrap_or(r);
            format!("https://oss-{normalized}.aliyuncs.com")
        }
        S3ProviderPreset::TencentCos => {
            let r = if region.trim().is_empty() {
                "ap-shanghai"
            } else {
                region.trim()
            };
            format!("https://cos.{r}.myqcloud.com")
        }
        S3ProviderPreset::Minio => "http://127.0.0.1:9000".into(),
        S3ProviderPreset::Custom => String::new(),
    }
}

/// Returns the default signing region for `preset`.
pub const fn default_region(preset: S3ProviderPreset) -> &'static str {
    match preset {
        S3ProviderPreset::CloudflareR2 => "auto",
        S3ProviderPreset::AliyunOss => "oss-cn-hangzhou",
        S3ProviderPreset::TencentCos => "ap-shanghai",
        S3ProviderPreset::AwsS3 | S3ProviderPreset::Minio | S3ProviderPreset::Custom => "us-east-1",
    }
}

/// Builds a properly encoded and SigV4-query-normalized S3 URL.
pub fn build_s3_url(
    endpoint: &str,
    bucket: &str,
    key: Option<&str>,
    path_style: bool,
    query: Option<&str>,
) -> Result<Url, StorageError> {
    let base = endpoint.trim().trim_end_matches('/');
    if base.is_empty() {
        return Err(StorageError::InvalidConfig(
            "S3 endpoint URL is required".into(),
        ));
    }
    let bucket_clean = bucket.trim().trim_matches('/');
    let encoded_key = key.map(|k| {
        k.trim_start_matches('/')
            .split('/')
            .map(|seg| utf8_percent_encode(seg, S3_QUERY_ENCODE_SET).to_string())
            .collect::<Vec<_>>()
            .join("/")
    });

    let mut url = if bucket_clean.is_empty() {
        Url::parse(&format!("{base}/"))
            .map_err(|e| StorageError::InvalidConfig(format!("invalid S3 endpoint URL: {e}")))?
    } else if path_style {
        match encoded_key {
            Some(ref k) if !k.is_empty() => Url::parse(&format!("{base}/{bucket_clean}/{k}"))
                .map_err(|e| StorageError::InvalidConfig(e.to_string()))?,
            _ => Url::parse(&format!("{base}/{bucket_clean}"))
                .map_err(|e| StorageError::InvalidConfig(e.to_string()))?,
        }
    } else {
        let mut u = Url::parse(base)
            .map_err(|e| StorageError::InvalidConfig(format!("invalid S3 endpoint URL: {e}")))?;
        let host = u
            .host_str()
            .ok_or_else(|| StorageError::InvalidConfig("S3 endpoint has no host".into()))?
            .to_string();
        u.set_host(Some(&format!("{bucket_clean}.{host}")))
            .map_err(|e| StorageError::InvalidConfig(e.to_string()))?;
        match encoded_key {
            Some(ref k) if !k.is_empty() => u.set_path(&format!("/{k}")),
            _ => u.set_path("/"),
        }
        u
    };

    if let Some(q) = query
        && !q.is_empty()
    {
        url.set_query(Some(q));
        sigv4::normalize_query(&mut url);
    }
    Ok(url)
}

/// Joins an optional public/CDN base URL (e.g. `https://cdn.example.com` or `pub-xxx.r2.dev`)
/// with an object key.
pub fn build_public_url(public_base: &str, key: &str) -> Option<String> {
    let base = public_base.trim().trim_end_matches('/');
    if base.is_empty() {
        return None;
    }
    let clean_key = key.trim_start_matches('/');
    if clean_key.is_empty() {
        Some(base.to_string())
    } else {
        Some(format!("{base}/{clean_key}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn computes_endpoints_for_aws_r2_oss_cos() {
        assert_eq!(
            compute_endpoint(
                S3ProviderPreset::AwsS3,
                "ap-northeast-1",
                "",
                S3Jurisdiction::Default
            ),
            "https://s3.ap-northeast-1.amazonaws.com"
        );
        assert_eq!(
            compute_endpoint(
                S3ProviderPreset::CloudflareR2,
                "auto",
                "abc123",
                S3Jurisdiction::Default
            ),
            "https://abc123.r2.cloudflarestorage.com"
        );
        assert_eq!(
            compute_endpoint(
                S3ProviderPreset::CloudflareR2,
                "auto",
                "abc123",
                S3Jurisdiction::Eu
            ),
            "https://abc123.eu.r2.cloudflarestorage.com"
        );
        assert_eq!(
            compute_endpoint(
                S3ProviderPreset::CloudflareR2,
                "auto",
                "abc123",
                S3Jurisdiction::FedRamp
            ),
            "https://abc123.fedramp.r2.cloudflarestorage.com"
        );
        assert_eq!(
            compute_endpoint(
                S3ProviderPreset::AliyunOss,
                "oss-cn-beijing",
                "",
                S3Jurisdiction::Default
            ),
            "https://oss-cn-beijing.aliyuncs.com"
        );
        assert_eq!(
            compute_endpoint(
                S3ProviderPreset::TencentCos,
                "ap-guangzhou",
                "",
                S3Jurisdiction::Default
            ),
            "https://cos.ap-guangzhou.myqcloud.com"
        );
    }

    #[test]
    fn r2_capabilities_flag_unsupported_ops() {
        let r2 = capabilities(S3ProviderPreset::CloudflareR2);
        assert!(!r2.supports_acl);
        assert!(!r2.supports_tagging);
        assert!(!r2.supports_versioning);
        assert!(r2.requires_public_domain_for_cdn);
        assert_eq!(default_region(S3ProviderPreset::CloudflareR2), "auto");
        assert!(
            compatibility_warning_key(S3ProviderPreset::CloudflareR2, S3Operation::PutObjectAcl)
                .is_some()
        );
        assert!(
            compatibility_warning_key(S3ProviderPreset::AwsS3, S3Operation::PutObjectAcl).is_none()
        );
    }

    #[test]
    fn build_s3_url_handles_virtual_hosted_and_path_style() {
        let vh = build_s3_url(
            "https://s3.us-east-1.amazonaws.com",
            "my-bucket",
            Some("dir/a b.txt"),
            false,
            Some("list-type=2"),
        )
        .unwrap();
        assert_eq!(
            vh.as_str(),
            "https://my-bucket.s3.us-east-1.amazonaws.com/dir/a%20b.txt?list-type=2"
        );

        let ps = build_s3_url(
            "https://acct.r2.cloudflarestorage.com",
            "my-bucket",
            Some("dir/a b.txt"),
            true,
            None,
        )
        .unwrap();
        assert_eq!(
            ps.as_str(),
            "https://acct.r2.cloudflarestorage.com/my-bucket/dir/a%20b.txt"
        );
    }
}
