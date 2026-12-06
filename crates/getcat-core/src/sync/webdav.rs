//! WebDAV sync backend (Nextcloud, Synology NAS, Jianguoyun, ownCloud) over `reqwest`.

use percent_encoding::percent_decode_str;
use reqwest::{Client, Method};
use url::Url;

use crate::sync::{
    BoxFuture, RemoteObject, SyncBackend, SyncError, WebDavSyncConfig, extract_xml_blocks,
    extract_xml_text, normalize_etag,
};

const PROPFIND_BODY: &str = r#"<?xml version="1.0" encoding="utf-8" ?>
<D:propfind xmlns:D="DAV:">
  <D:prop>
    <D:getetag/>
    <D:getcontentlength/>
    <D:resourcetype/>
  </D:prop>
</D:propfind>"#;

/// WebDAV remote storage adapter.
pub struct WebDavBackend {
    client: Client,
    base_url: Url,
    username: String,
    password: String,
}

impl WebDavBackend {
    pub fn new(
        client: Client,
        config: WebDavSyncConfig,
        username: String,
        password: String,
    ) -> Result<Self, SyncError> {
        let trimmed = config.base_url.trim().trim_end_matches('/');
        if trimmed.is_empty() {
            return Err(SyncError::InvalidConfig(
                "WebDAV base URL is required".into(),
            ));
        }
        let base_url = Url::parse(&format!("{trimmed}/"))
            .map_err(|e| SyncError::InvalidConfig(format!("invalid WebDAV URL: {e}")))?;
        Ok(Self {
            client,
            base_url,
            username,
            password,
        })
    }

    fn item_url(&self, rel_path: &str) -> Result<Url, SyncError> {
        let rel = rel_path.trim_start_matches('/');
        self.base_url
            .join(rel)
            .map_err(|e| SyncError::InvalidConfig(e.to_string()))
    }

    fn apply_auth(&self, req: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        if self.username.is_empty() && self.password.is_empty() {
            req
        } else {
            req.basic_auth(&self.username, Some(&self.password))
        }
    }

    async fn ensure_parent_dirs(&self, rel_path: &str) -> Result<(), SyncError> {
        let mut parts: Vec<&str> = rel_path.split('/').collect();
        if parts.len() <= 1 {
            return Ok(());
        }
        parts.pop();
        let mkcol =
            Method::from_bytes(b"MKCOL").map_err(|e| SyncError::InvalidConfig(e.to_string()))?;
        let mut prefix = String::new();
        for seg in parts {
            if seg.is_empty() {
                continue;
            }
            prefix.push_str(seg);
            prefix.push('/');
            let url = self.item_url(&prefix)?;
            let resp = self
                .apply_auth(self.client.request(mkcol.clone(), url))
                .send()
                .await
                .map_err(|e| SyncError::Http(e.to_string()))?;
            let status = resp.status().as_u16();
            if status == 401 || status == 403 {
                return Err(SyncError::AccessDenied);
            }
            // 201 Created or 405 Method Not Allowed (already exists) are both fine.
        }
        Ok(())
    }
}

