//! Local credential leak scanner (Leak Guard).
//!
//! Runs 100% locally with zero network calls to warn users before saving hardcoded secrets
//! (JWTs, API keys, AWS keys, private keys, or high-entropy auth tokens) into shared workspace
//! files.

use crate::model::{AuthConfig, BodyKind, FormValue, KeyValue, RequestDraft, Variable};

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
    scan_key_values("Header", headers, &mut findings);
    findings
}

fn scan_key_values(prefix: &str, items: &[KeyValue], findings: &mut Vec<LeakFinding>) {
    for kv in items.iter().filter(|h| h.enabled) {
        let loc = format!("{prefix}: {}", kv.key);
        let lower = kv.key.to_ascii_lowercase();
        let suggested = suggest_var_name(&kv.key);
        let before = findings.len();
        scan_text(&loc, &kv.value, &suggested, findings);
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
}

/// Scans a [`RequestDraft`] for hardcoded credentials outside `{{variable}}` templates.
pub fn scan_request_draft(draft: &RequestDraft) -> Vec<LeakFinding> {
    let mut findings = Vec::new();
    scan_text("URL", &draft.url, "API_KEY", &mut findings);
    if let Some((_, query, _)) = split_query(&draft.url) {
        for (k, v) in url::form_urlencoded::parse(query.as_bytes()) {
            let loc = format!("Query: {k}");
            let lower = k.to_ascii_lowercase();
            let suggested = suggest_var_name(&k);
            let before = findings.len();
            scan_text(&loc, &v, &suggested, &mut findings);
            if findings.len() == before
                && is_sensitive_key_name(&lower)
                && is_likely_literal_secret(&v)
            {
                findings.push(LeakFinding {
                    location: loc,
                    kind: LeakKind::SensitiveAuthLiteral,
                    preview: mask_preview(&v),
                    suggested_var: suggested,
                });
            }
        }
    }

    findings.extend(scan_headers(&draft.headers));
    scan_key_values("Query", &draft.params, &mut findings);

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

    match &draft.body {
        BodyKind::None | BodyKind::Binary { .. } => {}
        BodyKind::Raw { text, .. } => {
            // Cap scan size so multi-MB payloads never stall the UI thread.
            scan_text("Body", capped_slice(text), "API_SECRET", &mut findings);
        }
        BodyKind::FormUrlEncoded { fields } => {
            scan_key_values("Form", fields, &mut findings);
        }
        BodyKind::FormData { fields } => {
            for field in fields.iter().filter(|f| f.enabled) {
                if let FormValue::Text { value } = &field.value {
                    let loc = format!("Form: {}", field.key);
                    let lower = field.key.to_ascii_lowercase();
                    let suggested = suggest_var_name(&field.key);
                    let before = findings.len();
                    scan_text(&loc, capped_slice(value), &suggested, &mut findings);
                    if findings.len() == before
                        && is_sensitive_key_name(&lower)
                        && is_likely_literal_secret(value)
                    {
                        findings.push(LeakFinding {
                            location: loc,
                            kind: LeakKind::SensitiveAuthLiteral,
                            preview: mask_preview(value),
                            suggested_var: suggested,
                        });
                    }
                }
            }
        }
        BodyKind::GraphQl {
            query, variables, ..
        } => {
            scan_text(
                "Body: GraphQL",
                capped_slice(query),
                "API_SECRET",
                &mut findings,
            );
            scan_text(
                "Body: GraphQL variables",
                capped_slice(variables),
                "API_SECRET",
                &mut findings,
            );
        }
    }

    findings
}

fn capped_slice(text: &str) -> &str {
    const MAX_SCAN_BYTES: usize = 256 * 1024;
    if text.len() > MAX_SCAN_BYTES {
        &text[..text.floor_char_boundary(MAX_SCAN_BYTES)]
    } else {
        text
    }
}

/// Query values may contain literal GetCat templates and the host may itself be a variable.
fn split_query(raw: &str) -> Option<(&str, &str, &str)> {
    let (url, fragment) = raw.split_at(raw.find('#').unwrap_or(raw.len()));
    let (base, query) = url.split_once('?')?;
    Some((base, query, fragment))
}

/// Decode only for classification. Serializing an entire URL would encode template braces,
/// change pre-escaped bytes and normalize unrelated flags, separators and duplicate keys.
fn rewrite_query(raw: &str, replace: impl Fn(&str, &str) -> Option<String>) -> String {
    let Some((base, query, fragment)) = split_query(raw) else {
        return raw.to_owned();
    };
    let mut out = String::with_capacity(raw.len());
    out.push_str(base);
    out.push('?');
    for (index, pair) in query.split('&').enumerate() {
        if index != 0 {
            out.push('&');
        }
        if let Some((raw_key, _)) = pair.split_once('=')
            && let Some((key, value)) = url::form_urlencoded::parse(pair.as_bytes()).next()
            && let Some(replacement) = replace(&key, &value)
        {
            out.push_str(raw_key);
            out.push('=');
            out.push_str(&replacement);
        } else {
            out.push_str(pair);
        }
    }
    out.push_str(fragment);
    out
}

/// Masks sensitive query values for display without changing the forwarded request.
pub fn redact_sensitive_url_query(raw_url: &str) -> String {
    rewrite_query(raw_url, |key, value| {
        (!value.is_empty()
            && !is_variable_placeholder(value)
            && (is_sensitive_key_name(&key.to_ascii_lowercase())
                || detect_token_secret(value).is_some()))
        .then(|| "••••••".to_owned())
    })
}

/// Returns a copy of `draft` with detected hardcoded credentials replaced by `{{VARIABLE}}`
/// placeholders so it can be saved safely into shared workspaces without leaking raw secrets.
pub fn redact_request_draft_to_placeholders(draft: &RequestDraft) -> RequestDraft {
    let mut out = draft.clone();

    out.url = rewrite_query(&draft.url, |key, value| {
        field_has_secret(key, value).then(|| format!("{{{{{}}}}}", suggest_var_name(key)))
    });

    for kv in out.headers.iter_mut().filter(|h| h.enabled) {
        if field_has_secret(&kv.key, &kv.value) {
            let var = suggest_var_name(&kv.key);
            kv.value = replace_header_secret_preserving_scheme(&kv.value, &var);
        }
    }

    for kv in out.params.iter_mut().filter(|p| p.enabled) {
        if field_has_secret(&kv.key, &kv.value) {
            kv.value = format!("{{{{{}}}}}", suggest_var_name(&kv.key));
        }
    }

    match &mut out.auth {
        AuthConfig::Inherit | AuthConfig::None => {}
        AuthConfig::Bearer { token } => redact_auth_slot(token, "BEARER_TOKEN"),
        AuthConfig::Basic { password, .. } | AuthConfig::Digest { password, .. } => {
            redact_auth_slot(password, "AUTH_PASSWORD");
        }
        AuthConfig::ApiKey { key, value, .. } => {
            let suggested = suggest_var_name(if key.is_empty() { "API_KEY" } else { key });
            redact_auth_slot(value, &suggested);
        }
        AuthConfig::AwsSigV4 {
            access_key,
            secret_key,
            session_token,
            ..
        } => {
            redact_auth_slot(access_key, "AWS_ACCESS_KEY_ID");
            redact_auth_slot(secret_key, "AWS_SECRET_ACCESS_KEY");
            redact_auth_slot(session_token, "AWS_SESSION_TOKEN");
        }
        AuthConfig::OAuth2 {
            client_secret,
            password,
            ..
        } => {
            redact_auth_slot(client_secret, "OAUTH_CLIENT_SECRET");
            redact_auth_slot(password, "OAUTH_PASSWORD");
        }
        AuthConfig::JwtBearer { secret, .. } => redact_auth_slot(secret, "JWT_SECRET"),
    }

    match &mut out.body {
        BodyKind::None | BodyKind::Binary { .. } => {}
        BodyKind::Raw { text, .. } => {
            *text = redact_inline_tokens(text, "API_SECRET");
        }
        BodyKind::FormUrlEncoded { fields } => {
            for kv in fields.iter_mut().filter(|f| f.enabled) {
                if field_has_secret(&kv.key, &kv.value) {
                    kv.value = format!("{{{{{}}}}}", suggest_var_name(&kv.key));
                }
            }
        }
        BodyKind::FormData { fields } => {
            for field in fields.iter_mut().filter(|f| f.enabled) {
                if let FormValue::Text { value } = &mut field.value
                    && field_has_secret(&field.key, value)
                {
                    *value = format!("{{{{{}}}}}", suggest_var_name(&field.key));
                }
            }
        }
        BodyKind::GraphQl {
            query, variables, ..
        } => {
            *query = redact_inline_tokens(query, "API_SECRET");
            *variables = redact_inline_tokens(variables, "API_SECRET");
        }
    }

    out
}

fn field_has_secret(key: &str, value: &str) -> bool {
    let mut tmp = Vec::new();
    scan_text("field", value, "API_SECRET", &mut tmp);
    !tmp.is_empty()
        || (is_sensitive_key_name(&key.to_ascii_lowercase()) && is_likely_literal_secret(value))
}

fn redact_auth_slot(slot: &mut String, suggested: &str) {
    let mut tmp = Vec::new();
    check_auth_field("auth", slot, suggested, &mut tmp);
    if !tmp.is_empty() {
        *slot = format!("{{{{{suggested}}}}}");
    }
}

fn replace_header_secret_preserving_scheme(value: &str, suggested_var: &str) -> String {
    let trimmed = value.trim();
    for prefix in ["Bearer ", "bearer ", "Basic ", "Digest "] {
        if trimmed.starts_with(prefix) {
            return format!("{prefix}{{{{{suggested_var}}}}}");
        }
    }
    format!("{{{{{suggested_var}}}}}")
}

fn redact_inline_tokens(text: &str, suggested_var: &str) -> String {
    if text.contains("-----BEGIN ") && text.contains("PRIVATE KEY-----") {
        return "{{PRIVATE_KEY}}".into();
    }
    let mut out = text.to_string();
    let tokens: Vec<String> = split_candidate_tokens(text)
        .filter(|t| !is_variable_placeholder(t) && detect_token_secret(t).is_some())
        .map(str::to_string)
        .collect();
    for tok in tokens {
        out = out.replace(&tok, &format!("{{{{{suggested_var}}}}}"));
    }
    out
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
        "cookie",
        "api-key",
        "api_key",
        "apikey",
        "secret",
        "token",
        "password",
        "passwd",
        "private_key",
        "private-key",
        "access_key",
        "access-key",
    ];
    KEYWORDS.iter().any(|kw| lower.contains(kw))
}

