//! Offline API documentation exporter (Markdown and self-contained HTML5).
//!
//! Renders a collection tree (or an entire workspace) into:
//! - Clean GitHub-flavored Markdown (`export_markdown`) with TOC, folder hierarchy,
//!   descriptions, inherited base URLs, redacted auth summaries, parameter tables,
//!   request body examples, and saved [`ResponseExample`] snapshots.
//! - Single-file HTML5 (`export_html`) with responsive sidebar TOC, HTTP method badges,
//!   strict HTML escaping, light/dark `@media (prefers-color-scheme)` CSS, and zero
//!   external CDN or JavaScript dependencies.

use std::collections::HashMap;
use std::fmt::Write as _;

use crate::folders::effective::compose;
use crate::folders::{Collections, Folder};
use crate::model::{
    ApiKeyLocation, AuthConfig, BodyKind, FormValue, KeyValue, OAuth2Grant, RawFormat,
    RequestBadge, ResponseExample, SavedRequest, Ulid,
};

/// Exports a clean Markdown API reference for `root_folder` (or the whole workspace when `None`).
pub fn export_markdown(
    title: &str,
    collections: &Collections,
    requests: &[SavedRequest],
    root_folder: Option<Ulid>,
) -> String {
    let doc = build_doc(title, collections, requests, root_folder);
    render_markdown(&doc)
}

/// Exports a self-contained single-file HTML5 API reference with responsive sidebar TOC,
/// HTTP method badges, strict XSS-safe HTML escaping, and dark/light CSS.
pub fn export_html(
    title: &str,
    collections: &Collections,
    requests: &[SavedRequest],
    root_folder: Option<Ulid>,
) -> String {
    let doc = build_doc(title, collections, requests, root_folder);
    render_html(&doc)
}

struct DocModel {
    title: String,
    description: String,
    base_url: Option<String>,
    auth_summary: Option<String>,
    root_requests: Vec<DocRequest>,
    sections: Vec<DocSection>,
}

struct DocSection {
    name: String,
    slug: String,
    depth: usize,
    description: String,
    base_url: Option<String>,
    auth_summary: Option<String>,
    requests: Vec<DocRequest>,
    children: Vec<DocSection>,
}

struct DocRequest {
    name: String,
    slug: String,
    badge: RequestBadge,
    method_label: String,
    url: String,
    description: String,
    auth_summary: Option<String>,
    auth_inherited_from: Option<String>,
    path_params: Vec<KeyValue>,
    query_params: Vec<KeyValue>,
    headers: Vec<(String, String, String, bool)>,
    body: BodyKind,
    examples: Vec<ResponseExample>,
}

struct Slugger {
    counts: HashMap<String, usize>,
}

impl Slugger {
    fn new() -> Self {
        Self {
            counts: HashMap::new(),
        }
    }

    fn next(&mut self, text: &str) -> String {
        let mut slug = String::new();
        let mut prev_dash = false;
        for ch in text.chars() {
            if ch.is_alphanumeric() {
                for lc in ch.to_lowercase() {
                    slug.push(lc);
                }
                prev_dash = false;
            } else if (ch == '-' || ch == '_' || ch.is_whitespace() || ch == '/')
                && !slug.is_empty()
                && !prev_dash
            {
                slug.push('-');
                prev_dash = true;
            }
        }
        while slug.ends_with('-') {
            slug.pop();
        }
        if slug.is_empty() {
            slug.push_str("section");
        }
        let count = self.counts.entry(slug.clone()).or_insert(0);
        *count += 1;
        if *count == 1 {
            slug
        } else {
            format!("{slug}-{}", *count)
        }
    }
}

fn build_doc(
    title: &str,
    collections: &Collections,
    requests: &[SavedRequest],
    root_folder: Option<Ulid>,
) -> DocModel {
    let mut slugger = Slugger::new();
    let display_title = if title.trim().is_empty() {
        root_folder
            .and_then(|id| collections.get(id))
            .map(|f| f.name.clone())
            .unwrap_or_else(|| "API Documentation".to_string())
    } else {
        title.trim().to_string()
    };

    match root_folder {
        Some(root_id) => {
            let Some(root) = collections.get(root_id) else {
                return DocModel {
                    title: display_title,
                    description: String::new(),
                    base_url: None,
                    auth_summary: None,
                    root_requests: Vec::new(),
                    sections: Vec::new(),
                };
            };
            let base_url = effective_folder_base_url(collections, root_id);
            let auth_summary = summarize_auth(&effective_folder_auth(collections, root_id));
            let root_requests =
                collect_folder_requests(collections, Some(root_id), requests, &mut slugger, false);
            let sections = collections
                .children(Some(root_id))
                .into_iter()
                .map(|child| build_section(collections, child, requests, 2, &mut slugger))
                .collect();
            DocModel {
                title: display_title,
                description: root.config.description.clone(),
                base_url,
                auth_summary,
                root_requests,
                sections,
            }
        }
        None => {
            let root_requests =
                collect_folder_requests(collections, None, requests, &mut slugger, true);
            let sections = collections
                .children(None)
                .into_iter()
                .map(|child| build_section(collections, child, requests, 2, &mut slugger))
                .collect();
            DocModel {
                title: display_title,
                description: String::new(),
                base_url: None,
                auth_summary: None,
                root_requests,
                sections,
            }
        }
    }
}

fn build_section(
    collections: &Collections,
    folder: &Folder,
    requests: &[SavedRequest],
    depth: usize,
    slugger: &mut Slugger,
) -> DocSection {
    let slug = slugger.next(&folder.name);
    let base_url = effective_folder_base_url(collections, folder.id);
    let auth_summary = if folder.config.auth.is_inherit() {
        None
    } else {
        summarize_auth(&folder.config.auth)
    };
    let own_requests =
        collect_folder_requests(collections, Some(folder.id), requests, slugger, false);
    let children = collections
        .children(Some(folder.id))
        .into_iter()
        .map(|child| build_section(collections, child, requests, depth + 1, slugger))
        .collect();
    DocSection {
        name: folder.name.clone(),
        slug,
        depth,
        description: folder.config.description.clone(),
        base_url,
        auth_summary,
        requests: own_requests,
        children,
    }
}

fn collect_folder_requests(
    collections: &Collections,
    folder_id: Option<Ulid>,
    requests: &[SavedRequest],
    slugger: &mut Slugger,
    include_orphans: bool,
) -> Vec<DocRequest> {
    let mut own: Vec<&SavedRequest> = requests
        .iter()
        .filter(|r| match folder_id {
            Some(fid) => r.folder == Some(fid),
            None => {
                r.folder.is_none()
                    || (include_orphans
                        && r.folder.is_some_and(|fid| collections.get(fid).is_none()))
            }
        })
        .collect();
    own.sort_by(|a, b| {
        a.name
            .to_lowercase()
            .cmp(&b.name.to_lowercase())
            .then_with(|| a.name.cmp(&b.name))
            .then_with(|| a.id.cmp(&b.id))
    });
    own.into_iter()
        .map(|req| build_request(collections, req, slugger))
        .collect()
}

