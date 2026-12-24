//! HAR 1.2 (HTTP Archive) importer.
//!
//! Imports `log.entries` into HTTP [`SavedRequest`] entries grouped into child folders by host
//! under a root folder, stripping HTTP/2 pseudo-headers and computed transport headers.

use std::collections::HashMap;
use std::path::Path;

use serde_json::Value;
use url::Url;

use super::bundle::{ImportBundle, ImportError, ImportWarning, WarningKind};
use crate::folders::Folder;
use crate::model::{
    AuthConfig, BodyKind, FormField, FormValue, KeyValue, Method, RawFormat, RequestDraft,
    SavedRequest, Ulid,
};

/// Imports a HAR 1.2 JSON document into an [`ImportBundle`].
pub fn import(value: &Value, spec_path: Option<&str>) -> Result<ImportBundle, ImportError> {
    let log = value
        .get("log")
        .and_then(Value::as_object)
        .ok_or_else(|| ImportError::Invalid("missing log object".into()))?;
    let entries = log
        .get("entries")
        .and_then(Value::as_array)
        .ok_or_else(|| ImportError::Invalid("missing log.entries array".into()))?;

    let root_name = derive_root_name(log, spec_path);
    let root = Folder::new(root_name.clone(), None);
    let root_id = root.id;

    let mut bundle = ImportBundle::default();
    bundle.folders.push(root);

    let mut host_folders: HashMap<String, Ulid> = HashMap::new();
    let mut next_folder_order: i64 = 0;

    for (idx, entry) in entries.iter().enumerate() {
        let Some(req) = entry.get("request").and_then(Value::as_object) else {
            continue;
        };

        let method_raw = req
            .get("method")
            .and_then(Value::as_str)
            .unwrap_or("GET")
            .trim();
        let raw_url = req.get("url").and_then(Value::as_str).unwrap_or("").trim();
        if raw_url.is_empty() {
            continue;
        }

        let parsed_url = Url::parse(raw_url).ok();
        let host_label = parsed_url.as_ref().and_then(host_folder_name);
        let folder_id = match host_label {
            Some(host) => *host_folders.entry(host.clone()).or_insert_with(|| {
                let mut f = Folder::new(host, Some(root_id));
                f.order = next_folder_order;
                next_folder_order += 1;
                let id = f.id;
                bundle.folders.push(f);
                id
            }),
            None => root_id,
        };

        let display_path = parsed_url
            .as_ref()
            .map(|u| {
                let p = u.path();
                if p.is_empty() { "/" } else { p }
            })
            .unwrap_or(raw_url);
        let name = format!("{} {display_path}", method_raw.to_ascii_uppercase());
        let location = format!("{root_name} / #{idx} {name}");

        let method = Method::parse(method_raw).unwrap_or_else(|| {
            bundle.warnings.push(ImportWarning {
                location: location.clone(),
                kind: WarningKind::Unsupported(format!("method {method_raw}")),
            });
            Method::Get
        });

        let (base_url, inline_query) = match raw_url.split_once('?') {
            Some((b, q)) => {
                let (q_part, frag) = match q.split_once('#') {
                    Some((qp, f)) => (qp, Some(f)),
                    None => (q, None),
                };
                let url_clean = match frag {
                    Some(f) => format!("{b}#{f}"),
                    None => b.to_string(),
                };
                (url_clean, Some(q_part.to_string()))
            }
            None => (raw_url.to_string(), None),
        };

        let params = extract_query_params(req.get("queryString"), inline_query.as_deref());
        let headers = extract_headers(req.get("headers"));
        let body = extract_body(req.get("postData"), &headers);

        let draft = RequestDraft {
            method,
            url: base_url,
            params,
            headers,
            body,
            auth: AuthConfig::Inherit,
            ..Default::default()
        };

        let mut saved = SavedRequest::new(name, draft);
        saved.folder = Some(folder_id);
        bundle.requests.push(saved);
    }

    Ok(bundle)
}

