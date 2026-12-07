//! S3-compatible sync backend reusing `reqwest` and GetCat's built-in AWS SigV4 signer.

use percent_encoding::{AsciiSet, CONTROLS, utf8_percent_encode};
use reqwest::Client;
use url::Url;

use crate::auth::sigv4::{self, SigV4Config};
use crate::sync::{
    BoxFuture, RemoteObject, S3SyncConfig, SyncBackend, SyncError, extract_xml_blocks,
    extract_xml_text, normalize_etag,
};

const QUERY_ENCODE_SET: &AsciiSet = &CONTROLS
    .add(b' ')
    .add(b'"')
    .add(b'#')
    .add(b'%')
    .add(b'&')
    .add(b'+')
    .add(b'=')
    .add(b'?');

/// S3-compatible remote storage adapter (AWS S3, MinIO, R2, OSS, COS).
pub struct S3Backend {
    client: Client,
    config: S3SyncConfig,
    sigv4: SigV4Config,
}

impl S3Backend {
    pub fn new(
        client: Client,
        config: S3SyncConfig,
        access_key: String,
        secret_key: String,
        session_token: String,
    ) -> Result<Self, SyncError> {
        if config.endpoint.trim().is_empty() || config.bucket.trim().is_empty() {
            return Err(SyncError::InvalidConfig(
                "S3 endpoint and bucket are required".into(),
            ));
        }
        Url::parse(config.endpoint.trim())
            .map_err(|e| SyncError::InvalidConfig(format!("invalid S3 endpoint URL: {e}")))?;
        let sigv4 = SigV4Config {
            access_key,
            secret_key,
            session_token,
            region: if config.region.trim().is_empty() {
                "us-east-1".into()
            } else {
                config.region.trim().to_string()
            },
            service: "s3".into(),
        };
        Ok(Self {
            client,
            config,
            sigv4,
        })
    }

    fn normalized_prefix(&self) -> String {
        let p = self.config.prefix.trim().trim_matches('/');
        if p.is_empty() {
            String::new()
        } else {
            format!("{p}/")
        }
    }

    fn full_key(&self, rel_path: &str) -> String {
        let rel = rel_path.trim_start_matches('/');
        format!("{}{rel}", self.normalized_prefix())
    }

    fn bucket_url(&self, key: Option<&str>, query: Option<&str>) -> Result<Url, SyncError> {
        let base = self.config.endpoint.trim().trim_end_matches('/');
        let bucket = self.config.bucket.trim().trim_matches('/');
        let mut url = if self.config.path_style {
            match key {
                Some(k) => Url::parse(&format!("{base}/{bucket}/{k}"))
                    .map_err(|e| SyncError::InvalidConfig(e.to_string()))?,
                None => Url::parse(&format!("{base}/{bucket}"))
                    .map_err(|e| SyncError::InvalidConfig(e.to_string()))?,
            }
        } else {
            let mut u = Url::parse(base).map_err(|e| SyncError::InvalidConfig(e.to_string()))?;
            let host = u
                .host_str()
                .ok_or_else(|| SyncError::InvalidConfig("S3 endpoint has no host".into()))?
                .to_string();
            u.set_host(Some(&format!("{bucket}.{host}")))
                .map_err(|e| SyncError::InvalidConfig(e.to_string()))?;
            if let Some(k) = key {
                u.set_path(&format!("/{k}"));
            }
            u
        };
        if let Some(q) = query {
            url.set_query(Some(q));
            sigv4::normalize_query(&mut url);
        }
        Ok(url)
    }

    async fn send_signed(
        &self,
        method: reqwest::Method,
        url: Url,
        body: Vec<u8>,
        extra_headers: Vec<(String, String)>,
    ) -> Result<reqwest::Response, SyncError> {
        let payload_hash = sigv4::sha256_hex(&body);
        let amz_date = sigv4::amz_date_now();
        let mut headers = extra_headers;
        sigv4::sign_headers(
            &self.sigv4,
            method.as_str(),
            &url,
            &mut headers,
            &payload_hash,
            &amz_date,
        );
        let mut req = self.client.request(method, url);
        for (k, v) in headers {
            req = req.header(k, v);
        }
        if !body.is_empty() {
            req = req.body(body);
        }
        let resp = req
            .send()
            .await
            .map_err(|e| SyncError::Http(e.to_string()))?;
        Ok(resp)
    }
}