fn build_request(
    collections: &Collections,
    req: &SavedRequest,
    slugger: &mut Slugger,
) -> DocRequest {
    let configs = collections.config_chain(req.folder);
    let (effective, sources) = compose(req.draft.clone(), &configs);
    let badge = effective.badge();
    let method_label = badge.label().to_string();
    let slug = slugger.next(&format!("{method_label} {}", req.name));
    let auth_summary = summarize_auth(&effective.auth);
    let auth_inherited_from = sources
        .auth_from
        .and_then(|id| collections.get(id))
        .map(|f| f.name.clone());

    let headers = effective
        .headers
        .iter()
        .filter(|h| !h.key.trim().is_empty())
        .map(|h| {
            let safe_val = sanitize_header_value(&h.key, &h.value);
            (h.key.clone(), safe_val, h.description.clone(), h.enabled)
        })
        .collect();

    DocRequest {
        name: req.name.clone(),
        slug,
        badge,
        method_label,
        url: effective.url.trim().to_string(),
        description: effective.description,
        auth_summary,
        auth_inherited_from,
        path_params: effective.path_params,
        query_params: effective.params,
        headers,
        body: effective.body,
        examples: req.examples.clone(),
    }
}

fn effective_folder_base_url(collections: &Collections, folder_id: Ulid) -> Option<String> {
    collections
        .config_chain(Some(folder_id))
        .into_iter()
        .rev()
        .find_map(|(_, cfg)| {
            let trimmed = cfg.base_url.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_string())
        })
}

fn effective_folder_auth(collections: &Collections, folder_id: Ulid) -> AuthConfig {
    collections
        .config_chain(Some(folder_id))
        .into_iter()
        .rev()
        .find(|(_, cfg)| !cfg.auth.is_inherit())
        .map(|(_, cfg)| cfg.auth.clone())
        .unwrap_or(AuthConfig::None)
}

/// Returns `true` when `val` is purely a single `{{variable}}` reference with no literal secret.
fn is_pure_template_var(val: &str) -> bool {
    let s = val.trim();
    if !(s.starts_with("{{") && s.ends_with("}}") && s.len() > 4) {
        return false;
    }
    let inner = &s[2..s.len() - 2];
    !inner.trim().is_empty() && !inner.contains("{{") && !inner.contains("}}")
}

/// Keeps pure `{{var}}` references visible while redacting any literal secret value.
fn redact_or_var(val: &str) -> String {
    let s = val.trim();
    if s.is_empty() {
        return "(not set)".to_string();
    }
    if is_pure_template_var(s) {
        s.to_string()
    } else {
        "[REDACTED]".to_string()
    }
}

fn is_sensitive_header(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "authorization"
            | "proxy-authorization"
            | "x-api-key"
            | "api-key"
            | "x-auth-token"
            | "cookie"
            | "set-cookie"
    )
}

fn sanitize_header_value(name: &str, value: &str) -> String {
    if !is_sensitive_header(name) {
        return value.to_string();
    }
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if is_pure_template_var(trimmed) {
        return trimmed.to_string();
    }
    if let Some((scheme, rest)) = trimmed.split_once(' ')
        && (scheme.eq_ignore_ascii_case("bearer")
            || scheme.eq_ignore_ascii_case("basic")
            || scheme.eq_ignore_ascii_case("token")
            || scheme.eq_ignore_ascii_case("digest"))
    {
        return format!("{scheme} {}", redact_or_var(rest));
    }
    "[REDACTED]".to_string()
}

/// Produces a human-readable authentication summary without ever exposing literal secret values.
fn summarize_auth(auth: &AuthConfig) -> Option<String> {
    match auth {
        AuthConfig::Inherit | AuthConfig::None => None,
        AuthConfig::Bearer { token } => Some(format!("Bearer Token (`{}`)", redact_or_var(token))),
        AuthConfig::Basic { username, password } => {
            let user = if username.trim().is_empty() {
                "(not set)".to_string()
            } else {
                redact_or_var(username)
            };
            Some(format!(
                "Basic Auth (username: `{}`, password: `{}`)",
                user,
                redact_or_var(password)
            ))
        }
        AuthConfig::Digest { username, password } => {
            let user = if username.trim().is_empty() {
                "(not set)".to_string()
            } else {
                redact_or_var(username)
            };
            Some(format!(
                "Digest Auth (username: `{}`, password: `{}`)",
                user,
                redact_or_var(password)
            ))
        }
        AuthConfig::ApiKey {
            key,
            value,
            location,
        } => {
            let key_name = if key.trim().is_empty() {
                "X-API-Key"
            } else {
                key.trim()
            };
            let loc = match location {
                ApiKeyLocation::Header => "header",
                ApiKeyLocation::Query => "query",
                ApiKeyLocation::Cookie => "cookie",
            };
            Some(format!(
                "API Key (`{key_name}` in {loc}, value: `{}`)",
                redact_or_var(value)
            ))
        }
        AuthConfig::AwsSigV4 {
            access_key,
            secret_key,
            region,
            service,
            ..
        } => {
            let r = if region.trim().is_empty() {
                "default"
            } else {
                region.trim()
            };
            let s = if service.trim().is_empty() {
                "default"
            } else {
                service.trim()
            };
            Some(format!(
                "AWS Signature V4 (region: `{r}`, service: `{s}`, access key: `{}`, secret key: `{}`)",
                redact_or_var(access_key),
                redact_or_var(secret_key)
            ))
        }
        AuthConfig::OAuth2 {
            grant,
            token_url,
            client_id,
            client_secret,
            scope,
            ..
        } => {
            let grant_name = match grant {
                OAuth2Grant::ClientCredentials => "client_credentials",
                OAuth2Grant::AuthorizationCode => "authorization_code (PKCE)",
                OAuth2Grant::Password => "password",
                OAuth2Grant::DeviceCode => "device_code",
            };
            let mut parts = vec![format!("grant: `{grant_name}`")];
            if !token_url.trim().is_empty() {
                parts.push(format!("token URL: `{}`", token_url.trim()));
            }
            if !client_id.trim().is_empty() {
                parts.push(format!("client ID: `{}`", redact_or_var(client_id)));
            }
            if !client_secret.trim().is_empty() {
                parts.push(format!("client secret: `{}`", redact_or_var(client_secret)));
            }
            if !scope.trim().is_empty() {
                parts.push(format!("scope: `{}`", scope.trim()));
            }
            Some(format!("OAuth 2.0 ({})", parts.join(", ")))
        }
        AuthConfig::JwtBearer {
            algorithm,
            secret,
            header_prefix,
            ..
        } => {
            let prefix = if header_prefix.trim().is_empty() {
                "Bearer"
            } else {
                header_prefix.trim()
            };
            Some(format!(
                "JWT Bearer (alg: `{}`, prefix: `{prefix}`, key: `{}`)",
                algorithm.as_str(),
                redact_or_var(secret)
            ))
        }
    }
}

fn detect_example_lang(ex: &ResponseExample) -> &'static str {
    let ct = ex
        .headers
        .iter()
        .find(|(k, _)| k.trim().eq_ignore_ascii_case("content-type"))
        .map(|(_, v)| v.to_ascii_lowercase())
        .unwrap_or_default();
    if ct.contains("json") {
        return "json";
    }
    if ct.contains("xml") {
        return "xml";
    }
    if ct.contains("html") {
        return "html";
    }
    let trimmed = ex.body.trim();
    if !trimmed.is_empty()
        && (trimmed.starts_with('{') || trimmed.starts_with('['))
        && serde_json::from_str::<serde_json::Value>(trimmed).is_ok()
    {
        return "json";
    }
    "text"
}

