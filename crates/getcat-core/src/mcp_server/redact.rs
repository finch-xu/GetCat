//! Redaction layer preventing secrets and credentials from leaking into MCP tool responses.

use serde_json::{Map, Value, json};

use crate::model::{AuthConfig, KeyValue, Ulid, Variable, VariableSets};

pub const REDACTED: &str = "[REDACTED]";

const SENSITIVE_HEADERS: &[&str] = &[
    "authorization",
    "proxy-authorization",
    "cookie",
    "set-cookie",
    "x-api-key",
    "api-key",
    "x-auth-token",
    "x-access-token",
    "x-csrf-token",
    "x-xsrf-token",
    "x-amz-security-token",
    "x-secret-key",
];

/// Returns true for HTTP header names that routinely carry credentials, tokens, or cookies.
pub fn is_sensitive_header(name: &str) -> bool {
    let trimmed = name.trim();
    SENSITIVE_HEADERS
        .iter()
        .any(|h| h.eq_ignore_ascii_case(trimmed))
}

/// Returns true only when `value` is a single pure `{{var}}` placeholder with no surrounding text
/// or whitespace inside the braces, so template references stay visible while raw values are hidden.
pub fn is_pure_template(value: &str) -> bool {
    let trimmed = value.trim();
    let Some(inner) = trimmed
        .strip_prefix("{{")
        .and_then(|s| s.strip_suffix("}}"))
    else {
        return false;
    };
    !inner.is_empty()
        && !inner.contains("{{")
        && !inner.contains("}}")
        && !inner.chars().any(char::is_whitespace)
}

/// Preserves empty strings and pure `{{var}}` templates; replaces any literal secret with `[REDACTED]`.
pub fn redact_secret_field(value: &str) -> String {
    if value.is_empty() {
        String::new()
    } else if is_pure_template(value) {
        value.to_string()
    } else {
        REDACTED.to_string()
    }
}

/// Serializes an [`AuthConfig`] with all credential/secret fields redacted unless pure `{{var}}`.
pub fn redact_auth(auth: &AuthConfig) -> Value {
    match auth {
        AuthConfig::Inherit => json!({ "kind": "inherit" }),
        AuthConfig::None => json!({ "kind": "none" }),
        AuthConfig::Bearer { token } => json!({
            "kind": "bearer",
            "token": redact_secret_field(token),
        }),
        AuthConfig::Basic { username, password } => json!({
            "kind": "basic",
            "username": username,
            "password": redact_secret_field(password),
        }),
        AuthConfig::ApiKey {
            key,
            value,
            location,
        } => json!({
            "kind": "api_key",
            "key": key,
            "value": redact_secret_field(value),
            "location": location,
        }),
        AuthConfig::Digest { username, password } => json!({
            "kind": "digest",
            "username": username,
            "password": redact_secret_field(password),
        }),
        AuthConfig::AwsSigV4 {
            access_key,
            secret_key,
            session_token,
            region,
            service,
        } => json!({
            "kind": "aws_sig_v4",
            "access_key": access_key,
            "secret_key": redact_secret_field(secret_key),
            "session_token": redact_secret_field(session_token),
            "region": region,
            "service": service,
        }),
        AuthConfig::OAuth2 {
            grant,
            token_url,
            auth_url,
            client_id,
            client_secret,
            scope,
            redirect_port,
            username,
            password,
            device_auth_url,
            audience,
            client_auth_in_body,
            use_id_token,
        } => json!({
            "kind": "o_auth2",
            "grant": grant,
            "token_url": token_url,
            "auth_url": auth_url,
            "client_id": client_id,
            "client_secret": redact_secret_field(client_secret),
            "scope": scope,
            "redirect_port": redirect_port,
            "username": username,
            "password": redact_secret_field(password),
            "device_auth_url": device_auth_url,
            "audience": audience,
            "client_auth_in_body": client_auth_in_body,
            "use_id_token": use_id_token,
        }),
        AuthConfig::JwtBearer {
            algorithm,
            secret,
            secret_base64,
            payload,
            header_prefix,
        } => json!({
            "kind": "jwt_bearer",
            "algorithm": algorithm,
            "secret": redact_secret_field(secret),
            "secret_base64": secret_base64,
            "payload": payload,
            "header_prefix": header_prefix,
        }),
    }
}