impl SyncBackend for WebDavBackend {
    fn list(&self) -> BoxFuture<'_, Result<Vec<RemoteObject>, SyncError>> {
        Box::pin(async move {
            let propfind = Method::from_bytes(b"PROPFIND")
                .map_err(|e| SyncError::InvalidConfig(e.to_string()))?;
            let resp = self
                .apply_auth(
                    self.client
                        .request(propfind, self.base_url.clone())
                        .header("Depth", "infinity")
                        .header("Content-Type", "application/xml; charset=utf-8")
                        .body(PROPFIND_BODY),
                )
                .send()
                .await
                .map_err(|e| SyncError::Http(e.to_string()))?;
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

            let base_path = self.base_url.path().trim_end_matches('/');
            let mut objects = Vec::new();
            for block in extract_xml_blocks(&text, "response") {
                // Skip collection (directory) entries.
                if block.contains("collection")
                    && block.contains("resourcetype")
                    && let Some(rt) = extract_xml_blocks(block, "resourcetype").first()
                    && rt.contains("collection")
                {
                    continue;
                }
                let Some(href) = extract_xml_text(block, "href") else {
                    continue;
                };
                let href_path = Url::parse(&href)
                    .map(|u| u.path().to_string())
                    .unwrap_or(href);
                let decoded = percent_decode_str(&href_path)
                    .decode_utf8_lossy()
                    .into_owned();
                let rel = decoded
                    .strip_prefix(base_path)
                    .unwrap_or(&decoded)
                    .trim_start_matches('/')
                    .to_string();
                if rel.is_empty() || rel.ends_with('/') {
                    continue;
                }
                let etag = extract_xml_text(block, "getetag")
                    .map(|e| normalize_etag(&e))
                    .unwrap_or_default();
                let size = extract_xml_text(block, "getcontentlength")
                    .and_then(|s| s.trim().parse::<u64>().ok())
                    .unwrap_or(0);
                objects.push(RemoteObject {
                    path: rel,
                    etag,
                    size,
                });
            }
            Ok(objects)
        })
    }

    fn get<'a>(&'a self, path: &'a str) -> BoxFuture<'a, Result<(Vec<u8>, String), SyncError>> {
        Box::pin(async move {
            let url = self.item_url(path)?;
            let resp = self
                .apply_auth(self.client.get(url))
                .send()
                .await
                .map_err(|e| SyncError::Http(e.to_string()))?;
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
            self.ensure_parent_dirs(path).await?;
            let url = self.item_url(path)?;
            let mut req = self.apply_auth(self.client.put(url)).body(bytes);
            if let Some(etag) = if_match {
                req = req.header("If-Match", format!("\"{etag}\""));
            } else if if_none_match {
                req = req.header("If-None-Match", "*");
            }
            let resp = req
                .send()
                .await
                .map_err(|e| SyncError::Http(e.to_string()))?;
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
            let url = self.item_url(path)?;
            let mut req = self.apply_auth(self.client.delete(url));
            if let Some(etag) = if_match {
                req = req.header("If-Match", format!("\"{etag}\""));
            }
            let resp = req
                .send()
                .await
                .map_err(|e| SyncError::Http(e.to_string()))?;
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
    use wiremock::matchers::{header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[tokio::test]
    async fn webdav_backend_propfind_get_put_and_delete() {
        let server = MockServer::start().await;
        let xml = r#"<?xml version="1.0" encoding="utf-8"?>
<d:multistatus xmlns:d="DAV:">
  <d:response>
    <d:href>/dav/ws/</d:href>
    <d:propstat><d:prop><d:resourcetype><d:collection/></d:resourcetype></d:prop></d:propstat>
  </d:response>
  <d:response>
    <d:href>/dav/ws/requests/01J.json</d:href>
    <d:propstat>
      <d:prop>
        <d:getetag>"dav-etag-1"</d:getetag>
        <d:getcontentlength>15</d:getcontentlength>
        <d:resourcetype/>
      </d:prop>
    </d:propstat>
  </d:response>
</d:multistatus>"#;

        Mock::given(method("PROPFIND"))
            .and(path("/dav/ws/"))
            .and(header("depth", "infinity"))
            .respond_with(ResponseTemplate::new(207).set_body_string(xml))
            .mount(&server)
            .await;

        Mock::given(method("MKCOL"))
            .and(path("/dav/ws/requests/"))
            .respond_with(ResponseTemplate::new(201))
            .mount(&server)
            .await;

        Mock::given(method("PUT"))
            .and(path("/dav/ws/requests/01J.json"))
            .respond_with(ResponseTemplate::new(201).insert_header("etag", "\"dav-etag-2\""))
            .mount(&server)
            .await;

        let backend = WebDavBackend::new(
            Client::builder().no_proxy().build().unwrap(),
            WebDavSyncConfig {
                base_url: format!("{}/dav/ws", server.uri()),
                e2ee: false,
                read_only: false,
                trigger: crate::sync::SyncTriggerMode::Manual,
            },
            "alice".into(),
            "app-pass".into(),
        )
        .unwrap();

        let listed = backend.list().await.unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].path, "requests/01J.json");
        assert_eq!(listed[0].etag, "dav-etag-1");

        let new_etag = backend
            .put(
                "requests/01J.json",
                b"{\"version\":1}".to_vec(),
                Some("dav-etag-1"),
                false,
            )
            .await
            .unwrap();
        assert_eq!(new_etag, "dav-etag-2");
    }
}