fn safe_fence(content: &str) -> String {
    let mut max_run = 0usize;
    let mut cur = 0usize;
    for ch in content.chars() {
        if ch == '`' {
            cur += 1;
            if cur > max_run {
                max_run = cur;
            }
        } else {
            cur = 0;
        }
    }
    "`".repeat(max_run.max(2) + 1)
}

fn escape_md_cell(s: &str) -> String {
    s.replace('|', "\\|")
        .replace("\r\n", "<br>")
        .replace('\n', "<br>")
}

fn render_markdown(doc: &DocModel) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "# {}\n", doc.title);

    if !doc.description.trim().is_empty() {
        let _ = writeln!(out, "{}\n", doc.description.trim());
    }
    if let Some(base) = &doc.base_url {
        let _ = writeln!(out, "**Base URL:** `{base}`\n");
    }
    if let Some(auth) = &doc.auth_summary {
        let _ = writeln!(out, "**Authentication:** {auth}\n");
    }

    let has_toc = !doc.root_requests.is_empty() || !doc.sections.is_empty();
    if has_toc {
        let _ = writeln!(out, "## Table of Contents\n");
        for req in &doc.root_requests {
            let _ = writeln!(
                out,
                "- [`{}` {}](#{})",
                req.method_label, req.name, req.slug
            );
        }
        for sec in &doc.sections {
            render_md_toc_section(&mut out, sec, 0);
        }
        out.push('\n');
    }

    for req in &doc.root_requests {
        render_md_request(&mut out, req, 2);
    }
    for sec in &doc.sections {
        render_md_section(&mut out, sec);
    }

    out
}

fn render_md_toc_section(out: &mut String, sec: &DocSection, indent: usize) {
    let pad = "  ".repeat(indent);
    let _ = writeln!(out, "{pad}- [{}](#{})", sec.name, sec.slug);
    for req in &sec.requests {
        let _ = writeln!(
            out,
            "{pad}  - [`{}` {}](#{})",
            req.method_label, req.name, req.slug
        );
    }
    for child in &sec.children {
        render_md_toc_section(out, child, indent + 1);
    }
}

fn render_md_section(out: &mut String, sec: &DocSection) {
    let hashes = "#".repeat(sec.depth.clamp(2, 6));
    let _ = writeln!(out, "{hashes} {}\n", sec.name);
    if !sec.description.trim().is_empty() {
        let _ = writeln!(out, "{}\n", sec.description.trim());
    }
    if let Some(base) = &sec.base_url {
        let _ = writeln!(out, "**Base URL:** `{base}`\n");
    }
    if let Some(auth) = &sec.auth_summary {
        let _ = writeln!(out, "**Folder Auth:** {auth}\n");
    }
    for req in &sec.requests {
        render_md_request(out, req, (sec.depth + 1).min(6));
    }
    for child in &sec.children {
        render_md_section(out, child);
    }
}

fn render_md_request(out: &mut String, req: &DocRequest, heading_depth: usize) {
    let hashes = "#".repeat(heading_depth.clamp(2, 6));
    let _ = writeln!(out, "{hashes} {} {}\n", req.method_label, req.name);
    let url_display = if req.url.is_empty() {
        "(no URL)"
    } else {
        req.url.as_str()
    };
    let _ = writeln!(out, "`{}` `{}`\n", req.method_label, url_display);

    if !req.description.trim().is_empty() {
        let _ = writeln!(out, "{}\n", req.description.trim());
    }

    if let Some(auth) = &req.auth_summary {
        match &req.auth_inherited_from {
            Some(folder) => {
                let _ = writeln!(
                    out,
                    "**Authentication:** {auth} *(inherited from `{folder}`)*\n"
                );
            }
            None => {
                let _ = writeln!(out, "**Authentication:** {auth}\n");
            }
        }
    }

    if !req.path_params.is_empty() {
        let _ = writeln!(out, "**Path Parameters**\n");
        let _ = writeln!(out, "| Name | Example | Description |");
        let _ = writeln!(out, "| --- | --- | --- |");
        for p in &req.path_params {
            let _ = writeln!(
                out,
                "| `{}` | `{}` | {} |",
                escape_md_cell(&p.key),
                escape_md_cell(&p.value),
                escape_md_cell(&p.description)
            );
        }
        out.push('\n');
    }

    let query_rows: Vec<&KeyValue> = req
        .query_params
        .iter()
        .filter(|p| !p.key.trim().is_empty())
        .collect();
    if !query_rows.is_empty() {
        let _ = writeln!(out, "**Query Parameters**\n");
        let _ = writeln!(out, "| Name | Example | Enabled | Description |");
        let _ = writeln!(out, "| --- | --- | --- | --- |");
        for p in query_rows {
            let _ = writeln!(
                out,
                "| `{}` | `{}` | {} | {} |",
                escape_md_cell(&p.key),
                escape_md_cell(&p.value),
                if p.enabled { "Yes" } else { "No" },
                escape_md_cell(&p.description)
            );
        }
        out.push('\n');
    }

    if !req.headers.is_empty() {
        let _ = writeln!(out, "**Headers**\n");
        let _ = writeln!(out, "| Name | Value | Enabled | Description |");
        let _ = writeln!(out, "| --- | --- | --- | --- |");
        for (k, v, desc, enabled) in &req.headers {
            let _ = writeln!(
                out,
                "| `{}` | `{}` | {} | {} |",
                escape_md_cell(k),
                escape_md_cell(v),
                if *enabled { "Yes" } else { "No" },
                escape_md_cell(desc)
            );
        }
        out.push('\n');
    }

    render_md_body(out, &req.body);

    if !req.examples.is_empty() {
        let _ = writeln!(out, "**Response Examples**\n");
        for ex in &req.examples {
            let status_label = match (ex.status, ex.status_text.trim().is_empty()) {
                (0, true) => String::new(),
                (0, false) => format!(" (`{}`)", ex.status_text.trim()),
                (code, true) => format!(" (`{code}`)"),
                (code, false) => format!(" (`{code} {}`)", ex.status_text.trim()),
            };
            let _ = writeln!(out, "##### {}{}\n", ex.name, status_label);
            if !ex.headers.is_empty() {
                let _ = writeln!(out, "| Header | Value |");
                let _ = writeln!(out, "| --- | --- |");
                for (hk, hv) in &ex.headers {
                    let safe_v = sanitize_header_value(hk, hv);
                    let _ = writeln!(
                        out,
                        "| `{}` | `{}` |",
                        escape_md_cell(hk),
                        escape_md_cell(&safe_v)
                    );
                }
                out.push('\n');
            }
            if !ex.body.is_empty() {
                let lang = detect_example_lang(ex);
                let fence = safe_fence(&ex.body);
                let _ = writeln!(out, "{fence}{lang}");
                let _ = writeln!(out, "{}", ex.body);
                let _ = writeln!(out, "{fence}\n");
            }
        }
    }
}