/// Sanitizes an [`AuthConfig`] in place before passing it to code generation so raw hardcoded
/// secrets never appear in generated `curl`/`python` snippets while pure `{{var}}` remains intact.
pub fn sanitize_auth_for_codegen(auth: &mut AuthConfig) {
    match auth {
        AuthConfig::Inherit | AuthConfig::None => {}
        AuthConfig::Bearer { token } => *token = redact_secret_field(token),
        AuthConfig::Basic { password, .. } | AuthConfig::Digest { password, .. } => {
            *password = redact_secret_field(password);
        }
        AuthConfig::ApiKey { value, .. } => *value = redact_secret_field(value),
        AuthConfig::AwsSigV4 {
            secret_key,
            session_token,
            ..
        } => {
            *secret_key = redact_secret_field(secret_key);
            *session_token = redact_secret_field(session_token);
        }
        AuthConfig::OAuth2 {
            client_secret,
            password,
            ..
        } => {
            *client_secret = redact_secret_field(client_secret);
            *password = redact_secret_field(password);
        }
        AuthConfig::JwtBearer { secret, .. } => {
            *secret = redact_secret_field(secret);
        }
    }
}

/// Redacts request headers: sensitive header literals become `[REDACTED]` (pure `{{var}}`
/// references stay visible), and known secret substrings are masked in all header values.
pub fn redact_request_headers(headers: &[KeyValue], secrets: &[String]) -> Vec<Value> {
    headers
        .iter()
        .map(|kv| {
            let value = if is_sensitive_header(&kv.key) {
                redact_secret_field(&kv.value)
            } else {
                mask_str(&kv.value, secrets)
            };
            let mut obj = Map::new();
            obj.insert("key".to_string(), Value::String(kv.key.clone()));
            obj.insert("value".to_string(), Value::String(value));
            obj.insert("enabled".to_string(), Value::Bool(kv.enabled));
            if !kv.description.is_empty() {
                obj.insert(
                    "description".to_string(),
                    Value::String(mask_str(&kv.description, secrets)),
                );
            }
            Value::Object(obj)
        })
        .collect()
}

/// Redacts response headers: non-empty sensitive header values are always replaced with
/// `[REDACTED]`, and known secret substrings are masked in all remaining headers.
pub fn redact_response_headers(headers: &[(String, String)], secrets: &[String]) -> Vec<Value> {
    headers
        .iter()
        .map(|(k, v)| {
            let value = if is_sensitive_header(k) && !v.is_empty() {
                REDACTED.to_string()
            } else {
                mask_str(v, secrets)
            };
            json!({ "name": k, "value": value })
        })
        .collect()
}

/// Collects all non-empty enabled secret variable values across globals, all environments,
/// the given folder chain, and any extra runtime secrets, sorted longest-first and deduped.
pub fn collect_secrets(
    sets: &VariableSets,
    folder_chain: &[Ulid],
    extra: &[Variable],
) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for v in &sets.globals {
        if v.enabled && v.secret && !v.value.is_empty() {
            out.push(v.value.clone());
        }
    }
    for env in &sets.environments {
        for v in &env.variables {
            if v.enabled && v.secret && !v.value.is_empty() {
                out.push(v.value.clone());
            }
        }
    }
    for folder_id in folder_chain {
        for v in sets.folder_vars(*folder_id) {
            if v.enabled && v.secret && !v.value.is_empty() {
                out.push(v.value.clone());
            }
        }
    }
    for v in extra {
        if v.enabled && v.secret && !v.value.is_empty() {
            out.push(v.value.clone());
        }
    }
    // Replace longer secrets first so overlapping substrings cannot leak a suffix/prefix.
    out.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
    out.dedup();
    out
}

