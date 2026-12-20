//! WebDAV debugging & file browser client reusing `reqwest` and `auth::digest`.

use std::time::Instant;

use reqwest::{Client, Method};
use serde::{Deserialize, Serialize};
use url::Url;

use crate::auth::digest;
use crate::model::now_ms;
use crate::storage::xml;
use crate::storage::{
    StorageDebugResponse, StorageEntry, StorageError, StorageProtocol, WireTraceEvent, format_curl,
    preview_bytes, truncate_preview,
};

pub const DEFAULT_PROPFIND_BODY: &str = r#"<?xml version="1.0" encoding="utf-8" ?>
<D:propfind xmlns:D="DAV:">
  <D:prop>
    <D:getetag/>
    <D:getcontentlength/>
    <D:getcontenttype/>
    <D:getlastmodified/>
    <D:resourcetype/>
  </D:prop>
</D:propfind>"#;

const MAX_TRACE_PREVIEW_BYTES: usize = 8 * 1024;

/// Common WebDAV server presets for quick onboarding in Simple Mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WebDavPreset {
    #[default]
    Nextcloud,
    Synology,
    Jianguoyun,
    Custom,
}

impl WebDavPreset {
    pub const ALL: [Self; 4] = [
        Self::Nextcloud,
        Self::Synology,
        Self::Jianguoyun,
        Self::Custom,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Nextcloud => "Nextcloud",
            Self::Synology => "Synology NAS",
            Self::Jianguoyun => "Jianguoyun",
            Self::Custom => "Custom",
        }
    }

    pub const fn url_placeholder(self) -> &'static str {
        match self {
            Self::Nextcloud => "https://cloud.example.com/remote.php/dav/files/user/",
            Self::Synology => "https://nas.local:5006/",
            Self::Jianguoyun => "https://dav.jianguoyun.com/dav/",
            Self::Custom => "https://dav.example.com/",
        }
    }
}

/// Authentication scheme for WebDAV requests.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WebDavAuthMode {
    #[default]
    Basic,
    Digest,
    Bearer,
    None,
}

impl WebDavAuthMode {
    pub const ALL: [Self; 4] = [Self::Basic, Self::Digest, Self::Bearer, Self::None];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Basic => "Basic",
            Self::Digest => "Digest",
            Self::Bearer => "Bearer",
            Self::None => "None",
        }
    }
}

/// HTTP/WebDAV methods offered in Debug Mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum WebDavMethod {
    #[default]
    Propfind,
    Mkcol,
    Put,
    Get,
    Delete,
    Move,
    Copy,
    Lock,
    Unlock,
    Options,
}

impl WebDavMethod {
    pub const ALL: [Self; 10] = [
        Self::Propfind,
        Self::Mkcol,
        Self::Put,
        Self::Get,
        Self::Delete,
        Self::Move,
        Self::Copy,
        Self::Lock,
        Self::Unlock,
        Self::Options,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Propfind => "PROPFIND",
            Self::Mkcol => "MKCOL",
            Self::Put => "PUT",
            Self::Get => "GET",
            Self::Delete => "DELETE",
            Self::Move => "MOVE",
            Self::Copy => "COPY",
            Self::Lock => "LOCK",
            Self::Unlock => "UNLOCK",
            Self::Options => "OPTIONS",
        }
    }

    pub const fn uses_depth(self) -> bool {
        matches!(self, Self::Propfind | Self::Copy | Self::Lock)
    }
}

/// WebDAV `Depth` header value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WebDavDepth {
    Zero,
    #[default]
    One,
    Infinity,
}

impl WebDavDepth {
    pub const ALL: [Self; 3] = [Self::Zero, Self::One, Self::Infinity];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Zero => "0",
            Self::One => "1",
            Self::Infinity => "infinity",
        }
    }
}

/// Runtime configuration for [`WebDavClient`].
#[derive(Clone)]
pub struct WebDavClientConfig {
    pub base_url: String,
    pub auth_mode: WebDavAuthMode,
    pub username: String,
    pub password: String,
}