fn render_md_body(out: &mut String, body: &BodyKind) {
    match body {
        BodyKind::None => {}
        BodyKind::Raw { format, text } => {
            let lang = match format {
                RawFormat::Json => "json",
                RawFormat::Xml => "xml",
                RawFormat::Text => "text",
            };
            let _ = writeln!(out, "**Request Body ({})**\n", format.label());
            let fence = safe_fence(text);
            let _ = writeln!(out, "{fence}{lang}");
            let _ = writeln!(out, "{text}");
            let _ = writeln!(out, "{fence}\n");
        }
        BodyKind::FormUrlEncoded { fields } => {
            let _ = writeln!(
                out,
                "**Request Body (`application/x-www-form-urlencoded`)**\n"
            );
            let _ = writeln!(out, "| Field | Value | Enabled | Description |");
            let _ = writeln!(out, "| --- | --- | --- | --- |");
            for f in fields.iter().filter(|f| !f.key.trim().is_empty()) {
                let _ = writeln!(
                    out,
                    "| `{}` | `{}` | {} | {} |",
                    escape_md_cell(&f.key),
                    escape_md_cell(&f.value),
                    if f.enabled { "Yes" } else { "No" },
                    escape_md_cell(&f.description)
                );
            }
            out.push('\n');
        }
        BodyKind::FormData { fields } => {
            let _ = writeln!(out, "**Request Body (`multipart/form-data`)**\n");
            let _ = writeln!(out, "| Field | Type | Value | Enabled | Description |");
            let _ = writeln!(out, "| --- | --- | --- | --- | --- |");
            for f in fields.iter().filter(|f| !f.key.trim().is_empty()) {
                let (kind, val) = match &f.value {
                    FormValue::Text { value } => ("text", value.clone()),
                    FormValue::File { path, content_type } => {
                        let mut desc = path.to_string_lossy().to_string();
                        if let Some(ct) = content_type {
                            desc = format!("{desc} ({ct})");
                        }
                        ("file", desc)
                    }
                };
                let _ = writeln!(
                    out,
                    "| `{}` | {} | `{}` | {} | {} |",
                    escape_md_cell(&f.key),
                    kind,
                    escape_md_cell(&val),
                    if f.enabled { "Yes" } else { "No" },
                    escape_md_cell(&f.description)
                );
            }
            out.push('\n');
        }
        BodyKind::Binary { path, content_type } => {
            let ct = content_type
                .as_deref()
                .unwrap_or("application/octet-stream");
            let _ = writeln!(
                out,
                "**Request Body (Binary `{ct}`):** `{}`\n",
                path.to_string_lossy()
            );
        }
        BodyKind::GraphQl {
            query,
            variables,
            operation_name,
        } => {
            let _ = writeln!(out, "**Request Body (GraphQL)**\n");
            if !operation_name.trim().is_empty() {
                let _ = writeln!(out, "Operation: `{}`\n", operation_name.trim());
            }
            if !query.trim().is_empty() {
                let fence = safe_fence(query);
                let _ = writeln!(out, "{fence}graphql");
                let _ = writeln!(out, "{query}");
                let _ = writeln!(out, "{fence}\n");
            }
            if !variables.trim().is_empty() {
                let fence = safe_fence(variables);
                let _ = writeln!(out, "Variables:\n");
                let _ = writeln!(out, "{fence}json");
                let _ = writeln!(out, "{variables}");
                let _ = writeln!(out, "{fence}\n");
            }
        }
    }
}

/// Strict HTML entity escaper used for every untrusted string inserted into HTML output.
pub(crate) fn escape_html(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            other => out.push(other),
        }
    }
    out
}

/// Safely renders simple Markdown text into HTML after escaping all raw HTML characters first
/// so `<script>` or event-handler attributes can never be injected.
fn render_safe_markdown_html(md: &str) -> String {
    let mut out = String::new();
    let mut in_code_block = false;
    let mut code_buf = String::new();
    let mut in_list = false;
    let mut para_lines: Vec<String> = Vec::new();

    let flush_para = |out: &mut String, para: &mut Vec<String>| {
        if !para.is_empty() {
            let joined = para.join("<br>");
            let _ = writeln!(out, "<p>{joined}</p>");
            para.clear();
        }
    };
    let flush_list = |out: &mut String, in_list: &mut bool| {
        if *in_list {
            let _ = writeln!(out, "</ul>");
            *in_list = false;
        }
    };

    for raw_line in md.lines() {
        let trimmed = raw_line.trim();
        if trimmed.starts_with("```") {
            flush_para(&mut out, &mut para_lines);
            flush_list(&mut out, &mut in_list);
            if in_code_block {
                let _ = writeln!(
                    out,
                    "<pre><code>{}</code></pre>",
                    escape_html(code_buf.trim_end_matches('\n'))
                );
                code_buf.clear();
                in_code_block = false;
            } else {
                in_code_block = true;
            }
            continue;
        }
        if in_code_block {
            code_buf.push_str(raw_line);
            code_buf.push('\n');
            continue;
        }
        if trimmed.is_empty() {
            flush_para(&mut out, &mut para_lines);
            flush_list(&mut out, &mut in_list);
            continue;
        }
        if let Some(rest) = trimmed
            .strip_prefix("- ")
            .or_else(|| trimmed.strip_prefix("* "))
        {
            flush_para(&mut out, &mut para_lines);
            if !in_list {
                let _ = writeln!(out, "<ul>");
                in_list = true;
            }
            let _ = writeln!(out, "<li>{}</li>", format_inline_md(rest));
            continue;
        }
        if trimmed.starts_with('#') {
            let level = trimmed.chars().take_while(|&c| c == '#').count();
            if (1..=6).contains(&level)
                && let Some(rest) = trimmed[level..].strip_prefix(' ')
            {
                flush_para(&mut out, &mut para_lines);
                flush_list(&mut out, &mut in_list);
                let tag = format!("h{}", (level + 2).min(6));
                let _ = writeln!(out, "<{tag}>{}</{tag}>", format_inline_md(rest.trim()));
                continue;
            }
        }
        flush_list(&mut out, &mut in_list);
        para_lines.push(format_inline_md(trimmed));
    }

    if in_code_block {
        let _ = writeln!(
            out,
            "<pre><code>{}</code></pre>",
            escape_html(code_buf.trim_end_matches('\n'))
        );
    }
    flush_para(&mut out, &mut para_lines);
    flush_list(&mut out, &mut in_list);
    out
}

/// Escapes HTML first, then formats inline `` `code` `` and `**bold**` spans safely.
fn format_inline_md(text: &str) -> String {
    let escaped = escape_html(text);
    let mut out = String::with_capacity(escaped.len());
    let mut rest = escaped.as_str();
    while !rest.is_empty() {
        if let Some(after) = rest.strip_prefix('`')
            && let Some(end) = after.find('`')
        {
            let code = &after[..end];
            out.push_str("<code>");
            out.push_str(code);
            out.push_str("</code>");
            rest = &after[end + 1..];
            continue;
        }
        if let Some(after) = rest.strip_prefix("**")
            && let Some(end) = after.find("**")
        {
            let bold = &after[..end];
            out.push_str("<strong>");
            out.push_str(bold);
            out.push_str("</strong>");
            rest = &after[end + 2..];
            continue;
        }
        let mut chars = rest.chars();
        if let Some(ch) = chars.next() {
            out.push(ch);
            rest = chars.as_str();
        }
    }
    out
}