/// Replaces every occurrence of any known secret in `input` with `[REDACTED]`.
pub fn mask_str(input: &str, secrets: &[String]) -> String {
    if secrets.is_empty() || input.is_empty() {
        return input.to_string();
    }
    let mut out = input.to_string();
    for secret in secrets {
        if !secret.is_empty() && out.contains(secret.as_str()) {
            out = out.replace(secret.as_str(), REDACTED);
        }
    }
    out
}

/// Recursively masks known secret substrings inside every string leaf of a JSON value.
pub fn mask_json(value: &mut Value, secrets: &[String]) {
    if secrets.is_empty() {
        return;
    }
    match value {
        Value::String(s) => {
            let masked = mask_str(s, secrets);
            if masked != *s {
                *s = masked;
            }
        }
        Value::Array(items) => {
            for item in items {
                mask_json(item, secrets);
            }
        }
        Value::Object(map) => {
            for v in map.values_mut() {
                mask_json(v, secrets);
            }
        }
        Value::Null | Value::Bool(_) | Value::Number(_) => {}
    }
}

/// Builds a bounded, secret-masked preview of a response body suitable for LLM context.
pub fn build_body_preview(
    bytes: &[u8],
    total_len: u64,
    content_type: Option<&str>,
    max_bytes: usize,
    secrets: &[String],
) -> Value {
    if is_binary_payload(bytes, content_type) {
        return json!({
            "encoding": "binary",
            "total_bytes": total_len,
            "truncated": total_len > 0,
            "text": Value::Null,
            "summary": format!("<binary payload, {total_len} bytes>"),
        });
    }

    let raw_text = String::from_utf8_lossy(bytes);
    let masked = mask_str(&raw_text, secrets);
    let exceeded_cap = masked.len() > max_bytes;
    let body_incomplete = total_len > bytes.len() as u64;
    let truncated = exceeded_cap || body_incomplete;

    let preview = if exceeded_cap {
        truncate_utf8(&masked, max_bytes).to_string()
    } else {
        masked
    };

    let json_summary = if truncated && is_likely_json(&raw_text, content_type) {
        summarize_json(&raw_text)
    } else {
        None
    };

    let mut obj = Map::new();
    obj.insert("encoding".to_string(), Value::String("utf-8".to_string()));
    obj.insert("total_bytes".to_string(), json!(total_len));
    obj.insert("truncated".to_string(), Value::Bool(truncated));
    obj.insert("text".to_string(), Value::String(preview));
    if let Some(summary) = json_summary {
        obj.insert("json_summary".to_string(), summary);
    }
    Value::Object(obj)
}

fn is_binary_payload(bytes: &[u8], content_type: Option<&str>) -> bool {
    if bytes.is_empty() {
        return false;
    }
    if bytes.contains(&0) {
        return true;
    }
    if std::str::from_utf8(bytes).is_ok() {
        return false;
    }
    match content_type.map(|s| s.to_ascii_lowercase()) {
        Some(ct) => {
            !(ct.starts_with("text/")
                || ct.contains("json")
                || ct.contains("xml")
                || ct.contains("javascript")
                || ct.contains("x-www-form-urlencoded"))
        }
        None => true,
    }
}

fn is_likely_json(text: &str, content_type: Option<&str>) -> bool {
    if content_type.is_some_and(|ct| ct.to_ascii_lowercase().contains("json")) {
        return true;
    }
    let trimmed = text.trim_start();
    trimmed.starts_with('{') || trimmed.starts_with('[')
}

fn summarize_json(raw_text: &str) -> Option<Value> {
    let parsed: Value = serde_json::from_str(raw_text).ok()?;
    match parsed {
        Value::Object(map) => {
            let key_count = map.len();
            let sample_keys: Vec<Value> = map.keys().take(12).cloned().map(Value::String).collect();
            Some(json!({
                "type": "object",
                "key_count": key_count,
                "sample_keys": sample_keys,
            }))
        }
        Value::Array(items) => Some(json!({
            "type": "array",
            "length": items.len(),
        })),
        _ => None,
    }
}

fn truncate_utf8(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}