impl std::fmt::Debug for WebDavClientConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WebDavClientConfig")
            .field("base_url", &self.base_url)
            .field("auth_mode", &self.auth_mode)
            .field("username", &self.username)
            .finish_non_exhaustive()
    }
}

/// Lightweight WebDAV client supporting lazy `Depth: 1` browsing, recursive `MKCOL`,
/// Basic/Bearer/Digest authentication, and full HTTP Wire Traces.
pub struct WebDavClient {
    client: Client,
    base_url: Url,
    auth_mode: WebDavAuthMode,
    username: String,
    password: String,
}

impl WebDavClient {
    pub fn new(client: Client, config: WebDavClientConfig) -> Result<Self, StorageError> {
        let trimmed = config.base_url.trim().trim_end_matches('/');
        if trimmed.is_empty() {
            return Err(StorageError::InvalidConfig(
                "WebDAV base URL is required".into(),
            ));
        }
        let base_url = Url::parse(&format!("{trimmed}/"))
            .map_err(|e| StorageError::InvalidConfig(format!("invalid WebDAV URL: {e}")))?;
        Ok(Self {
            client,
            base_url,
            auth_mode: config.auth_mode,
            username: config.username,
            password: config.password,
        })
    }

    fn item_url(&self, rel_path: &str) -> Result<Url, StorageError> {
        let rel = rel_path.trim().trim_start_matches('/');
        self.base_url
            .join(rel)
            .map_err(|e| StorageError::InvalidConfig(e.to_string()))
    }

    fn build_request_headers(
        &self,
        extra: Vec<(String, String)>,
        digest_header: Option<String>,
    ) -> Vec<(String, String)> {
        let mut headers = extra;
        let has_auth = headers
            .iter()
            .any(|(k, _)| k.eq_ignore_ascii_case("authorization"));
        if !has_auth {
            match self.auth_mode {
                WebDavAuthMode::Basic => {
                    if !self.username.is_empty() || !self.password.is_empty() {
                        use base64::Engine as _;
                        let encoded = base64::engine::general_purpose::STANDARD
                            .encode(format!("{}:{}", self.username, self.password));
                        headers.push(("Authorization".into(), format!("Basic {encoded}")));
                    }
                }
                WebDavAuthMode::Bearer => {
                    if !self.password.is_empty() {
                        headers.push(("Authorization".into(), format!("Bearer {}", self.password)));
                    }
                }
                WebDavAuthMode::Digest => {
                    if let Some(auth) = digest_header {
                        headers.push(("Authorization".into(), auth));
                    }
                }
                WebDavAuthMode::None => {}
            }
        }
        headers
    }

    async fn send_once(
        &self,
        method: &Method,
        url: &Url,
        headers: &[(String, String)],
        body: &[u8],
    ) -> Result<reqwest::Response, StorageError> {
        let mut req = self.client.request(method.clone(), url.clone());
        for (k, v) in headers {
            req = req.header(k, v);
        }
        if !body.is_empty() {
            req = req.body(body.to_vec());
        }
        req.send()
            .await
            .map_err(|e| StorageError::Http(e.to_string()))
    }

