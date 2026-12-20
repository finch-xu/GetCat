//! S3-compatible object storage client reusing `reqwest` and GetCat's built-in SigV4 signer.

pub mod profile;

pub use profile::{
    ProviderCapabilities, S3Jurisdiction, S3Operation, build_public_url, build_s3_url,
    capabilities, compatibility_warning_key, compute_endpoint, default_region,
};

use std::time::Instant;

use percent_encoding::utf8_percent_encode;
use reqwest::Client;
use url::Url;

use crate::auth::sigv4::{self, SigV4Breakdown, SigV4Config};
use crate::model::now_ms;
use crate::storage::s3::profile::S3_QUERY_ENCODE_SET;
use crate::storage::xml;
use crate::storage::{
    StorageDebugResponse, StorageEntry, StorageError, StorageListResult, StorageProtocol,
    WireTraceEvent, format_curl, preview_bytes, truncate_preview,
};

/// Default threshold (5 MiB) above which [`S3Client::put_object`] switches to Multipart Upload.
pub const DEFAULT_MULTIPART_THRESHOLD: usize = 5 * 1024 * 1024;
/// Default multipart chunk size (5 MiB, the minimum allowed by AWS S3 / R2 for non-final parts).
pub const DEFAULT_MULTIPART_PART_SIZE: usize = 5 * 1024 * 1024;
const MAX_TRACE_PREVIEW_BYTES: usize = 8 * 1024;

/// Runtime configuration for [`S3Client`].
#[derive(Clone)]
pub struct S3ClientConfig {
    pub endpoint: String,
    pub bucket: String,
    pub region: String,
    pub path_style: bool,
    pub access_key: String,
    pub secret_key: String,
    pub session_token: String,
    pub multipart_threshold: usize,
    pub multipart_part_size: usize,
}

impl std::fmt::Debug for S3ClientConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("S3ClientConfig")
            .field("endpoint", &self.endpoint)
            .field("bucket", &self.bucket)
            .field("region", &self.region)
            .field("path_style", &self.path_style)
            .field("access_key", &self.access_key)
            .finish_non_exhaustive()
    }
}

impl S3ClientConfig {
    pub fn new(
        endpoint: String,
        bucket: String,
        region: String,
        path_style: bool,
        access_key: String,
        secret_key: String,
        session_token: String,
    ) -> Self {
        Self {
            endpoint,
            bucket,
            region,
            path_style,
            access_key,
            secret_key,
            session_token,
            multipart_threshold: DEFAULT_MULTIPART_THRESHOLD,
            multipart_part_size: DEFAULT_MULTIPART_PART_SIZE,
        }
    }
}

/// Computes a local SigV4 preview without allocating a pooled HTTP client.
pub fn preview_sigv4_offline(
    config: &S3ClientConfig,
    op: S3Operation,
    key: Option<&str>,
    prefix: &str,
    body: &[u8],
) -> Result<(Url, SigV4Breakdown), StorageError> {
    let region = if config.region.trim().is_empty() {
        "us-east-1".to_string()
    } else {
        config.region.trim().to_string()
    };
    let sigv4 = SigV4Config {
        access_key: config.access_key.clone(),
        secret_key: config.secret_key.clone(),
        session_token: config.session_token.clone(),
        region,
        service: "s3".into(),
    };
    let bucket = if op.needs_bucket() {
        config.bucket.as_str()
    } else {
        ""
    };
    let obj_key = op.needs_key().then_some(key.unwrap_or_default());
    let query = op.default_query(prefix);
    let url = build_s3_url(
        &config.endpoint,
        bucket,
        obj_key,
        config.path_style,
        query.as_deref(),
    )?;
    let payload_hash = sigv4::sha256_hex(body);
    let amz_date = sigv4::amz_date_now();
    let mut headers = Vec::new();
    let breakdown = sigv4::sign_headers_with_breakdown(
        &sigv4,
        op.method(),
        &url,
        &mut headers,
        &payload_hash,
        &amz_date,
    );
    Ok((url, breakdown))
}

