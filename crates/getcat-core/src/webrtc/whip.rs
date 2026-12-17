//! WHIP / WHEP HTTP SDP signaling client (RFC 9725) and RFC 8288 `Link` ICE-server parser.

use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue};

use crate::model::{IceServerEntry, KeyValue};

use super::WebRtcError;

/// Response from a WHIP or WHEP `POST` SDP exchange.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WhipAnswer {
    pub answer_sdp: String,
    pub resource_url: Option<String>,
    pub etag: Option<String>,
    pub ice_servers: Vec<IceServerEntry>,
}

/// Send an SDP Offer via HTTP `POST` (`Content-Type: application/sdp`) to a WHIP or WHEP endpoint.
pub async fn exchange_sdp(
    client: &reqwest::Client,
    endpoint_url: &str,
    offer_sdp: &str,
    bearer_token: &str,
    extra_headers: &[KeyValue],
) -> Result<WhipAnswer, WebRtcError> {
    let base = reqwest::Url::parse(endpoint_url.trim())
        .map_err(|e| WebRtcError::InvalidUrl(e.to_string()))?;

    let mut headers = HeaderMap::new();
    headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/sdp"));
    headers.insert(
        reqwest::header::ACCEPT,
        HeaderValue::from_static("application/sdp"),
    );
    if !bearer_token.trim().is_empty() {
        let auth = HeaderValue::from_str(&format!("Bearer {}", bearer_token.trim()))
            .map_err(|e| WebRtcError::Signaling(format!("invalid bearer token: {e}")))?;
        headers.insert(AUTHORIZATION, auth);
    }
    for kv in extra_headers.iter().filter(|h| h.enabled) {
        let name = kv.key.trim();
        if name.is_empty()
            || name.eq_ignore_ascii_case("content-type")
            || (name.eq_ignore_ascii_case("authorization") && !bearer_token.trim().is_empty())
        {
            continue;
        }
        if let (Ok(hn), Ok(hv)) = (
            HeaderName::from_bytes(name.as_bytes()),
            HeaderValue::from_str(kv.value.trim()),
        ) {
            headers.insert(hn, hv);
        }
    }

    let resp = client
        .post(base.clone())
        .headers(headers)
        .body(offer_sdp.to_string())
        .send()
        .await
        .map_err(|e| WebRtcError::Signaling(e.to_string()))?;

    let status = resp.status();
    let resp_headers = resp.headers().clone();
    let body = resp
        .text()
        .await
        .map_err(|e| WebRtcError::Signaling(format!("failed reading signaling body: {e}")))?;

    if !status.is_success() {
        let snippet: String = body.chars().take(240).collect();
        return Err(WebRtcError::Signaling(format!(
            "HTTP {status} from signaling endpoint{}",
            if snippet.is_empty() {
                String::new()
            } else {
                format!(": {snippet}")
            }
        )));
    }

    if body.trim().is_empty() {
        return Err(WebRtcError::InvalidSdp(
            "signaling endpoint returned empty SDP answer".to_string(),
        ));
    }

    let resource_url = resp_headers
        .get(reqwest::header::LOCATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|loc| base.join(loc.trim()).ok())
        .map(|u| u.to_string());

    let etag = resp_headers
        .get(reqwest::header::ETAG)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim().to_string());

    let ice_servers = parse_link_ice_servers(&resp_headers);

    Ok(WhipAnswer {
        answer_sdp: body,
        resource_url,
        etag,
        ice_servers,
    })
}

/// Best-effort `DELETE` on a WHIP/WHEP session resource URL on disconnect.
pub async fn delete_resource(
    client: &reqwest::Client,
    resource_url: &str,
    bearer_token: &str,
    extra_headers: &[KeyValue],
) {
    let Ok(url) = reqwest::Url::parse(resource_url.trim()) else {
        return;
    };
    let mut req = client.delete(url);
    if !bearer_token.trim().is_empty() {
        req = req.bearer_auth(bearer_token.trim());
    }
    for kv in extra_headers.iter().filter(|h| h.enabled) {
        let k = kv.key.trim();
        if !k.is_empty() && !k.eq_ignore_ascii_case("authorization") {
            req = req.header(k, kv.value.trim());
        }
    }
    let _ = req.send().await;
}

/// Parse RFC 9725 `Link: <stun:...>; rel="ice-server"; username="..."; credential="..."` headers.
pub fn parse_link_ice_servers(headers: &HeaderMap) -> Vec<IceServerEntry> {
    let mut out = Vec::new();
    for val in headers.get_all(reqwest::header::LINK) {
        let Ok(raw) = val.to_str() else {
            continue;
        };
        for item in split_link_items(raw) {
            let trimmed = item.trim();
            let Some(after_open) = trimmed.strip_prefix('<') else {
                continue;
            };
            let Some((uri, params)) = after_open.split_once('>') else {
                continue;
            };
            let mut is_ice = false;
            let mut username = String::new();
            let mut credential = String::new();
            for param in params.split(';') {
                let p = param.trim();
                if let Some((k, v)) = p.split_once('=') {
                    let key = k.trim().to_ascii_lowercase();
                    let val = unquote(v.trim());
                    match key.as_str() {
                        "rel"
                            if val
                                .split_whitespace()
                                .any(|r| r.eq_ignore_ascii_case("ice-server")) =>
                        {
                            is_ice = true;
                        }
                        "username" => username = val,
                        "credential" => credential = val,
                        _ => {}
                    }
                }
            }
            if is_ice && !uri.trim().is_empty() {
                out.push(IceServerEntry {
                    urls: uri.trim().to_string(),
                    username,
                    credential,
                    enabled: true,
                });
            }
        }
    }
    out
}

fn split_link_items(raw: &str) -> Vec<&str> {
    let mut items = Vec::new();
    let mut start = 0;
    let mut in_angles = false;
    let mut in_quotes = false;
    for (idx, ch) in raw.char_indices() {
        match ch {
            '<' if !in_quotes => in_angles = true,
            '>' if !in_quotes => in_angles = false,
            '"' => in_quotes = !in_quotes,
            ',' if !in_angles && !in_quotes => {
                items.push(&raw[start..idx]);
                start = idx + 1;
            }
            _ => {}
        }
    }
    if start <= raw.len() {
        items.push(&raw[start..]);
    }
    items
}

fn unquote(s: &str) -> String {
    if s.len() >= 2 && s.starts_with('"') && s.ends_with('"') {
        s[1..s.len() - 1].to_string()
    } else {
        s.to_string()
    }
}