fn derive_root_name(log: &serde_json::Map<String, Value>, spec_path: Option<&str>) -> String {
    if let Some(stem) = spec_path
        .and_then(|p| Path::new(p).file_stem())
        .and_then(|s| s.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return stem.to_string();
    }
    if let Some(title) = log
        .get("pages")
        .and_then(Value::as_array)
        .and_then(|pages| pages.first())
        .and_then(|p| p.get("title"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return title.to_string();
    }
    "HAR Import".to_string()
}

fn host_folder_name(url: &Url) -> Option<String> {
    let host = url.host_str()?;
    match url.port() {
        Some(port) => Some(format!("{host}:{port}")),
        None => Some(host.to_string()),
    }
}

fn extract_query_params(query_string: Option<&Value>, inline_query: Option<&str>) -> Vec<KeyValue> {
    if let Some(arr) = query_string.and_then(Value::as_array)
        && !arr.is_empty()
    {
        return arr
            .iter()
            .filter_map(|item| {
                let name = item.get("name").and_then(Value::as_str)?;
                let value = item.get("value").and_then(Value::as_str).unwrap_or("");
                Some(KeyValue::new(name, value))
            })
            .collect();
    }
    let Some(raw) = inline_query else {
        return Vec::new();
    };
    url::form_urlencoded::parse(raw.as_bytes())
        .map(|(k, v)| KeyValue::new(k.into_owned(), v.into_owned()))
        .collect()
}

fn extract_headers(headers: Option<&Value>) -> Vec<KeyValue> {
    headers
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|h| {
            let name = h.get("name").and_then(Value::as_str)?.trim();
            if name.is_empty()
                || name.starts_with(':')
                || name.eq_ignore_ascii_case("host")
                || name.eq_ignore_ascii_case("content-length")
            {
                return None;
            }
            let value = h.get("value").and_then(Value::as_str).unwrap_or("");
            Some(KeyValue::new(name, value))
        })
        .collect()
}