    async fn send_traced(
        &self,
        operation: &str,
        method: Method,
        url: Url,
        extra_headers: Vec<(String, String)>,
        body: Vec<u8>,
    ) -> Result<(u16, Vec<(String, String)>, Vec<u8>, WireTraceEvent), StorageError> {
        let mut headers = self.build_request_headers(extra_headers.clone(), None);
        let started = Instant::now();
        let mut resp = self.send_once(&method, &url, &headers, &body).await?;

        // Perform one Digest challenge-response retry when configured for Digest auth.
        if resp.status().as_u16() == 401 && self.auth_mode == WebDavAuthMode::Digest {
            let challenges: Vec<&str> = resp
                .headers()
                .get_all(reqwest::header::WWW_AUTHENTICATE)
                .iter()
                .filter_map(|v| v.to_str().ok())
                .collect();
            if let Some(challenge) = digest::pick_challenge(challenges) {
                let uri = match url.query() {
                    Some(q) => format!("{}?{q}", url.path()),
                    None => url.path().to_string(),
                };
                let cnonce = digest::new_cnonce();
                if let Some(auth_val) = digest::authorization(
                    &challenge,
                    &self.username,
                    &self.password,
                    method.as_str(),
                    &uri,
                    &cnonce,
                ) {
                    headers = self.build_request_headers(extra_headers, Some(auth_val));
                    resp = self.send_once(&method, &url, &headers, &body).await?;
                }
            }
        }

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

        let redacted_headers: Vec<(String, String)> = headers
            .iter()
            .map(|(k, v)| {
                if k.eq_ignore_ascii_case("authorization") && v.starts_with("Basic ") {
                    (k.clone(), "Basic ***".into())
                } else {
                    (k.clone(), v.clone())
                }
            })
            .collect();
        let curl = format_curl(
            method.as_str(),
            url.as_str(),
            &redacted_headers,
            (!body.is_empty() && body.len() <= MAX_TRACE_PREVIEW_BYTES)
                .then(|| String::from_utf8_lossy(&body).into_owned())
                .as_deref(),
        );
        let trace = WireTraceEvent {
            timestamp_ms: now_ms(),
            protocol: StorageProtocol::WebDav,
            operation: operation.to_string(),
            method: method.as_str().to_string(),
            url: url.to_string(),
            request_headers: redacted_headers,
            request_body_preview: preview_bytes(&body, MAX_TRACE_PREVIEW_BYTES),
            status,
            elapsed_ms,
            response_headers: resp_headers.clone(),
            response_preview: preview_bytes(&bytes, MAX_TRACE_PREVIEW_BYTES),
            sigv4: None,
            curl,
        };
        Ok((status, resp_headers, bytes, trace))
    }

    /// Lists a single directory level using `PROPFIND` with `Depth: 1`.
    pub async fn list_dir(
        &self,
        rel_path: &str,
    ) -> Result<(Vec<StorageEntry>, WireTraceEvent), StorageError> {
        let trimmed = rel_path.trim().trim_matches('/');
        let dir_rel = if trimmed.is_empty() {
            String::new()
        } else {
            format!("{trimmed}/")
        };
        let url = self.item_url(&dir_rel)?;
        let propfind = Method::from_bytes(b"PROPFIND")
            .map_err(|e| StorageError::InvalidConfig(e.to_string()))?;
        let extra = vec![
            ("Depth".into(), WebDavDepth::One.as_str().into()),
            (
                "Content-Type".into(),
                "application/xml; charset=utf-8".into(),
            ),
        ];
        let (status, _headers, bytes, trace) = self
            .send_traced(
                "PROPFIND",
                propfind,
                url,
                extra,
                DEFAULT_PROPFIND_BODY.as_bytes().to_vec(),
            )
            .await?;
        let text = String::from_utf8_lossy(&bytes).into_owned();
        if status == 401 || status == 403 {
            return Err(StorageError::AccessDenied(text));
        }
        if status == 404 {
            return Err(StorageError::NotFound(dir_rel));
        }
        if !(200..300).contains(&status) {
            return Err(StorageError::RemoteStatus { status, body: text });
        }
        let entries = xml::parse_webdav_multistatus(&text, self.base_url.path(), trimmed);
        Ok((entries, trace))
    }