/// Generates a SigV4 presigned URL offline without constructing a network client.
pub fn presign_url_offline(
    config: &S3ClientConfig,
    method: &str,
    key: &str,
    expires_secs: u64,
) -> Result<Url, StorageError> {
    if config.bucket.trim().is_empty() {
        return Err(StorageError::InvalidConfig(
            "S3 bucket is required to generate a presigned URL".into(),
        ));
    }
    let region = if config.region.trim().is_empty() {
        "us-east-1".to_string()
    } else {
        config.region.trim().to_string()
    };
    let sigv4 = SigV4Config {
        access_key: config.access_key.clone(),
        secret_key: config.secret_key.clone(),
        session_token: config.session_token.clone(),
        region,
        service: "s3".into(),
    };
    let url = build_s3_url(
        &config.endpoint,
        &config.bucket,
        Some(key),
        config.path_style,
        None,
    )?;
    let amz_date = sigv4::amz_date_now();
    Ok(sigv4::presign_url(
        &sigv4,
        method,
        &url,
        expires_secs,
        &amz_date,
    ))
}

/// Lightweight S3-compatible client capturing full HTTP & SigV4 traces for every operation.
pub struct S3Client {
    client: Client,
    config: S3ClientConfig,
    sigv4: SigV4Config,
}

impl S3Client {
    pub fn new(client: Client, config: S3ClientConfig) -> Result<Self, StorageError> {
        let ep = config.endpoint.trim();
        if ep.is_empty() {
            return Err(StorageError::InvalidConfig(
                "S3 endpoint URL is required".into(),
            ));
        }
        Url::parse(ep)
            .map_err(|e| StorageError::InvalidConfig(format!("invalid S3 endpoint URL: {e}")))?;
        let region = if config.region.trim().is_empty() {
            "us-east-1".to_string()
        } else {
            config.region.trim().to_string()
        };
        let sigv4 = SigV4Config {
            access_key: config.access_key.clone(),
            secret_key: config.secret_key.clone(),
            session_token: config.session_token.clone(),
            region,
            service: "s3".into(),
        };
        Ok(Self {
            client,
            config,
            sigv4,
        })
    }

    /// Generates a SigV4 query-string presigned URL for `method` and `key`.
    pub fn presign_url(
        &self,
        method: &str,
        key: &str,
        expires_secs: u64,
    ) -> Result<Url, StorageError> {
        if self.config.bucket.trim().is_empty() {
            return Err(StorageError::InvalidConfig(
                "S3 bucket is required to generate a presigned URL".into(),
            ));
        }
        let url = build_s3_url(
            &self.config.endpoint,
            &self.config.bucket,
            Some(key),
            self.config.path_style,
            None,
        )?;
        let amz_date = sigv4::amz_date_now();
        Ok(sigv4::presign_url(
            &self.sigv4,
            method,
            &url,
            expires_secs,
            &amz_date,
        ))
    }

    /// Builds a preview [`SigV4Breakdown`] without sending any network request.
    pub fn preview_sigv4(
        &self,
        op: S3Operation,
        key: Option<&str>,
        prefix: &str,
        body: &[u8],
    ) -> Result<(Url, SigV4Breakdown), StorageError> {
        let bucket = if op.needs_bucket() {
            self.config.bucket.as_str()
        } else {
            ""
        };
        let obj_key = op.needs_key().then_some(key.unwrap_or_default());
        let query = op.default_query(prefix);
        let url = build_s3_url(
            &self.config.endpoint,
            bucket,
            obj_key,
            self.config.path_style,
            query.as_deref(),
        )?;
        let payload_hash = sigv4::sha256_hex(body);
        let amz_date = sigv4::amz_date_now();
        let mut headers = Vec::new();
        let breakdown = sigv4::sign_headers_with_breakdown(
            &self.sigv4,
            op.method(),
            &url,
            &mut headers,
            &payload_hash,
            &amz_date,
        );
        Ok((url, breakdown))
    }

