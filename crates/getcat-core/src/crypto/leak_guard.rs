//! Local credential leak scanner (Leak Guard).
//!
//! Runs 100% locally with zero network calls to warn users before saving hardcoded secrets
//! (JWTs, API keys, AWS keys, private keys, or high-entropy auth tokens) into shared workspace
//! files.

use crate::model::{AuthConfig, BodyKind, KeyValue, RequestDraft, Variable};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LeakKind {
    Jwt,
    AwsAccessKey,
    ApiKeyPrefix,
    PrivateKeyPem,
    SensitiveAuthLiteral,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeakFinding {
    pub location: String,
    pub kind: LeakKind,
    pub preview: String,
    pub suggested_var: String,
}

/// Scans enabled headers for hardcoded credentials outside `{{variable}}` templates.
pub fn scan_headers(headers: &[KeyValue]) -> Vec<LeakFinding> {
    let mut findings = Vec::new();
    for kv in headers.iter().filter(|h| h.enabled) {
        let loc = format!("Header: {}", kv.key);
        let lower = kv.key.to_ascii_lowercase();
        let suggested = suggest_var_name(&kv.key);
        let before = findings.len();
        scan_text(&loc, &kv.value, &suggested, &mut findings);
        if findings.len() == before
            && is_sensitive_key_name(&lower)
            && is_likely_literal_secret(&kv.value)
        {
            findings.push(LeakFinding {
                location: loc,
                kind: LeakKind::SensitiveAuthLiteral,
                preview: mask_preview(&kv.value),
                suggested_var: suggested,
            });
        }
    }
    findings
}

/// Scans a [`RequestDraft`] for hardcoded credentials outside `{{variable}}` templates.
pub fn scan_request_draft(draft: &RequestDraft) -> Vec<LeakFinding> {
    let mut findings = Vec::new();
    scan_text("URL", &draft.url, "API_KEY", &mut findings);

    findings.extend(scan_headers(&draft.headers));

    for kv in draft.params.iter().filter(|p| p.enabled) {
        let loc = format!("Query: {}", kv.key);
        let suggested = suggest_var_name(&kv.key);
        scan_text(&loc, &kv.value, &suggested, &mut findings);
    }

    match &draft.auth {
        AuthConfig::Inherit | AuthConfig::None => {}
        AuthConfig::Bearer { token } => {
            check_auth_field("Auth: Bearer token", token, "BEARER_TOKEN", &mut findings);
        }
        AuthConfig::Basic { password, .. } | AuthConfig::Digest { password, .. } => {
            check_auth_field("Auth: Password", password, "AUTH_PASSWORD", &mut findings);
        }
        AuthConfig::ApiKey { key, value, .. } => {
            let suggested = suggest_var_name(if key.is_empty() { "API_KEY" } else { key });
            check_auth_field("Auth: API Key", value, &suggested, &mut findings);
        }
        AuthConfig::AwsSigV4 {
            access_key,
            secret_key,
            session_token,
            ..
        } => {
            check_auth_field(
                "Auth: AWS Access Key",
                access_key,
                "AWS_ACCESS_KEY_ID",
                &mut findings,
            );
            check_auth_field(
                "Auth: AWS Secret Key",
                secret_key,
                "AWS_SECRET_ACCESS_KEY",
                &mut findings,
            );
            check_auth_field(
                "Auth: AWS Session Token",
                session_token,
                "AWS_SESSION_TOKEN",
                &mut findings,
            );
        }
        AuthConfig::OAuth2 {
            client_secret,
            password,
            ..
        } => {
            check_auth_field(
                "Auth: OAuth2 Client Secret",
                client_secret,
                "OAUTH_CLIENT_SECRET",
                &mut findings,
            );
            check_auth_field(
                "Auth: OAuth2 Password",
                password,
                "OAUTH_PASSWORD",
                &mut findings,
            );
        }
        AuthConfig::JwtBearer { secret, .. } => {
            check_auth_field("Auth: JWT Secret", secret, "JWT_SECRET", &mut findings);
        }
    }

    if let BodyKind::Raw { text, .. } = &draft.body {
        // Cap scan size so multi-MB payloads never stall the UI thread.
        let slice = if text.len() > 256 * 1024 {
            &text[..text.floor_char_boundary(256 * 1024)]
        } else {
            text.as_str()
        };
        scan_text("Body", slice, "API_SECRET", &mut findings);
    }

    findings
}

/// Scans non-secret shared variables for values that look like real secrets.
pub fn scan_shared_variables(vars: &[Variable]) -> Vec<LeakFinding> {
    let mut findings = Vec::new();
    for var in vars.iter().filter(|v| v.enabled && !v.secret) {
        let loc = format!("Variable: {}", var.key);
        let suggested = suggest_var_name(&var.key);
        let before = findings.len();
        scan_text(&loc, &var.value, &suggested, &mut findings);
        if findings.len() == before
            && is_sensitive_key_name(&var.key.to_ascii_lowercase())
            && is_likely_literal_secret(&var.value)
        {
            findings.push(LeakFinding {
                location: loc,
                kind: LeakKind::SensitiveAuthLiteral,
                preview: mask_preview(&var.value),
                suggested_var: suggested,
            });
        }
    }
    findings
}

fn check_auth_field(loc: &str, value: &str, suggested: &str, out: &mut Vec<LeakFinding>) {
    let trimmed = value.trim();
    if trimmed.is_empty() || is_variable_placeholder(trimmed) {
        return;
    }
    let before = out.len();
    scan_text(loc, trimmed, suggested, out);
    if out.len() == before && trimmed.len() >= 8 {
        out.push(LeakFinding {
            location: loc.to_string(),
            kind: LeakKind::SensitiveAuthLiteral,
            preview: mask_preview(trimmed),
            suggested_var: suggested.to_string(),
        });
    }
}

fn scan_text(location: &str, text: &str, suggested_var: &str, out: &mut Vec<LeakFinding>) {
    if text.trim().is_empty() || is_variable_placeholder(text.trim()) {
        return;
    }
    if text.contains("-----BEGIN ") && text.contains("PRIVATE KEY-----") {
        out.push(LeakFinding {
            location: location.to_string(),
            kind: LeakKind::PrivateKeyPem,
            preview: "-----BEGIN ... PRIVATE KEY-----".into(),
            suggested_var: "PRIVATE_KEY".into(),
        });
        return;
    }
    for token in split_candidate_tokens(text) {
        if is_variable_placeholder(token) {
            continue;
        }
        if let Some(kind) = detect_token_secret(token) {
            out.push(LeakFinding {
                location: location.to_string(),
                kind,
                preview: mask_preview(token),
                suggested_var: suggested_var.to_string(),
            });
            return;
        }
    }
}

fn detect_token_secret(token: &str) -> Option<LeakKind> {
    if is_jwt(token) {
        return Some(LeakKind::Jwt);
    }
    if is_aws_access_key(token) {
        return Some(LeakKind::AwsAccessKey);
    }
    if has_known_api_key_prefix(token) {
        return Some(LeakKind::ApiKeyPrefix);
    }
    None
}

fn is_jwt(token: &str) -> bool {
    let mut parts = token.split('.');
    let (Some(h), Some(p), Some(s), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return false;
    };
    h.starts_with("eyJ")
        && p.starts_with("eyJ")
        && h.len() >= 10
        && p.len() >= 10
        && s.len() >= 10
        && [h, p, s].iter().all(|seg| {
            seg.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        })
}

fn is_aws_access_key(token: &str) -> bool {
    token.len() == 20
        && (token.starts_with("AKIA") || token.starts_with("ASIA"))
        && token[4..]
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
}

fn has_known_api_key_prefix(token: &str) -> bool {
    const PREFIXES: &[(&str, usize)] = &[
        ("sk-ant-", 24),
        ("sk-proj-", 24),
        ("sk_live_", 20),
        ("sk_test_", 20),
        ("sk-", 24),
        ("ghp_", 24),
        ("gho_", 24),
        ("github_pat_", 24),
        ("xoxb-", 20),
        ("xoxp-", 20),
        ("AIza", 35),
    ];
    PREFIXES.iter().any(|(prefix, min_len)| {
        token.len() >= *min_len
            && token.starts_with(prefix)
            && token
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    })
}

fn is_sensitive_key_name(lower: &str) -> bool {
    const KEYWORDS: &[&str] = &[
        "authorization",
        "api-key",
        "api_key",
        "apikey",
        "secret",
        "token",
        "password",
        "passwd",
        "private_key",
        "access_key",
    ];
    KEYWORDS.iter().any(|kw| lower.contains(kw))
}

fn is_likely_literal_secret(value: &str) -> bool {
    let trimmed = value.trim();
    if trimmed.is_empty() || trimmed.contains("{{") {
        return false;
    }
    let core = trimmed
        .strip_prefix("Bearer ")
        .or_else(|| trimmed.strip_prefix("bearer "))
        .or_else(|| trimmed.strip_prefix("Basic "))
        .unwrap_or(trimmed)
        .trim();
    core.len() >= 12
}

fn is_variable_placeholder(s: &str) -> bool {
    let s = s.trim();
    s.starts_with("{{") && s.ends_with("}}")
}

fn split_candidate_tokens(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| {
        c.is_whitespace()
            || matches!(
                c,
                '"' | '\'' | ',' | ';' | '&' | '=' | '{' | '}' | '<' | '>'
            )
    })
    .filter(|t| t.len() >= 16)
}