    /// Creates a directory (and any missing parent segments) via `MKCOL`.
    pub async fn mkdir(&self, rel_path: &str) -> Result<Vec<WireTraceEvent>, StorageError> {
        let mkcol =
            Method::from_bytes(b"MKCOL").map_err(|e| StorageError::InvalidConfig(e.to_string()))?;
        let mut traces = Vec::new();
        let mut prefix = String::new();
        for seg in rel_path.split('/').filter(|s| !s.is_empty()) {
            prefix.push_str(seg);
            prefix.push('/');
            let url = self.item_url(&prefix)?;
            let (status, _headers, bytes, trace) = self
                .send_traced("MKCOL", mkcol.clone(), url, Vec::new(), Vec::new())
                .await?;
            traces.push(trace);
            if status == 401 || status == 403 {
                return Err(StorageError::AccessDenied(
                    String::from_utf8_lossy(&bytes).into_owned(),
                ));
            }
            // 201 Created and 405 Method Not Allowed (already exists) are both valid.
            if status != 405 && !(200..300).contains(&status) {
                return Err(StorageError::RemoteStatus {
                    status,
                    body: String::from_utf8_lossy(&bytes).into_owned(),
                });
            }
        }
        Ok(traces)
    }

    /// Downloads a file, optionally bounded via HTTP `Range` for fast Explorer previews.
    pub async fn get_file(
        &self,
        rel_path: &str,
        max_bytes: Option<usize>,
    ) -> Result<(Vec<u8>, WireTraceEvent), StorageError> {
        let url = self.item_url(rel_path)?;
        let mut extra = Vec::new();
        if let Some(limit) = max_bytes
            && limit > 0
        {
            extra.push(("Range".into(), format!("bytes=0-{}", limit - 1)));
        }
        let (status, _headers, bytes, trace) = self
            .send_traced("GET", Method::GET, url, extra, Vec::new())
            .await?;
        if status == 404 {
            return Err(StorageError::NotFound(rel_path.to_string()));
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

    /// Uploads a file, creating parent collections first when needed.
    pub async fn put_file(
        &self,
        rel_path: &str,
        bytes: Vec<u8>,
        content_type: &str,
    ) -> Result<(String, Vec<WireTraceEvent>), StorageError> {
        let mut traces = Vec::new();
        if let Some((parent, _)) = rel_path.trim_matches('/').rsplit_once('/')
            && !parent.is_empty()
        {
            traces.extend(self.mkdir(parent).await?);
        }
        let url = self.item_url(rel_path)?;
        let ct = if content_type.trim().is_empty() {
            "application/octet-stream"
        } else {
            content_type.trim()
        };
        let extra = vec![("Content-Type".into(), ct.to_string())];
        let (status, headers, resp_bytes, trace) = self
            .send_traced("PUT", Method::PUT, url, extra, bytes)
            .await?;
        traces.push(trace);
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
        let etag = headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("etag"))
            .map(|(_, v)| xml::normalize_etag(v))
            .unwrap_or_default();
        Ok((etag, traces))
    }

    /// Deletes a file or collection.
    pub async fn delete(&self, rel_path: &str) -> Result<WireTraceEvent, StorageError> {
        let url = self.item_url(rel_path)?;
        let (status, _headers, bytes, trace) = self
            .send_traced("DELETE", Method::DELETE, url, Vec::new(), Vec::new())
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

    /// Executes an arbitrary WebDAV method in Debug Mode, returning raw XML plus parsed
    /// Multi-Status entries when the response is `207`.
    pub async fn execute_debug(
        &self,
        method: WebDavMethod,
        rel_path: &str,
        depth: WebDavDepth,
        extra_headers: Vec<(String, String)>,
        body: Vec<u8>,
    ) -> Result<StorageDebugResponse, StorageError> {
        let url = self.item_url(rel_path)?;
        let req_method = Method::from_bytes(method.as_str().as_bytes())
            .map_err(|e| StorageError::InvalidConfig(e.to_string()))?;
        let mut headers = extra_headers;
        if method.uses_depth() && !headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("depth")) {
            headers.push(("Depth".into(), depth.as_str().into()));
        }
        if !body.is_empty()
            && !headers
                .iter()
                .any(|(k, _)| k.eq_ignore_ascii_case("content-type"))
        {
            headers.push((
                "Content-Type".into(),
                "application/xml; charset=utf-8".into(),
            ));
        }
        let (status, resp_headers, resp_bytes, trace) = self
            .send_traced(method.as_str(), req_method, url, headers, body)
            .await?;
        let resp_body = preview_bytes(&resp_bytes, 256 * 1024);
        let parsed_entries = if status == 207 {
            xml::parse_webdav_multistatus(&resp_body, self.base_url.path(), "")
        } else {
            Vec::new()
        };
        let elapsed_ms = trace.elapsed_ms;
        Ok(StorageDebugResponse {
            status,
            elapsed_ms,
            headers: resp_headers,
            body: truncate_preview(&resp_body, 256 * 1024),
            sigv4: None,
            parsed_entries,
            trace,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[tokio::test]
    async fn webdav_list_dir_uses_depth_1_and_parses_multistatus() {
        let server = MockServer::start().await;
        let xml = r#"<?xml version="1.0" encoding="utf-8"?>
<d:multistatus xmlns:d="DAV:">
  <d:response>
    <d:href>/dav/</d:href>
    <d:propstat><d:prop><d:resourcetype><d:collection/></d:resourcetype></d:prop></d:propstat>
  </d:response>
  <d:response>
    <d:href>/dav/notes.md</d:href>
    <d:propstat>
      <d:prop>
        <d:getetag>"dav-1"</d:getetag>
        <d:getcontentlength>99</d:getcontentlength>
        <d:resourcetype/>
      </d:prop>
    </d:propstat>
  </d:response>
</d:multistatus>"#;

        Mock::given(method("PROPFIND"))
            .and(path("/dav/"))
            .and(header("depth", "1"))
            .respond_with(ResponseTemplate::new(207).set_body_string(xml))
            .mount(&server)
            .await;

        let client = WebDavClient::new(
            Client::builder().no_proxy().build().unwrap(),
            WebDavClientConfig {
                base_url: format!("{}/dav", server.uri()),
                auth_mode: WebDavAuthMode::Basic,
                username: "alice".into(),
                password: "secret".into(),
            },
        )
        .unwrap();

        let (entries, trace) = client.list_dir("").await.unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].name, "notes.md");
        assert_eq!(entries[0].etag, "dav-1");
        assert_eq!(trace.status, 207);
        assert!(trace.curl.contains("Basic ***"));

        let dbg = client
            .execute_debug(
                WebDavMethod::Propfind,
                "",
                WebDavDepth::One,
                Vec::new(),
                DEFAULT_PROPFIND_BODY.as_bytes().to_vec(),
            )
            .await
            .unwrap();
        assert_eq!(dbg.status, 207);
        assert_eq!(dbg.parsed_entries.len(), 1);
    }

    #[tokio::test]
    async fn webdav_digest_auth_retries_401_challenge() {
        let server = MockServer::start().await;
        // First call returns 401 with Digest challenge; retry with Authorization succeeds.
        Mock::given(method("GET"))
            .and(path("/dav/secret.txt"))
            .respond_with(ResponseTemplate::new(401).insert_header(
                "www-authenticate",
                "Digest realm=\"dav\", nonce=\"n1\", qop=\"auth\"",
            ))
            .up_to_n_times(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/dav/secret.txt"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(b"ok"))
            .mount(&server)
            .await;

        let client = WebDavClient::new(
            Client::builder().no_proxy().build().unwrap(),
            WebDavClientConfig {
                base_url: format!("{}/dav", server.uri()),
                auth_mode: WebDavAuthMode::Digest,
                username: "alice".into(),
                password: "pw".into(),
            },
        )
        .unwrap();

        let (bytes, trace) = client.get_file("secret.txt", None).await.unwrap();
        assert_eq!(bytes, b"ok");
        assert_eq!(trace.status, 200);
    }
}