impl SyncBackend for S3Backend {
    fn list(&self) -> BoxFuture<'_, Result<Vec<RemoteObject>, SyncError>> {
        Box::pin(async move {
            let prefix = self.normalized_prefix();
            let mut objects = Vec::new();
            let mut continuation: Option<String> = None;

            loop {
                let mut query = format!(
                    "list-type=2&prefix={}",
                    utf8_percent_encode(&prefix, QUERY_ENCODE_SET)
                );
                if let Some(ref token) = continuation {
                    query.push_str("&continuation-token=");
                    query.push_str(&utf8_percent_encode(token, QUERY_ENCODE_SET).to_string());
                }
                let url = self.bucket_url(None, Some(&query))?;
                let resp = self
                    .send_signed(reqwest::Method::GET, url, Vec::new(), Vec::new())
                    .await?;
                let status = resp.status().as_u16();
                let text = resp
                    .text()
                    .await
                    .map_err(|e| SyncError::Http(e.to_string()))?;
                if status == 401 || status == 403 {
                    return Err(SyncError::AccessDenied);
                }
                if !(200..300).contains(&status) {
                    return Err(SyncError::RemoteStatus { status, body: text });
                }
                for block in extract_xml_blocks(&text, "Contents") {
                    let Some(key) = extract_xml_text(block, "Key") else {
                        continue;
                    };
                    let rel = key
                        .strip_prefix(&prefix)
                        .unwrap_or(&key)
                        .trim_start_matches('/')
                        .to_string();
                    if rel.is_empty() || rel.ends_with('/') {
                        continue;
                    }
                    let etag = extract_xml_text(block, "ETag")
                        .map(|e| normalize_etag(&e))
                        .unwrap_or_default();
                    let size = extract_xml_text(block, "Size")
                        .and_then(|s| s.parse::<u64>().ok())
                        .unwrap_or(0);
                    objects.push(RemoteObject {
                        path: rel,
                        etag,
                        size,
                    });
                }
                let truncated = extract_xml_text(&text, "IsTruncated")
                    .is_some_and(|v| v.eq_ignore_ascii_case("true"));
                if !truncated {
                    break;
                }
                continuation = extract_xml_text(&text, "NextContinuationToken");
                if continuation.is_none() {
                    break;
                }
            }
            Ok(objects)
        })
    }

    fn get<'a>(&'a self, path: &'a str) -> BoxFuture<'a, Result<(Vec<u8>, String), SyncError>> {
        Box::pin(async move {
            let key = self.full_key(path);
            let url = self.bucket_url(Some(&key), None)?;
            let resp = self
                .send_signed(reqwest::Method::GET, url, Vec::new(), Vec::new())
                .await?;
            let status = resp.status().as_u16();
            if status == 404 {
                return Err(SyncError::NotFound(path.to_string()));
            }
            if status == 401 || status == 403 {
                return Err(SyncError::AccessDenied);
            }
            let etag = resp
                .headers()
                .get("etag")
                .and_then(|v| v.to_str().ok())
                .map(normalize_etag)
                .unwrap_or_default();
            let bytes = resp
                .bytes()
                .await
                .map_err(|e| SyncError::Http(e.to_string()))?
                .to_vec();
            if !(200..300).contains(&status) {
                return Err(SyncError::RemoteStatus {
                    status,
                    body: String::from_utf8_lossy(&bytes).into_owned(),
                });
            }
            Ok((bytes, etag))
        })
    }

    fn put<'a>(
        &'a self,
        path: &'a str,
        bytes: Vec<u8>,
        if_match: Option<&'a str>,
        if_none_match: bool,
    ) -> BoxFuture<'a, Result<String, SyncError>> {
        Box::pin(async move {
            let key = self.full_key(path);
            let url = self.bucket_url(Some(&key), None)?;
            let mut extra = vec![("content-type".into(), "application/octet-stream".into())];
            if let Some(etag) = if_match {
                extra.push(("if-match".into(), format!("\"{etag}\"")));
            } else if if_none_match {
                extra.push(("if-none-match".into(), "*".into()));
            }
            let resp = self
                .send_signed(reqwest::Method::PUT, url, bytes, extra)
                .await?;
            let status = resp.status().as_u16();
            if status == 401 || status == 403 {
                return Err(SyncError::AccessDenied);
            }
            if status == 412 {
                return Err(SyncError::PreconditionFailed);
            }
            let etag = resp
                .headers()
                .get("etag")
                .and_then(|v| v.to_str().ok())
                .map(normalize_etag)
                .unwrap_or_default();
            if !(200..300).contains(&status) {
                let body = resp.text().await.unwrap_or_default();
                return Err(SyncError::RemoteStatus { status, body });
            }
            Ok(etag)
        })
    }

    fn delete<'a>(
        &'a self,
        path: &'a str,
        if_match: Option<&'a str>,
    ) -> BoxFuture<'a, Result<(), SyncError>> {
        Box::pin(async move {
            let key = self.full_key(path);
            let url = self.bucket_url(Some(&key), None)?;
            let mut extra = Vec::new();
            if let Some(etag) = if_match {
                extra.push(("if-match".into(), format!("\"{etag}\"")));
            }
            let resp = self
                .send_signed(reqwest::Method::DELETE, url, Vec::new(), extra)
                .await?;
            let status = resp.status().as_u16();
            if status == 404 {
                return Ok(());
            }
            if status == 401 || status == 403 {
                return Err(SyncError::AccessDenied);
            }
            if status == 412 {
                return Err(SyncError::PreconditionFailed);
            }
            if !(200..300).contains(&status) {
                let body = resp.text().await.unwrap_or_default();
                return Err(SyncError::RemoteStatus { status, body });
            }
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{header_exists, method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[tokio::test]
    async fn s3_backend_lists_gets_puts_with_sigv4_and_handles_412_and_403() {
        let server = MockServer::start().await;
        let list_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<ListBucketResult>
  <IsTruncated>false</IsTruncated>
  <Contents>
    <Key>team/requests/01J.json</Key>
    <ETag>"etag-1"</ETag>
    <Size>42</Size>
  </Contents>
</ListBucketResult>"#;

        Mock::given(method("GET"))
            .and(path("/my-bucket"))
            .and(query_param("list-type", "2"))
            .and(header_exists("authorization"))
            .and(header_exists("x-amz-date"))
            .respond_with(ResponseTemplate::new(200).set_body_string(list_xml))
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/my-bucket/team/requests/01J.json"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("etag", "\"etag-1\"")
                    .set_body_bytes(b"{\"version\":1}"),
            )
            .mount(&server)
            .await;

        Mock::given(method("PUT"))
            .and(path("/my-bucket/team/requests/01J.json"))
            .respond_with(ResponseTemplate::new(412))
            .mount(&server)
            .await;

        Mock::given(method("DELETE"))
            .and(path("/my-bucket/team/requests/01J.json"))
            .respond_with(ResponseTemplate::new(403))
            .mount(&server)
            .await;

        let backend = S3Backend::new(
            Client::builder().no_proxy().build().unwrap(),
            S3SyncConfig {
                provider_preset: crate::sync::S3ProviderPreset::Minio,
                endpoint: server.uri(),
                bucket: "my-bucket".into(),
                prefix: "team".into(),
                region: "us-east-1".into(),
                path_style: true,
                e2ee: false,
                read_only: false,
                trigger: crate::sync::SyncTriggerMode::Manual,
            },
            "AKIAEXAMPLE".into(),
            "SECRET".into(),
            String::new(),
        )
        .unwrap();

        let listed = backend.list().await.unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].path, "requests/01J.json");
        assert_eq!(listed[0].etag, "etag-1");

        let (bytes, etag) = backend.get("requests/01J.json").await.unwrap();
        assert_eq!(bytes, b"{\"version\":1}");
        assert_eq!(etag, "etag-1");

        assert!(matches!(
            backend
                .put("requests/01J.json", b"{}".to_vec(), Some("etag-1"), false)
                .await,
            Err(SyncError::PreconditionFailed)
        ));
        assert!(matches!(
            backend.delete("requests/01J.json", None).await,
            Err(SyncError::AccessDenied)
        ));
    }
}