fn badge_css_class(badge: RequestBadge) -> &'static str {
    match badge {
        RequestBadge::Method(crate::model::Method::Get) => "badge-get",
        RequestBadge::Method(crate::model::Method::Post) => "badge-post",
        RequestBadge::Method(crate::model::Method::Put) => "badge-put",
        RequestBadge::Method(crate::model::Method::Patch) => "badge-patch",
        RequestBadge::Method(crate::model::Method::Delete) => "badge-delete",
        RequestBadge::Method(crate::model::Method::Head) => "badge-head",
        RequestBadge::Method(crate::model::Method::Options) => "badge-options",
        _ => "badge-other",
    }
}

const DOC_HTML_CSS: &str = r#"
:root {
  --bg: #ffffff;
  --bg-sidebar: #f8fafc;
  --bg-card: #ffffff;
  --bg-code: #f1f5f9;
  --text: #0f172a;
  --text-muted: #475569;
  --border: #e2e8f0;
  --accent: #2563eb;
  --badge-get-bg: #dcfce7; --badge-get-fg: #166534;
  --badge-post-bg: #dbeafe; --badge-post-fg: #1d4ed8;
  --badge-put-bg: #fef3c7; --badge-put-fg: #92400e;
  --badge-patch-bg: #f3e8ff; --badge-patch-fg: #6b21a8;
  --badge-delete-bg: #fee2e2; --badge-delete-fg: #991b1b;
  --badge-head-bg: #e0e7ff; --badge-head-fg: #3730a3;
  --badge-options-bg: #f1f5f9; --badge-options-fg: #334155;
  --badge-other-bg: #cffafe; --badge-other-fg: #155e75;
}
@media (prefers-color-scheme: dark) {
  :root {
    --bg: #0b1120;
    --bg-sidebar: #0f172a;
    --bg-card: #111c33;
    --bg-code: #1e293b;
    --text: #e2e8f0;
    --text-muted: #94a3b8;
    --border: #24324a;
    --accent: #60a5fa;
    --badge-get-bg: #14532d; --badge-get-fg: #86efac;
    --badge-post-bg: #1e3a8a; --badge-post-fg: #93c5fd;
    --badge-put-bg: #78350f; --badge-put-fg: #fde68a;
    --badge-patch-bg: #581c87; --badge-patch-fg: #d8b4fe;
    --badge-delete-bg: #7f1d1d; --badge-delete-fg: #fca5a5;
    --badge-head-bg: #312e81; --badge-head-fg: #c7d2fe;
    --badge-options-bg: #334155; --badge-options-fg: #cbd5e1;
    --badge-other-bg: #164e63; --badge-other-fg: #a5f3fc;
  }
}
* { box-sizing: border-box; }
html { scroll-behavior: smooth; }
body {
  margin: 0;
  font-family: -apple-system, BlinkMacSystemFont, "Segoe UI", Roboto, Helvetica, Arial, sans-serif;
  background: var(--bg);
  color: var(--text);
  line-height: 1.6;
}
.layout { display: flex; min-height: 100vh; }
.sidebar {
  width: 280px;
  flex-shrink: 0;
  background: var(--bg-sidebar);
  border-right: 1px solid var(--border);
  padding: 1.5rem 1rem;
  position: sticky;
  top: 0;
  height: 100vh;
  overflow-y: auto;
}
.sidebar h2 {
  font-size: 0.95rem;
  margin: 0 0 0.75rem;
  letter-spacing: 0.02em;
}
.toc, .toc ul { list-style: none; padding-left: 0; margin: 0; }
.toc ul { padding-left: 0.9rem; margin-top: 0.25rem; }
.toc li { margin: 0.25rem 0; }
.toc a {
  display: flex;
  align-items: center;
  gap: 0.4rem;
  color: var(--text-muted);
  text-decoration: none;
  font-size: 0.875rem;
  padding: 0.2rem 0.4rem;
  border-radius: 6px;
}
.toc a:hover { color: var(--accent); background: var(--bg-code); }
.toc-folder { font-weight: 600; color: var(--text); }
.content {
  flex: 1;
  min-width: 0;
  max-width: 960px;
  padding: 2rem 2.5rem 4rem;
}
h1 { margin-top: 0; font-size: 2rem; border-bottom: 1px solid var(--border); padding-bottom: 0.6rem; }
.meta-line { color: var(--text-muted); font-size: 0.92rem; margin: 0.35rem 0; }
.folder-section { margin-top: 2.25rem; }
.folder-section > h2, .folder-section > h3, .folder-section > h4 {
  border-bottom: 1px solid var(--border);
  padding-bottom: 0.35rem;
}
.endpoint {
  background: var(--bg-card);
  border: 1px solid var(--border);
  border-radius: 10px;
  padding: 1.25rem 1.5rem;
  margin: 1.25rem 0;
}
.endpoint-header {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 0.6rem;
  margin-bottom: 0.6rem;
}
.endpoint-title { margin: 0; font-size: 1.15rem; }
.endpoint-url {
  display: block;
  background: var(--bg-code);
  padding: 0.5rem 0.75rem;
  border-radius: 6px;
  font-family: ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, monospace;
  font-size: 0.88rem;
  overflow-x: auto;
  margin: 0.5rem 0 0.85rem;
}
.badge {
  display: inline-block;
  font-family: ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, monospace;
  font-size: 0.72rem;
  font-weight: 700;
  padding: 0.16rem 0.48rem;
  border-radius: 5px;
  letter-spacing: 0.03em;
  text-transform: uppercase;
}
.badge-sm { font-size: 0.65rem; padding: 0.1rem 0.35rem; }
.badge-get { background: var(--badge-get-bg); color: var(--badge-get-fg); }
.badge-post { background: var(--badge-post-bg); color: var(--badge-post-fg); }
.badge-put { background: var(--badge-put-bg); color: var(--badge-put-fg); }
.badge-patch { background: var(--badge-patch-bg); color: var(--badge-patch-fg); }
.badge-delete { background: var(--badge-delete-bg); color: var(--badge-delete-fg); }
.badge-head { background: var(--badge-head-bg); color: var(--badge-head-fg); }
.badge-options { background: var(--badge-options-bg); color: var(--badge-options-fg); }
.badge-other { background: var(--badge-other-bg); color: var(--badge-other-fg); }
table {
  width: 100%;
  border-collapse: collapse;
  font-size: 0.875rem;
  margin: 0.5rem 0 1rem;
}
th, td {
  text-align: left;
  padding: 0.45rem 0.65rem;
  border: 1px solid var(--border);
  vertical-align: top;
}
th { background: var(--bg-code); font-weight: 600; }
code {
  font-family: ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, monospace;
  background: var(--bg-code);
  padding: 0.1rem 0.3rem;
  border-radius: 4px;
  font-size: 0.86em;
}
pre {
  background: var(--bg-code);
  padding: 0.85rem 1rem;
  border-radius: 8px;
  overflow-x: auto;
  font-size: 0.85rem;
  line-height: 1.5;
}
pre code { background: transparent; padding: 0; }
.example-card {
  border-left: 3px solid var(--accent);
  padding-left: 0.9rem;
  margin: 0.85rem 0;
}
.example-title { font-weight: 600; margin: 0 0 0.4rem; }
.sub-label {
  font-size: 0.82rem;
  font-weight: 700;
  text-transform: uppercase;
  letter-spacing: 0.04em;
  color: var(--text-muted);
  margin: 1rem 0 0.35rem;
}
@media (max-width: 900px) {
  .layout { flex-direction: column; }
  .sidebar {
    width: 100%;
    height: auto;
    position: static;
    border-right: none;
    border-bottom: 1px solid var(--border);
  }
  .content { padding: 1.25rem; }
}
"#;