    async fn send_traced(
        &self,
        operation: &str,
        method: reqwest::Method,
        url: Url,
        body: Vec<u8>,
        extra_headers: Vec<(String, String)>,
        body_preview_override: Option<String>,
    ) -> Result<(u16, Vec<(String, String)>, Vec<u8>, WireTraceEvent), StorageError> {
        let payload_hash = sigv4::sha256_hex(&body);
        let amz_date = sigv4::amz_date_now();
        let mut headers = extra_headers;
        let breakdown = sigv4::sign_headers_with_breakdown(
            &self.sigv4,
            method.as_str(),
            &url,
            &mut headers,
            &payload_hash,
            &amz_date,
        );
        let body_preview =
            body_preview_override.unwrap_or_else(|| preview_bytes(&body, MAX_TRACE_PREVIEW_BYTES));
        let curl = format_curl(
            method.as_str(),
            url.as_str(),
            &headers,
            (!body.is_empty() && body.len() <= MAX_TRACE_PREVIEW_BYTES)
                .then(|| String::from_utf8_lossy(&body).into_owned())
                .as_deref(),
        );

        let mut req = self.client.request(method.clone(), url.clone());
        for (k, v) in &headers {
            req = req.header(k, v);
        }
        if !body.is_empty() {
            req = req.body(body);
        }

        let started = Instant::now();
        let resp = req
            .send()
            .await
            .map_err(|e| StorageError::Http(e.to_string()))?;
        let status = resp.status().as_u16();
        let resp_headers: Vec<(String, String)> = resp
            .headers()
            .iter()
            .map(|(k, v)| (k.as_str().to_string(), v.to_str().unwrap_or("").to_string()))
            .collect();
        let bytes = resp
            .bytes()
            .await
            .map_err(|e| StorageError::Http(e.to_string()))?
            .to_vec();
        let elapsed_ms = started.elapsed().as_millis() as u64;

        let trace = WireTraceEvent {
            timestamp_ms: now_ms(),
            protocol: StorageProtocol::S3,
            operation: operation.to_string(),
            method: method.as_str().to_string(),
            url: url.to_string(),
            request_headers: headers,
            request_body_preview: body_preview,
            status,
            elapsed_ms,
            response_headers: resp_headers.clone(),
            response_preview: preview_bytes(&bytes, MAX_TRACE_PREVIEW_BYTES),
            sigv4: Some(breakdown),
            curl,
        };
        Ok((status, resp_headers, bytes, trace))
    }