fn extract_body(post_data: Option<&Value>, headers: &[KeyValue]) -> BodyKind {
    let Some(post) = post_data.and_then(Value::as_object) else {
        return BodyKind::None;
    };
    let mime_raw = post
        .get("mimeType")
        .and_then(Value::as_str)
        .unwrap_or("")
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let effective_mime = if mime_raw.is_empty() {
        headers
            .iter()
            .find(|h| h.key.eq_ignore_ascii_case("content-type"))
            .map(|h| {
                h.value
                    .split(';')
                    .next()
                    .unwrap_or("")
                    .trim()
                    .to_ascii_lowercase()
            })
            .unwrap_or_default()
    } else {
        mime_raw
    };
    let text = post
        .get("text")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let params = post.get("params").and_then(Value::as_array);

    if effective_mime == "application/x-www-form-urlencoded" {
        let fields: Vec<KeyValue> = if let Some(arr) = params
            && !arr.is_empty()
        {
            arr.iter()
                .filter_map(|p| {
                    let k = p.get("name").and_then(Value::as_str)?;
                    let v = p.get("value").and_then(Value::as_str).unwrap_or("");
                    Some(KeyValue::new(k, v))
                })
                .collect()
        } else if !text.is_empty() {
            url::form_urlencoded::parse(text.as_bytes())
                .map(|(k, v)| KeyValue::new(k.into_owned(), v.into_owned()))
                .collect()
        } else {
            Vec::new()
        };
        return BodyKind::FormUrlEncoded { fields };
    }

    if effective_mime == "multipart/form-data" {
        if let Some(arr) = params
            && !arr.is_empty()
        {
            let fields = arr
                .iter()
                .filter_map(|p| {
                    let key = p.get("name").and_then(Value::as_str)?.to_string();
                    let file_name = p
                        .get("fileName")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty());
                    let content_type = p
                        .get("contentType")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                    let value = if let Some(file) = file_name {
                        FormValue::File {
                            path: file.into(),
                            content_type,
                        }
                    } else {
                        FormValue::Text {
                            value: p
                                .get("value")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_string(),
                        }
                    };
                    Some(FormField {
                        key,
                        enabled: true,
                        description: String::new(),
                        value,
                    })
                })
                .collect();
            return BodyKind::FormData { fields };
        }
        if !text.is_empty() {
            return BodyKind::Raw {
                format: RawFormat::Text,
                text,
            };
        }
        return BodyKind::None;
    }

    if text.is_empty() {
        return BodyKind::None;
    }

    let format = if effective_mime.contains("json") {
        RawFormat::Json
    } else if effective_mime.contains("xml") || effective_mime.contains("html") {
        RawFormat::Xml
    } else {
        RawFormat::Text
    };
    BodyKind::Raw { format, text }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::import::bundle::ImportFormat;
    use crate::import::import_collection;

    #[test]
    fn imports_har_12_grouped_by_host_and_filters_headers() {
        let har = serde_json::json!({
            "log": {
                "version": "1.2",
                "creator": { "name": "Chrome", "version": "120" },
                "entries": [
                    {
                        "request": {
                            "method": "POST",
                            "url": "https://api.example.com/v1/users?active=true",
                            "headers": [
                                { "name": ":method", "value": "POST" },
                                { "name": ":authority", "value": "api.example.com" },
                                { "name": "Host", "value": "api.example.com" },
                                { "name": "Content-Length", "value": "17" },
                                { "name": "Content-Type", "value": "application/json; charset=utf-8" },
                                { "name": "Authorization", "value": "Bearer secret" }
                            ],
                            "queryString": [
                                { "name": "active", "value": "true" }
                            ],
                            "postData": {
                                "mimeType": "application/json; charset=utf-8",
                                "text": "{\"name\":\"Alice\"}"
                            }
                        }
                    },
                    {
                        "request": {
                            "method": "POST",
                            "url": "https://auth.example.com:8443/token",
                            "headers": [
                                { "name": "Content-Type", "value": "application/x-www-form-urlencoded" }
                            ],
                            "postData": {
                                "mimeType": "application/x-www-form-urlencoded",
                                "params": [
                                    { "name": "grant_type", "value": "client_credentials" }
                                ]
                            }
                        }
                    },
                    {
                        "request": {
                            "method": "PUT",
                            "url": "https://api.example.com/v1/upload",
                            "headers": [],
                            "postData": {
                                "mimeType": "multipart/form-data",
                                "params": [
                                    { "name": "title", "value": "avatar" },
                                    { "name": "file", "fileName": "me.png", "contentType": "image/png" }
                                ]
                            }
                        }
                    },
                    {
                        "request": {
                            "method": "POST",
                            "url": "https://api.example.com/v1/xml",
                            "headers": [],
                            "postData": {
                                "mimeType": "application/xml",
                                "text": "<ok/>"
                            }
                        }
                    },
                    {
                        "request": {
                            "method": "GET",
                            "url": "https://api.example.com/v1/ping?from=url",
                            "headers": []
                        }
                    }
                ]
            }
        })
        .to_string();

        let (fmt, bundle) = import_collection(&har, Some("/tmp/session.har")).unwrap();
        assert_eq!(fmt, ImportFormat::Har);
        assert!(bundle.warnings.is_empty());

        let folder_names: Vec<&str> = bundle.folders.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(
            folder_names,
            ["session", "api.example.com", "auth.example.com:8443"]
        );
        assert_eq!(bundle.requests.len(), 5);

        let r0 = &bundle.requests[0];
        assert_eq!(r0.folder, Some(bundle.folders[1].id));
        assert_eq!(r0.draft.method, Method::Post);
        assert_eq!(r0.draft.url, "https://api.example.com/v1/users");
        assert_eq!(r0.draft.params, vec![KeyValue::new("active", "true")]);
        // Pseudo-headers, Host, and Content-Length must be skipped.
        let header_names: Vec<&str> = r0.draft.headers.iter().map(|h| h.key.as_str()).collect();
        assert_eq!(header_names, ["Content-Type", "Authorization"]);
        assert_eq!(
            r0.draft.body,
            BodyKind::Raw {
                format: RawFormat::Json,
                text: "{\"name\":\"Alice\"}".into()
            }
        );

        let r1 = &bundle.requests[1];
        assert_eq!(r1.folder, Some(bundle.folders[2].id));
        assert_eq!(
            r1.draft.body,
            BodyKind::FormUrlEncoded {
                fields: vec![KeyValue::new("grant_type", "client_credentials")]
            }
        );

        let r2 = &bundle.requests[2];
        let BodyKind::FormData { fields } = &r2.draft.body else {
            panic!("expected multipart body");
        };
        assert_eq!(fields[0], FormField::text("title", "avatar"));
        assert_eq!(
            fields[1].value,
            FormValue::File {
                path: "me.png".into(),
                content_type: Some("image/png".into())
            }
        );

        let r3 = &bundle.requests[3];
        assert_eq!(
            r3.draft.body,
            BodyKind::Raw {
                format: RawFormat::Xml,
                text: "<ok/>".into()
            }
        );

        let r4 = &bundle.requests[4];
        assert_eq!(r4.draft.url, "https://api.example.com/v1/ping");
        assert_eq!(r4.draft.params, vec![KeyValue::new("from", "url")]);
    }
}