fn mask_preview(value: &str) -> String {
    let chars: Vec<char> = value.chars().collect();
    if chars.len() <= 8 {
        return "••••••••".into();
    }
    let head: String = chars[..4].iter().collect();
    let tail: String = chars[chars.len() - 4..].iter().collect();
    format!("{head}••••{tail}")
}

fn suggest_var_name(raw: &str) -> String {
    let mut out = String::new();
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_uppercase());
        } else if !out.ends_with('_') && !out.is_empty() {
            out.push('_');
        }
    }
    let out = out.trim_matches('_').to_string();
    if out.is_empty() {
        "API_SECRET".into()
    } else {
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{KeyValue, RawFormat};

    #[test]
    fn detects_hardcoded_jwt_aws_and_api_keys_but_ignores_var_templates() {
        let draft = RequestDraft {
            headers: vec![
                KeyValue::new("Authorization", "Bearer {{API_TOKEN}}"),
                KeyValue::new(
                    "X-Jwt",
                    "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.signature123456",
                ),
            ],
            auth: AuthConfig::AwsSigV4 {
                access_key: "AKIAIOSFODNN7EXAMPLE".into(),
                secret_key: "{{AWS_SECRET}}".into(),
                session_token: String::new(),
                region: "us-east-1".into(),
                service: "s3".into(),
            },
            body: BodyKind::Raw {
                format: RawFormat::Json,
                text: r#"{"key":"sk-proj-1234567890abcdefghijklmnop"}"#.into(),
            },
            ..Default::default()
        };

        let findings = scan_request_draft(&draft);
        assert_eq!(findings.len(), 3, "{findings:?}");
        assert!(findings.iter().any(|f| f.kind == LeakKind::Jwt));
        assert!(findings.iter().any(|f| f.kind == LeakKind::AwsAccessKey));
        assert!(findings.iter().any(|f| f.kind == LeakKind::ApiKeyPrefix));
    }

    #[test]
    fn scans_shared_variables_and_skips_secret_marked_ones() {
        let mut secret = Variable::new("API_TOKEN", "my-super-real-secret-value-123");
        secret.secret = true;
        let plain = Variable::new("API_TOKEN", "my-super-real-secret-value-123");
        let safe = Variable::new("BASE_URL", "https://api.example.com");
        let findings = scan_shared_variables(&[secret, plain, safe]);
        assert_eq!(findings.len(), 1);
        assert_eq!(findings[0].location, "Variable: API_TOKEN");
    }
}