fn render_html(doc: &DocModel) -> String {
    let mut out = String::new();
    let escaped_title = escape_html(&doc.title);

    let _ = writeln!(out, "<!DOCTYPE html>");
    let _ = writeln!(out, "<html lang=\"en\">");
    let _ = writeln!(out, "<head>");
    let _ = writeln!(out, "  <meta charset=\"utf-8\">");
    let _ = writeln!(
        out,
        "  <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">"
    );
    let _ = writeln!(out, "  <title>{escaped_title}</title>");
    let _ = writeln!(out, "  <style>{DOC_HTML_CSS}</style>");
    let _ = writeln!(out, "</head>");
    let _ = writeln!(out, "<body>");
    let _ = writeln!(out, "<div class=\"layout\">");

    // Sidebar TOC
    let _ = writeln!(
        out,
        "  <nav class=\"sidebar\" aria-label=\"Table of Contents\">"
    );
    let _ = writeln!(out, "    <h2>{escaped_title}</h2>");
    let _ = writeln!(out, "    <ul class=\"toc\">");
    for req in &doc.root_requests {
        render_html_toc_request(&mut out, req);
    }
    for sec in &doc.sections {
        render_html_toc_section(&mut out, sec);
    }
    let _ = writeln!(out, "    </ul>");
    let _ = writeln!(out, "  </nav>");

    // Main content
    let _ = writeln!(out, "  <main class=\"content\">");
    let _ = writeln!(out, "    <h1>{escaped_title}</h1>");
    if !doc.description.trim().is_empty() {
        let _ = writeln!(
            out,
            "    <div class=\"description\">{}</div>",
            render_safe_markdown_html(&doc.description)
        );
    }
    if let Some(base) = &doc.base_url {
        let _ = writeln!(
            out,
            "    <p class=\"meta-line\"><strong>Base URL:</strong> <code>{}</code></p>",
            escape_html(base)
        );
    }
    if let Some(auth) = &doc.auth_summary {
        let _ = writeln!(
            out,
            "    <p class=\"meta-line\"><strong>Authentication:</strong> {}</p>",
            format_inline_md(auth)
        );
    }

    for req in &doc.root_requests {
        render_html_request(&mut out, req);
    }
    for sec in &doc.sections {
        render_html_section(&mut out, sec);
    }

    let _ = writeln!(out, "  </main>");
    let _ = writeln!(out, "</div>");
    let _ = writeln!(out, "</body>");
    let _ = writeln!(out, "</html>");
    out
}

fn render_html_toc_request(out: &mut String, req: &DocRequest) {
    let badge_cls = badge_css_class(req.badge);
    let _ = writeln!(
        out,
        "      <li><a href=\"#{}\"><span class=\"badge badge-sm {badge_cls}\">{}</span><span>{}</span></a></li>",
        escape_html(&req.slug),
        escape_html(&req.method_label),
        escape_html(&req.name)
    );
}

fn render_html_toc_section(out: &mut String, sec: &DocSection) {
    let _ = writeln!(
        out,
        "      <li><a class=\"toc-folder\" href=\"#{}\">{}</a>",
        escape_html(&sec.slug),
        escape_html(&sec.name)
    );
    if !sec.requests.is_empty() || !sec.children.is_empty() {
        let _ = writeln!(out, "        <ul>");
        for req in &sec.requests {
            render_html_toc_request(out, req);
        }
        for child in &sec.children {
            render_html_toc_section(out, child);
        }
        let _ = writeln!(out, "        </ul>");
    }
    let _ = writeln!(out, "      </li>");
}

fn render_html_section(out: &mut String, sec: &DocSection) {
    let tag = format!("h{}", sec.depth.clamp(2, 6));
    let _ = writeln!(
        out,
        "    <section class=\"folder-section\" id=\"{}\">",
        escape_html(&sec.slug)
    );
    let _ = writeln!(out, "      <{tag}>{}</{tag}>", escape_html(&sec.name));
    if !sec.description.trim().is_empty() {
        let _ = writeln!(
            out,
            "      <div class=\"description\">{}</div>",
            render_safe_markdown_html(&sec.description)
        );
    }
    if let Some(base) = &sec.base_url {
        let _ = writeln!(
            out,
            "      <p class=\"meta-line\"><strong>Base URL:</strong> <code>{}</code></p>",
            escape_html(base)
        );
    }
    if let Some(auth) = &sec.auth_summary {
        let _ = writeln!(
            out,
            "      <p class=\"meta-line\"><strong>Folder Auth:</strong> {}</p>",
            format_inline_md(auth)
        );
    }
    for req in &sec.requests {
        render_html_request(out, req);
    }
    for child in &sec.children {
        render_html_section(out, child);
    }
    let _ = writeln!(out, "    </section>");
}