fn strip_template_placeholders(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(start) = rest.find("{{") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        if let Some(end) = after.find("}}") {
            rest = &after[end + 2..];
        } else {
            out.push_str(&rest[start..]);
            return out;
        }
    }
    out.push_str(rest);
    out
}

fn is_likely_literal_secret(value: &str) -> bool {
    let trimmed = value.trim();
    if trimmed.is_empty() || is_variable_placeholder(trimmed) {
        return false;
    }
    let stripped = strip_template_placeholders(trimmed);
    let core = stripped
        .trim()
        .strip_prefix("Bearer ")
        .or_else(|| stripped.trim().strip_prefix("bearer "))
        .or_else(|| stripped.trim().strip_prefix("Basic "))
        .or_else(|| stripped.trim().strip_prefix("Digest "))
        .unwrap_or(stripped.trim())
        .trim();
    core.len() >= 12
}

fn is_variable_placeholder(s: &str) -> bool {
    let s = s.trim();
    if !(s.starts_with("{{") && s.ends_with("}}")) {
        return false;
    }
    let inner = &s[2..s.len() - 2];
    !inner.is_empty() && !inner.contains("{{") && !inner.contains("}}")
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

    #[test]
    fn detects_cookie_query_form_and_mixed_placeholders_and_redacts_cleanly() {
        let draft = RequestDraft {
            url: "https://api.example.com/v1/items?page=1&api_key=supersecretkey12345".into(),
            headers: vec![
                KeyValue::new("Cookie", "session=abcdef1234567890"),
                KeyValue::new("Authorization", "Bearer {{prefix}}_real_secret_token_9999"),
                KeyValue::new(
                    "X-Wrapped",
                    "{{a}} sk-proj-1234567890abcdefghijklmnop {{b}}",
                ),
                KeyValue::new("X-Safe", "{{SAFE_TOKEN}}"),
            ],
            params: vec![
                KeyValue::new("access_token", "plain_literal_token_value_123"),
                KeyValue::new("limit", "25"),
            ],
            body: BodyKind::FormUrlEncoded {
                fields: vec![KeyValue::new("client_secret", "form_secret_value_12345")],
            },
            ..Default::default()
        };

        let findings = scan_request_draft(&draft);
        assert!(
            findings.iter().any(|f| f.location == "Query: api_key"),
            "{findings:?}"
        );
        assert!(
            findings.iter().any(|f| f.location == "Header: Cookie"),
            "{findings:?}"
        );
        assert!(
            findings
                .iter()
                .any(|f| f.location == "Header: Authorization"),
            "{findings:?}"
        );
        assert!(
            findings.iter().any(|f| f.location == "Header: X-Wrapped"),
            "{findings:?}"
        );
        assert!(
            findings.iter().any(|f| f.location == "Query: access_token"),
            "{findings:?}"
        );
        assert!(
            findings.iter().any(|f| f.location == "Form: client_secret"),
            "{findings:?}"
        );
        assert!(
            findings.iter().all(|f| f.location != "Header: X-Safe"),
            "{findings:?}"
        );

        let redacted = redact_request_draft_to_placeholders(&draft);
        assert!(
            scan_request_draft(&redacted).is_empty(),
            "redacted draft must pass leak_guard cleanly: {:?}",
            scan_request_draft(&redacted)
        );
        assert_eq!(redacted.headers[1].value, "Bearer {{AUTHORIZATION}}");

        let display_url = redact_sensitive_url_query(
            "https://api.example.com/v1/items?page=1&api_key=supersecretkey12345&token={{TOK}}#sec",
        );
        assert_eq!(
            display_url,
            "https://api.example.com/v1/items?page=1&api_key=••••••&token={{TOK}}#sec"
        );
    }

    #[test]
    fn redacted_query_round_trips_without_reencoding_templates_or_other_pairs() {
        use crate::model::Variable;
        use crate::vars::{VarContext, resolve_draft};
        for base in ["https://example.test", "{{BASE}}", ""] {
            let draft = RequestDraft {
                url: format!(
                    "{base}/v1?q={{{{TERM}}}}&api%5Fkey=sample_value_123456&x=%2f+a&x=&flag#ref"
                ),
                ..Default::default()
            };
            assert!(!scan_request_draft(&draft).is_empty());
            let out = redact_request_draft_to_placeholders(&draft);
            assert_eq!(
                out.url,
                format!("{base}/v1?q={{{{TERM}}}}&api%5Fkey={{{{API_KEY}}}}&x=%2f+a&x=&flag#ref")
            );
            let vars = [
                Variable::new("TERM", "hello"),
                Variable::new("API_KEY", "test"),
            ];
            let resolved = resolve_draft(out, &VarContext::new(&vars, &[], &[]));
            assert!(resolved.draft.url.contains("q=hello&api%5Fkey=test"));
        }
    }
}