    fn header_value(headers: &[(String, String)], name: &str) -> Option<String> {
        headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.clone())
    }

    /// Lists all buckets accessible to the current credentials.
    pub async fn list_buckets(&self) -> Result<(Vec<StorageEntry>, WireTraceEvent), StorageError> {
        let url = build_s3_url(&self.config.endpoint, "", None, true, None)?;
        let (status, _headers, bytes, trace) = self
            .send_traced(
                "ListBuckets",
                reqwest::Method::GET,
                url,
                Vec::new(),
                Vec::new(),
                None,
            )
            .await?;
        let text = String::from_utf8_lossy(&bytes).into_owned();
        if status == 401 || status == 403 {
            return Err(StorageError::AccessDenied(text));
        }
        if !(200..300).contains(&status) {
            return Err(StorageError::RemoteStatus { status, body: text });
        }
        Ok((xml::parse_s3_list_buckets(&text), trace))
    }

    /// Lists one directory level of objects using `ListObjectsV2` with `delimiter=/`.
    pub async fn list_objects(
        &self,
        prefix: &str,
        continuation_token: Option<&str>,
    ) -> Result<(StorageListResult, WireTraceEvent), StorageError> {
        if self.config.bucket.trim().is_empty() {
            return Err(StorageError::InvalidConfig("S3 bucket is required".into()));
        }
        let norm_prefix = prefix.trim_start_matches('/');
        let mut query = format!(
            "list-type=2&delimiter=%2F&prefix={}",
            utf8_percent_encode(norm_prefix, S3_QUERY_ENCODE_SET)
        );
        if let Some(tok) = continuation_token
            && !tok.is_empty()
        {
            query.push_str("&continuation-token=");
            query.push_str(&utf8_percent_encode(tok, S3_QUERY_ENCODE_SET).to_string());
        }
        let url = build_s3_url(
            &self.config.endpoint,
            &self.config.bucket,
            None,
            self.config.path_style,
            Some(&query),
        )?;
        let (status, _headers, bytes, trace) = self
            .send_traced(
                "ListObjectsV2",
                reqwest::Method::GET,
                url,
                Vec::new(),
                Vec::new(),
                None,
            )
            .await?;
        let text = String::from_utf8_lossy(&bytes).into_owned();
        if status == 401 || status == 403 {
            return Err(StorageError::AccessDenied(text));
        }
        if !(200..300).contains(&status) {
            return Err(StorageError::RemoteStatus { status, body: text });
        }
        Ok((xml::parse_s3_list_objects_v2(&text, norm_prefix), trace))
    }

    /// Fetches object metadata via `HEAD`.
    pub async fn head_object(
        &self,
        key: &str,
    ) -> Result<(StorageEntry, WireTraceEvent), StorageError> {
        let url = build_s3_url(
            &self.config.endpoint,
            &self.config.bucket,
            Some(key),
            self.config.path_style,
            None,
        )?;
        let (status, headers, bytes, trace) = self
            .send_traced(
                "HeadObject",
                reqwest::Method::HEAD,
                url,
                Vec::new(),
                Vec::new(),
                None,
            )
            .await?;
        if status == 404 {
            return Err(StorageError::NotFound(key.to_string()));
        }
        if status == 401 || status == 403 {
            return Err(StorageError::AccessDenied(
                String::from_utf8_lossy(&bytes).into_owned(),
            ));
        }
        if !(200..300).contains(&status) {
            return Err(StorageError::RemoteStatus {
                status,
                body: String::from_utf8_lossy(&bytes).into_owned(),
            });
        }
        let name = key.rsplit('/').next().unwrap_or(key).to_string();
        let entry = StorageEntry {
            name,
            path: key.to_string(),
            is_dir: key.ends_with('/'),
            size: Self::header_value(&headers, "content-length")
                .and_then(|v| v.parse::<u64>().ok())
                .unwrap_or(0),
            etag: Self::header_value(&headers, "etag")
                .map(|v| xml::normalize_etag(&v))
                .unwrap_or_default(),
            last_modified: Self::header_value(&headers, "last-modified").unwrap_or_default(),
            content_type: Self::header_value(&headers, "content-type").unwrap_or_default(),
        };
        Ok((entry, trace))
    }

    /// Downloads an object. When `max_bytes` is set, sends a `Range: bytes=0-<n-1>` header
    /// so Explorer previews stay fast and bounded on large objects.
    pub async fn get_object(
        &self,
        key: &str,
        max_bytes: Option<usize>,
    ) -> Result<(Vec<u8>, WireTraceEvent), StorageError> {
        let url = build_s3_url(
            &self.config.endpoint,
            &self.config.bucket,
            Some(key),
            self.config.path_style,
            None,
        )?;
        let mut extra = Vec::new();
        if let Some(limit) = max_bytes
            && limit > 0
        {
            extra.push(("range".into(), format!("bytes=0-{}", limit - 1)));
        }
        let (status, _headers, bytes, trace) = self
            .send_traced(
                "GetObject",
                reqwest::Method::GET,
                url,
                Vec::new(),
                extra,
                None,
            )
            .await?;
        if status == 404 {
            return Err(StorageError::NotFound(key.to_string()));
        }
        if status == 401 || status == 403 {
            return Err(StorageError::AccessDenied(
                String::from_utf8_lossy(&bytes).into_owned(),
            ));
        }
        if !(200..300).contains(&status) {
            return Err(StorageError::RemoteStatus {
                status,
                body: String::from_utf8_lossy(&bytes).into_owned(),
            });
        }
        Ok((bytes, trace))
    }

    /// Uploads an object using single `PUT` below `multipart_threshold` and automatic
    /// Multipart Upload (`Create` -> `UploadPart` -> `Complete`, aborting on error) at/above it.
    pub async fn put_object(
        &self,
        key: &str,
        bytes: Vec<u8>,
        content_type: &str,
    ) -> Result<(String, Vec<WireTraceEvent>), StorageError> {
        let ct = if content_type.trim().is_empty() {
            "application/octet-stream"
        } else {
            content_type.trim()
        };
        let threshold = self.config.multipart_threshold.max(1);
        if bytes.len() < threshold {
            let url = build_s3_url(
                &self.config.endpoint,
                &self.config.bucket,
                Some(key),
                self.config.path_style,
                None,
            )?;
            let extra = vec![("content-type".into(), ct.to_string())];
            let (status, headers, resp_bytes, trace) = self
                .send_traced("PutObject", reqwest::Method::PUT, url, bytes, extra, None)
                .await?;
            if status == 401 || status == 403 {
                return Err(StorageError::AccessDenied(
                    String::from_utf8_lossy(&resp_bytes).into_owned(),
                ));
            }
            if !(200..300).contains(&status) {
                return Err(StorageError::RemoteStatus {
                    status,
                    body: String::from_utf8_lossy(&resp_bytes).into_owned(),
                });
            }
            let etag = Self::header_value(&headers, "etag")
                .map(|v| xml::normalize_etag(&v))
                .unwrap_or_default();
            return Ok((etag, vec![trace]));
        }

        // Multipart upload flow for large objects.
        let mut traces = Vec::new();
        let init_url = build_s3_url(
            &self.config.endpoint,
            &self.config.bucket,
            Some(key),
            self.config.path_style,
            Some("uploads="),
        )?;
        let (init_status, _init_headers, init_bytes, init_trace) = self
            .send_traced(
                "CreateMultipartUpload",
                reqwest::Method::POST,
                init_url,
                Vec::new(),
                vec![("content-type".into(), ct.to_string())],
                None,
            )
            .await?;
        traces.push(init_trace);
        let init_text = String::from_utf8_lossy(&init_bytes).into_owned();
        if init_status == 401 || init_status == 403 {
            return Err(StorageError::AccessDenied(init_text));
        }
        if !(200..300).contains(&init_status) {
            return Err(StorageError::RemoteStatus {
                status: init_status,
                body: init_text,
            });
        }
        let upload_id = xml::parse_s3_initiate_multipart(&init_text).ok_or_else(|| {
            StorageError::ParseXml("missing UploadId in CreateMultipartUpload response".into())
        })?;

        let part_size = self.config.multipart_part_size.max(1);
        let mut completed_parts = Vec::new();
        for (idx, chunk) in bytes.chunks(part_size).enumerate() {
            let part_number = (idx + 1) as u32;
            let part_query = format!(
                "partNumber={part_number}&uploadId={}",
                utf8_percent_encode(&upload_id, S3_QUERY_ENCODE_SET)
            );
            let part_url = build_s3_url(
                &self.config.endpoint,
                &self.config.bucket,
                Some(key),
                self.config.path_style,
                Some(&part_query),
            )?;
            let preview = format!("<part {part_number}, {} bytes>", chunk.len());
            let part_res = self
                .send_traced(
                    "UploadPart",
                    reqwest::Method::PUT,
                    part_url,
                    chunk.to_vec(),
                    Vec::new(),
                    Some(preview),
                )
                .await;
            let (status, headers, resp_bytes, trace) = match part_res {
                Ok(ok) => ok,
                Err(e) => {
                    let _ = self.abort_multipart(key, &upload_id).await;
                    return Err(e);
                }
            };
            traces.push(trace);
            if !(200..300).contains(&status) {
                let _ = self.abort_multipart(key, &upload_id).await;
                return Err(StorageError::RemoteStatus {
                    status,
                    body: String::from_utf8_lossy(&resp_bytes).into_owned(),
                });
            }
            let etag = Self::header_value(&headers, "etag")
                .map(|v| xml::normalize_etag(&v))
                .unwrap_or_default();
            completed_parts.push((part_number, etag));
        }

        let complete_xml = xml::build_s3_complete_multipart_xml(&completed_parts);
        let complete_query = format!(
            "uploadId={}",
            utf8_percent_encode(&upload_id, S3_QUERY_ENCODE_SET)
        );
        let complete_url = build_s3_url(
            &self.config.endpoint,
            &self.config.bucket,
            Some(key),
            self.config.path_style,
            Some(&complete_query),
        )?;
        let (c_status, c_headers, c_bytes, c_trace) = self
            .send_traced(
                "CompleteMultipartUpload",
                reqwest::Method::POST,
                complete_url,
                complete_xml.into_bytes(),
                vec![("content-type".into(), "application/xml".into())],
                None,
            )
            .await?;
        traces.push(c_trace);
        let c_text = String::from_utf8_lossy(&c_bytes).into_owned();
        if !(200..300).contains(&c_status) {
            let _ = self.abort_multipart(key, &upload_id).await;
            return Err(StorageError::RemoteStatus {
                status: c_status,
                body: c_text,
            });
        }
        let etag = xml::extract_xml_text(&c_text, "ETag")
            .map(|e| xml::normalize_etag(&e))
            .or_else(|| Self::header_value(&c_headers, "etag").map(|v| xml::normalize_etag(&v)))
            .unwrap_or_default();
        Ok((etag, traces))
    }

    async fn abort_multipart(&self, key: &str, upload_id: &str) -> Result<(), StorageError> {
        let query = format!(
            "uploadId={}",
            utf8_percent_encode(upload_id, S3_QUERY_ENCODE_SET)
        );
        let url = build_s3_url(
            &self.config.endpoint,
            &self.config.bucket,
            Some(key),
            self.config.path_style,
            Some(&query),
        )?;
        let _ = self
            .send_traced(
                "AbortMultipartUpload",
                reqwest::Method::DELETE,
                url,
                Vec::new(),
                Vec::new(),
                None,
            )
            .await?;
        Ok(())
    }

    /// Deletes a single object or empty folder marker.
    pub async fn delete_object(&self, key: &str) -> Result<WireTraceEvent, StorageError> {
        let url = build_s3_url(
            &self.config.endpoint,
            &self.config.bucket,
            Some(key),
            self.config.path_style,
            None,
        )?;
        let (status, _headers, bytes, trace) = self
            .send_traced(
                "DeleteObject",
                reqwest::Method::DELETE,
                url,
                Vec::new(),
                Vec::new(),
                None,
            )
            .await?;
        if status == 401 || status == 403 {
            return Err(StorageError::AccessDenied(
                String::from_utf8_lossy(&bytes).into_owned(),
            ));
        }
        if status != 404 && !(200..300).contains(&status) {
            return Err(StorageError::RemoteStatus {
                status,
                body: String::from_utf8_lossy(&bytes).into_owned(),
            });
        }
        Ok(trace)
    }

    /// Executes any [`S3Operation`] directly in Debug Mode, returning non-2xx responses
    /// (such as R2 `501 NotImplemented` on `PutObjectAcl`) verbatim without failing.
    pub async fn execute_debug(
        &self,
        op: S3Operation,
        key: Option<&str>,
        prefix: &str,
        extra_query: Option<&str>,
        extra_headers: Vec<(String, String)>,
        body: Vec<u8>,
    ) -> Result<StorageDebugResponse, StorageError> {
        let bucket = if op.needs_bucket() {
            self.config.bucket.as_str()
        } else {
            ""
        };
        let obj_key = op.needs_key().then_some(key.unwrap_or_default());
        let query = match extra_query {
            Some(q) if !q.trim().is_empty() => Some(q.trim().to_string()),
            _ => op.default_query(prefix),
        };
        let url = build_s3_url(
            &self.config.endpoint,
            bucket,
            obj_key,
            self.config.path_style,
            query.as_deref(),
        )?;
        let method = reqwest::Method::from_bytes(op.method().as_bytes())
            .map_err(|e| StorageError::InvalidConfig(e.to_string()))?;
        let (status, headers, resp_bytes, trace) = self
            .send_traced(op.label(), method, url, body, extra_headers, None)
            .await?;
        let resp_body = preview_bytes(&resp_bytes, 256 * 1024);
        let parsed_entries = if (200..300).contains(&status) {
            match op {
                S3Operation::ListBuckets => xml::parse_s3_list_buckets(&resp_body),
                S3Operation::ListObjectsV2 => {
                    xml::parse_s3_list_objects_v2(&resp_body, prefix).entries
                }
                _ => Vec::new(),
            }
        } else {
            Vec::new()
        };
        let sigv4 = trace.sigv4.clone();
        let elapsed_ms = trace.elapsed_ms;
        Ok(StorageDebugResponse {
            status,
            elapsed_ms,
            headers,
            body: truncate_preview(&resp_body, 256 * 1024),
            sigv4,
            parsed_entries,
            trace,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{header, header_exists, method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn test_client(uri: &str, region: &str) -> S3Client {
        S3Client::new(
            Client::builder().no_proxy().build().unwrap(),
            S3ClientConfig::new(
                uri.into(),
                "my-bucket".into(),
                region.into(),
                true,
                "AKIAEXAMPLE".into(),
                "SECRETEXAMPLE".into(),
                String::new(),
            ),
        )
        .unwrap()
    }

    #[tokio::test]
    async fn lists_objects_with_delimiter_and_captures_sigv4_trace() {
        let server = MockServer::start().await;
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<ListBucketResult>
  <IsTruncated>false</IsTruncated>
  <CommonPrefixes><Prefix>uploads/sub/</Prefix></CommonPrefixes>
  <Contents>
    <Key>uploads/readme.md</Key>
    <ETag>"etag-readme"</ETag>
    <Size>12</Size>
  </Contents>
</ListBucketResult>"#;

        Mock::given(method("GET"))
            .and(path("/my-bucket"))
            .and(query_param("list-type", "2"))
            .and(query_param("delimiter", "/"))
            .and(header_exists("authorization"))
            .respond_with(ResponseTemplate::new(200).set_body_string(xml))
            .mount(&server)
            .await;

        let client = test_client(&server.uri(), "auto");
        let (list, trace) = client.list_objects("uploads/", None).await.unwrap();
        assert_eq!(list.entries.len(), 2);
        assert!(list.entries[0].is_dir);
        assert_eq!(list.entries[0].name, "sub/");
        assert_eq!(list.entries[1].name, "readme.md");
        assert_eq!(trace.status, 200);
        assert!(
            trace
                .sigv4
                .as_ref()
                .unwrap()
                .credential_scope
                .contains("/auto/s3/aws4_request")
        );
        assert!(trace.curl.starts_with("curl -i -X GET "));
    }

    #[tokio::test]
    async fn bounded_get_sends_range_header_and_debug_surfaces_501() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/my-bucket/big.txt"))
            .and(header("range", "bytes=0-15"))
            .respond_with(ResponseTemplate::new(206).set_body_bytes(b"0123456789abcdef"))
            .mount(&server)
            .await;

        Mock::given(method("PUT"))
            .and(path("/my-bucket/big.txt"))
            .and(query_param("acl", ""))
            .respond_with(
                ResponseTemplate::new(501)
                    .set_body_string("<Error><Code>NotImplemented</Code></Error>"),
            )
            .mount(&server)
            .await;

        let client = test_client(&server.uri(), "auto");
        let (bytes, trace) = client.get_object("big.txt", Some(16)).await.unwrap();
        assert_eq!(bytes, b"0123456789abcdef");
        assert_eq!(trace.status, 206);

        let dbg = client
            .execute_debug(
                S3Operation::PutObjectAcl,
                Some("big.txt"),
                "",
                None,
                Vec::new(),
                Vec::new(),
            )
            .await
            .unwrap();
        assert_eq!(dbg.status, 501);
        assert!(dbg.body.contains("NotImplemented"));
        assert!(dbg.sigv4.is_some());
    }

    #[tokio::test]
    async fn put_object_uses_multipart_upload_above_threshold() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/my-bucket/large.bin"))
            .and(query_param("uploads", ""))
            .respond_with(ResponseTemplate::new(200).set_body_string(
                "<InitiateMultipartUploadResult><UploadId>u-42</UploadId></InitiateMultipartUploadResult>",
            ))
            .mount(&server)
            .await;

        Mock::given(method("PUT"))
            .and(path("/my-bucket/large.bin"))
            .and(query_param("partNumber", "1"))
            .and(query_param("uploadId", "u-42"))
            .respond_with(ResponseTemplate::new(200).insert_header("etag", "\"p1\""))
            .mount(&server)
            .await;

        Mock::given(method("PUT"))
            .and(path("/my-bucket/large.bin"))
            .and(query_param("partNumber", "2"))
            .and(query_param("uploadId", "u-42"))
            .respond_with(ResponseTemplate::new(200).insert_header("etag", "\"p2\""))
            .mount(&server)
            .await;

        Mock::given(method("POST"))
            .and(path("/my-bucket/large.bin"))
            .and(query_param("uploadId", "u-42"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_string("<CompleteMultipartUploadResult><ETag>\"final-etag\"</ETag></CompleteMultipartUploadResult>"),
            )
            .mount(&server)
            .await;

        let mut cfg = S3ClientConfig::new(
            server.uri(),
            "my-bucket".into(),
            "us-east-1".into(),
            true,
            "AKIA".into(),
            "SECRET".into(),
            String::new(),
        );
        cfg.multipart_threshold = 4;
        cfg.multipart_part_size = 4;
        let client = S3Client::new(Client::builder().no_proxy().build().unwrap(), cfg).unwrap();

        let (etag, traces) = client
            .put_object(
                "large.bin",
                b"abcdefgh".to_vec(),
                "application/octet-stream",
            )
            .await
            .unwrap();
        assert_eq!(etag, "final-etag");
        assert_eq!(traces.len(), 4);
        assert_eq!(traces[0].operation, "CreateMultipartUpload");
        assert_eq!(traces[1].operation, "UploadPart");
        assert_eq!(traces[2].operation, "UploadPart");
        assert_eq!(traces[3].operation, "CompleteMultipartUpload");
    }

    #[tokio::test]
    async fn head_and_delete_objects() {
        let server = MockServer::start().await;
        Mock::given(method("HEAD"))
            .and(path("/my-bucket/info.json"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("etag", "\"h1\"")
                    .insert_header("content-type", "application/json")
                    .insert_header("content-length", "25"),
            )
            .mount(&server)
            .await;
        Mock::given(method("DELETE"))
            .and(path("/my-bucket/info.json"))
            .respond_with(ResponseTemplate::new(204))
            .mount(&server)
            .await;

        let client = test_client(&server.uri(), "us-east-1");
        let (entry, _) = client.head_object("info.json").await.unwrap();
        assert_eq!(entry.etag, "h1");
        assert_eq!(entry.content_type, "application/json");
        let del_trace = client.delete_object("info.json").await.unwrap();
        assert_eq!(del_trace.status, 204);
    }
}