fn render_html_request(out: &mut String, req: &DocRequest) {
    let badge_cls = badge_css_class(req.badge);
    let _ = writeln!(
        out,
        "      <article class=\"endpoint\" id=\"{}\">",
        escape_html(&req.slug)
    );
    let _ = writeln!(out, "        <div class=\"endpoint-header\">");
    let _ = writeln!(
        out,
        "          <span class=\"badge {badge_cls}\">{}</span>",
        escape_html(&req.method_label)
    );
    let _ = writeln!(
        out,
        "          <h3 class=\"endpoint-title\">{}</h3>",
        escape_html(&req.name)
    );
    let _ = writeln!(out, "        </div>");
    let url_display = if req.url.is_empty() {
        "(no URL)"
    } else {
        req.url.as_str()
    };
    let _ = writeln!(
        out,
        "        <code class=\"endpoint-url\">{}</code>",
        escape_html(url_display)
    );

    if !req.description.trim().is_empty() {
        let _ = writeln!(
            out,
            "        <div class=\"description\">{}</div>",
            render_safe_markdown_html(&req.description)
        );
    }

    if let Some(auth) = &req.auth_summary {
        let inherited = req
            .auth_inherited_from
            .as_deref()
            .map(|f| format!(" <em>(inherited from <code>{}</code>)</em>", escape_html(f)))
            .unwrap_or_default();
        let _ = writeln!(
            out,
            "        <p class=\"meta-line\"><strong>Authentication:</strong> {}{inherited}</p>",
            format_inline_md(auth)
        );
    }

    if !req.path_params.is_empty() {
        let _ = writeln!(
            out,
            "        <div class=\"sub-label\">Path Parameters</div>"
        );
        let _ = writeln!(
            out,
            "        <table><thead><tr><th>Name</th><th>Example</th><th>Description</th></tr></thead><tbody>"
        );
        for p in &req.path_params {
            let _ = writeln!(
                out,
                "          <tr><td><code>{}</code></td><td><code>{}</code></td><td>{}</td></tr>",
                escape_html(&p.key),
                escape_html(&p.value),
                escape_html(&p.description)
            );
        }
        let _ = writeln!(out, "        </tbody></table>");
    }

    let query_rows: Vec<&KeyValue> = req
        .query_params
        .iter()
        .filter(|p| !p.key.trim().is_empty())
        .collect();
    if !query_rows.is_empty() {
        let _ = writeln!(
            out,
            "        <div class=\"sub-label\">Query Parameters</div>"
        );
        let _ = writeln!(
            out,
            "        <table><thead><tr><th>Name</th><th>Example</th><th>Enabled</th><th>Description</th></tr></thead><tbody>"
        );
        for p in query_rows {
            let _ = writeln!(
                out,
                "          <tr><td><code>{}</code></td><td><code>{}</code></td><td>{}</td><td>{}</td></tr>",
                escape_html(&p.key),
                escape_html(&p.value),
                if p.enabled { "Yes" } else { "No" },
                escape_html(&p.description)
            );
        }
        let _ = writeln!(out, "        </tbody></table>");
    }

    if !req.headers.is_empty() {
        let _ = writeln!(out, "        <div class=\"sub-label\">Headers</div>");
        let _ = writeln!(
            out,
            "        <table><thead><tr><th>Name</th><th>Value</th><th>Enabled</th><th>Description</th></tr></thead><tbody>"
        );
        for (k, v, desc, enabled) in &req.headers {
            let _ = writeln!(
                out,
                "          <tr><td><code>{}</code></td><td><code>{}</code></td><td>{}</td><td>{}</td></tr>",
                escape_html(k),
                escape_html(v),
                if *enabled { "Yes" } else { "No" },
                escape_html(desc)
            );
        }
        let _ = writeln!(out, "        </tbody></table>");
    }

    render_html_body(out, &req.body);

    if !req.examples.is_empty() {
        let _ = writeln!(
            out,
            "        <div class=\"sub-label\">Response Examples</div>"
        );
        for ex in &req.examples {
            let status_part = match (ex.status, ex.status_text.trim().is_empty()) {
                (0, true) => String::new(),
                (0, false) => format!(" <code>{}</code>", escape_html(ex.status_text.trim())),
                (code, true) => format!(" <code>{code}</code>"),
                (code, false) => {
                    format!(
                        " <code>{code} {}</code>",
                        escape_html(ex.status_text.trim())
                    )
                }
            };
            let _ = writeln!(out, "        <div class=\"example-card\">");
            let _ = writeln!(
                out,
                "          <div class=\"example-title\">{}{status_part}</div>",
                escape_html(&ex.name)
            );
            if !ex.headers.is_empty() {
                let _ = writeln!(
                    out,
                    "          <table><thead><tr><th>Header</th><th>Value</th></tr></thead><tbody>"
                );
                for (hk, hv) in &ex.headers {
                    let safe_v = sanitize_header_value(hk, hv);
                    let _ = writeln!(
                        out,
                        "            <tr><td><code>{}</code></td><td><code>{}</code></td></tr>",
                        escape_html(hk),
                        escape_html(&safe_v)
                    );
                }
                let _ = writeln!(out, "          </tbody></table>");
            }
            if !ex.body.is_empty() {
                let _ = writeln!(
                    out,
                    "          <pre><code>{}</code></pre>",
                    escape_html(&ex.body)
                );
            }
            let _ = writeln!(out, "        </div>");
        }
    }

    let _ = writeln!(out, "      </article>");
}

fn render_html_body(out: &mut String, body: &BodyKind) {
    match body {
        BodyKind::None => {}
        BodyKind::Raw { format, text } => {
            let _ = writeln!(
                out,
                "        <div class=\"sub-label\">Request Body ({})</div>",
                escape_html(format.label())
            );
            let _ = writeln!(out, "        <pre><code>{}</code></pre>", escape_html(text));
        }
        BodyKind::FormUrlEncoded { fields } => {
            let _ = writeln!(
                out,
                "        <div class=\"sub-label\">Request Body (application/x-www-form-urlencoded)</div>"
            );
            let _ = writeln!(
                out,
                "        <table><thead><tr><th>Field</th><th>Value</th><th>Enabled</th><th>Description</th></tr></thead><tbody>"
            );
            for f in fields.iter().filter(|f| !f.key.trim().is_empty()) {
                let _ = writeln!(
                    out,
                    "          <tr><td><code>{}</code></td><td><code>{}</code></td><td>{}</td><td>{}</td></tr>",
                    escape_html(&f.key),
                    escape_html(&f.value),
                    if f.enabled { "Yes" } else { "No" },
                    escape_html(&f.description)
                );
            }
            let _ = writeln!(out, "        </tbody></table>");
        }
        BodyKind::FormData { fields } => {
            let _ = writeln!(
                out,
                "        <div class=\"sub-label\">Request Body (multipart/form-data)</div>"
            );
            let _ = writeln!(
                out,
                "        <table><thead><tr><th>Field</th><th>Type</th><th>Value</th><th>Enabled</th><th>Description</th></tr></thead><tbody>"
            );
            for f in fields.iter().filter(|f| !f.key.trim().is_empty()) {
                let (kind, val) = match &f.value {
                    FormValue::Text { value } => ("text", value.clone()),
                    FormValue::File { path, content_type } => {
                        let mut desc = path.to_string_lossy().to_string();
                        if let Some(ct) = content_type {
                            desc = format!("{desc} ({ct})");
                        }
                        ("file", desc)
                    }
                };
                let _ = writeln!(
                    out,
                    "          <tr><td><code>{}</code></td><td>{kind}</td><td><code>{}</code></td><td>{}</td><td>{}</td></tr>",
                    escape_html(&f.key),
                    escape_html(&val),
                    if f.enabled { "Yes" } else { "No" },
                    escape_html(&f.description)
                );
            }
            let _ = writeln!(out, "        </tbody></table>");
        }
        BodyKind::Binary { path, content_type } => {
            let ct = content_type
                .as_deref()
                .unwrap_or("application/octet-stream");
            let _ = writeln!(
                out,
                "        <p class=\"meta-line\"><strong>Request Body (Binary <code>{}</code>):</strong> <code>{}</code></p>",
                escape_html(ct),
                escape_html(&path.to_string_lossy())
            );
        }
        BodyKind::GraphQl {
            query,
            variables,
            operation_name,
        } => {
            let _ = writeln!(
                out,
                "        <div class=\"sub-label\">Request Body (GraphQL)</div>"
            );
            if !operation_name.trim().is_empty() {
                let _ = writeln!(
                    out,
                    "        <p class=\"meta-line\"><strong>Operation:</strong> <code>{}</code></p>",
                    escape_html(operation_name.trim())
                );
            }
            if !query.trim().is_empty() {
                let _ = writeln!(
                    out,
                    "        <pre><code>{}</code></pre>",
                    escape_html(query)
                );
            }
            if !variables.trim().is_empty() {
                let _ = writeln!(
                    out,
                    "        <pre><code>{}</code></pre>",
                    escape_html(variables)
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Method, RequestDraft, RequestKind};

    fn sample_workspace() -> (Collections, Vec<SavedRequest>, Ulid) {
        let mut root = Folder::new("Orders API", None);
        root.config.base_url = "https://api.orders.test/v1".into();
        root.config.description = "Core **Orders** service documentation.".into();
        root.config.auth = AuthConfig::Bearer {
            token: "{{apiToken}}".into(),
        };

        let mut users = Folder::new("Users", Some(root.id));
        users.config.description = "Manage user accounts.".into();

        let mut get_user = SavedRequest::new(
            "Get User",
            RequestDraft {
                method: Method::Get,
                url: "/users/{userId}".into(),
                description: "Fetches a single user profile by ID.".into(),
                path_params: vec![KeyValue {
                    key: "userId".into(),
                    value: "42".into(),
                    enabled: true,
                    description: "Numeric user identifier".into(),
                }],
                params: vec![KeyValue {
                    key: "expand".into(),
                    value: "roles".into(),
                    enabled: true,
                    description: "Comma-separated relations".into(),
                }],
                headers: vec![
                    KeyValue {
                        key: "X-Trace-Id".into(),
                        value: "abc-123".into(),
                        enabled: true,
                        description: "Distributed trace ID".into(),
                    },
                    KeyValue::new("Authorization", "Bearer super-secret-raw-token"),
                ],
                auth: AuthConfig::Inherit,
                ..Default::default()
            },
        );
        get_user.folder = Some(users.id);
        get_user.examples = vec![
            ResponseExample {
                id: Ulid::generate(),
                name: "User Found".into(),
                status: 200,
                status_text: "OK".into(),
                headers: vec![("Content-Type".into(), "application/json".into())],
                body: r#"{"id":42,"name":"Alice"}"#.into(),
                created_at: 1_700_000_000_000,
            },
            ResponseExample {
                id: Ulid::generate(),
                name: "Not Found".into(),
                status: 404,
                status_text: "Not Found".into(),
                headers: vec![("Content-Type".into(), "application/json".into())],
                body: r#"{"error":"user_not_found"}"#.into(),
                created_at: 1_700_000_000_001,
            },
        ];

        let mut create_user = SavedRequest::new(
            "Create User",
            RequestDraft {
                method: Method::Post,
                url: "/users".into(),
                description: "Creates a new user.".into(),
                auth: AuthConfig::ApiKey {
                    key: "X-Admin-Key".into(),
                    value: "hardcoded-literal-secret-999".into(),
                    location: ApiKeyLocation::Header,
                },
                body: BodyKind::Raw {
                    format: RawFormat::Json,
                    text: r#"{"name":"Bob"}"#.into(),
                },
                ..Default::default()
            },
        );
        create_user.folder = Some(users.id);

        let mut ws_req = SavedRequest::new(
            "Events Stream",
            RequestDraft {
                kind: RequestKind::WebSocket,
                url: "wss://api.orders.test/ws".into(),
                ..Default::default()
            },
        );
        ws_req.folder = Some(root.id);

        let root_id = root.id;
        let tree = Collections {
            folders: vec![root, users],
        };
        (tree, vec![get_user, create_user, ws_req], root_id)
    }

    #[test]
    fn markdown_export_includes_toc_descriptions_inherited_urls_redacted_auth_and_examples() {
        let (tree, reqs, root_id) = sample_workspace();
        let md = export_markdown("Orders API Reference", &tree, &reqs, Some(root_id));

        assert!(md.contains("# Orders API Reference"));
        assert!(md.contains("Core **Orders** service documentation."));
        assert!(md.contains("## Table of Contents"));
        assert!(md.contains("[Users](#users)"));
        assert!(md.contains("Manage user accounts."));
        // Inherited base URL resolved onto relative path
        assert!(md.contains("`GET` `https://api.orders.test/v1/users/{userId}`"));
        // Pure {{var}} auth token is preserved
        assert!(md.contains("Bearer Token (`{{apiToken}}`)"));
        // Literal secrets in auth & headers are NEVER leaked
        assert!(!md.contains("hardcoded-literal-secret-999"), "{md}");
        assert!(!md.contains("super-secret-raw-token"), "{md}");
        assert!(md.contains("[REDACTED]"));
        // Parameter tables & descriptions
        assert!(md.contains("Numeric user identifier"));
        assert!(md.contains("Comma-separated relations"));
        assert!(md.contains("Distributed trace ID"));
        // Request body & Response examples
        assert!(md.contains(r#"{"name":"Bob"}"#));
        assert!(md.contains("User Found (`200 OK`)"));
        assert!(md.contains(r#"{"id":42,"name":"Alice"}"#));
        assert!(md.contains("Not Found (`404 Not Found`)"));
    }

    #[test]
    fn html_export_is_self_contained_has_dark_mode_and_escapes_xss() {
        let mut root = Folder::new("Root API", None);
        root.config.description =
            "Intro <img src=x onerror=alert(2)> with **bold** and `code`.".into();
        let sub = Folder::new("Sub <script>alert(1)</script>", Some(root.id));
        let mut req = SavedRequest::new(
            "Test \"XSS\" & 'Quotes'",
            RequestDraft {
                method: Method::Delete,
                url: "https://example.test/items/<script>bad()</script>".into(),
                description: "<script>evil()</script>\n\n- safe **item**".into(),
                headers: vec![KeyValue {
                    key: "X-Evil".into(),
                    value: "\"><svg onload=alert(3)>".into(),
                    enabled: true,
                    description: "<b>desc</b>".into(),
                }],
                body: BodyKind::Raw {
                    format: RawFormat::Text,
                    text: "</pre><script>alert(4)</script>".into(),
                },
                ..Default::default()
            },
        );
        req.folder = Some(sub.id);
        req.examples = vec![ResponseExample {
            id: Ulid::generate(),
            name: "<script>alert(5)</script>".into(),
            status: 200,
            status_text: "OK <img onerror=1>".into(),
            headers: vec![("X-Resp".into(), "<script>6</script>".into())],
            body: "<script>alert(7)</script>".into(),
            created_at: 0,
        }];
        let tree = Collections {
            folders: vec![root.clone(), sub],
        };

        let html = export_html(
            "Title <script>alert(0)</script>",
            &tree,
            &[req],
            Some(root.id),
        );

        assert!(html.starts_with("<!DOCTYPE html>"));
        assert!(html.contains("@media (prefers-color-scheme: dark)"));
        assert!(html.contains("badge-delete"));
        // Zero unescaped HTML/script injections or external stylesheets
        assert!(!html.contains("<script"));
        assert!(!html.contains("<link "));
        assert!(!html.contains("<img "));
        assert!(!html.contains("<svg "));
        assert!(!html.contains("<b>desc</b>"));
        // Escaped payloads are safely present as text
        assert!(html.contains("&lt;script&gt;alert(0)&lt;/script&gt;"));
        assert!(html.contains("&lt;script&gt;alert(1)&lt;/script&gt;"));
        assert!(html.contains("&lt;img src=x onerror=alert(2)&gt;"));
        assert!(html.contains("&lt;svg onload=alert(3)&gt;"));
        assert!(html.contains("&lt;script&gt;alert(7)&lt;/script&gt;"));
        assert!(html.contains("<strong>bold</strong>"));
        assert!(html.contains("<code>code</code>"));
    }

    #[test]
    fn workspace_wide_export_includes_uncategorized_and_all_folders() {
        let (tree, mut reqs, _) = sample_workspace();
        let ungrouped = SavedRequest::new(
            "Ping",
            RequestDraft {
                method: Method::Get,
                url: "https://api.orders.test/ping".into(),
                ..Default::default()
            },
        );
        reqs.push(ungrouped);

        let md = export_markdown("Full Workspace", &tree, &reqs, None);
        assert!(md.contains("Ping"));
        assert!(md.contains("Orders API"));
        assert!(md.contains("Get User"));
    }
}
