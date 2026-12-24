//! Bruno collection JSON and raw `.bru` DSL importer.
//!
//! Supports both Bruno Collection JSON exports (`version` + `items`) and standalone `.bru`
//! request files (`meta`, HTTP method block, `params:query`, `params:path`, `headers`,
//! `auth:*`, `body:*`, `script:pre-request`, `script:post-response`, `tests`).

use std::collections::HashMap;
use std::path::Path;

use serde_json::Value;

use super::bundle::{ImportBundle, ImportError, ImportWarning, WarningKind};
use super::postman::colon_to_brace;
use crate::folders::Folder;
use crate::model::{
    ApiKeyLocation, AuthConfig, BodyKind, Environment, FormField, FormValue, KeyValue, Method,
    OAuth2Grant, RawFormat, RequestDraft, SavedRequest, ScriptSlot, Ulid, Variable,
};

const BRU_METHOD_BLOCKS: &[&str] = &["get", "post", "put", "patch", "delete", "head", "options"];

const BRU_RAW_BLOCKS: &[&str] = &[
    "body:json",
    "body:text",
    "body:xml",
    "body:graphql",
    "body:graphql:vars",
    "body:sparql",
    "script:pre-request",
    "script:post-response",
    "tests",
    "docs",
];

const BRU_KNOWN_BLOCKS: &[&str] = &[
    "meta",
    "get",
    "post",
    "put",
    "patch",
    "delete",
    "head",
    "options",
    "params:query",
    "params:path",
    "query",
    "headers",
    "auth:bearer",
    "auth:basic",
    "auth:apikey",
    "auth:digest",
    "auth:awsv4",
    "auth:oauth2",
    "body:json",
    "body:text",
    "body:xml",
    "body:form-urlencoded",
    "body:multipart-form",
    "body:graphql",
    "body:graphql:vars",
    "body:sparql",
    "vars:pre-request",
    "vars:post-response",
    "script:pre-request",
    "script:post-response",
    "assert",
    "tests",
    "docs",
];

/// Returns `true` when `text` looks like a Bruno `.bru` DSL file rather than JSON or YAML.
pub fn looks_like_bru(text: &str) -> bool {
    let trimmed = text.trim_start();
    if trimmed.is_empty() || trimmed.starts_with('{') || trimmed.starts_with('[') {
        return false;
    }
    let mut has_core_block = false;
    let mut has_closing_brace = false;
    for line in text.lines() {
        let stripped = line.trim_end();
        if stripped == "}" {
            has_closing_brace = true;
        }
        if let Some(name) = parse_block_header(line)
            && (name == "meta" || BRU_METHOD_BLOCKS.contains(&name))
        {
            has_core_block = true;
        }
    }
    has_core_block && has_closing_brace
}

/// Dispatches either a `.bru` string payload or a Bruno JSON export object.
pub fn import(value: &Value, spec_path: Option<&str>) -> Result<ImportBundle, ImportError> {
    match value {
        Value::String(raw_bru) => import_bru(raw_bru, spec_path),
        Value::Object(_) => import_json(value, spec_path),
        _ => Err(ImportError::Invalid("invalid Bruno document".into())),
    }
}

/// Imports a standalone `.bru` DSL file into a single-request [`ImportBundle`].
pub fn import_bru(text: &str, spec_path: Option<&str>) -> Result<ImportBundle, ImportError> {
    let blocks = parse_bru_blocks(text);
    if blocks.is_empty() {
        return Err(ImportError::Invalid("empty or invalid .bru file".into()));
    }

    let meta = blocks
        .get("meta")
        .map(|raw| parse_bru_dict(raw))
        .unwrap_or_default();

    let (method, method_block_raw) = BRU_METHOD_BLOCKS
        .iter()
        .find_map(|&m| blocks.get(m).map(|raw| (m, raw.as_str())))
        .ok_or_else(|| ImportError::Invalid("missing HTTP method block in .bru file".into()))?;
    let method_kv = parse_bru_dict(method_block_raw);

    let raw_url = dict_get(&method_kv, "url").unwrap_or_default();
    let req_name = dict_get(&meta, "name")
        .filter(|s| !s.is_empty())
        .or_else(|| {
            spec_path
                .and_then(|p| Path::new(p).file_stem())
                .and_then(|s| s.to_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        })
        .unwrap_or_else(|| format!("{} {raw_url}", method.to_ascii_uppercase()));

    let root_name = spec_path
        .and_then(|p| Path::new(p).parent())
        .and_then(|p| p.file_name())
        .and_then(|s| s.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| "Bruno".to_string());

    let mut bundle = ImportBundle::default();
    let root = Folder::new(root_name.clone(), None);
    let root_id = root.id;
    bundle.folders.push(root);

    let location = format!("{root_name} / {req_name}");
    let mut draft = RequestDraft {
        method: Method::parse(method).unwrap_or(Method::Get),
        ..Default::default()
    };

    let (base_url, inline_query) = match raw_url.split_once('?') {
        Some((b, q)) => (b.to_string(), Some(q.to_string())),
        None => (raw_url, None),
    };
    draft.url = colon_to_brace(&base_url);

    // Query params: prefer `params:query` (or legacy `query`), fall back to inline URL query.
    let query_block = blocks.get("params:query").or_else(|| blocks.get("query"));
    draft.params = if let Some(raw) = query_block {
        parse_bru_dict(raw)
    } else if let Some(q) = inline_query {
        q.split('&')
            .filter(|p| !p.is_empty())
            .map(|p| {
                let (k, v) = p.split_once('=').unwrap_or((p, ""));
                KeyValue::new(k, v)
            })
            .collect()
    } else {
        Vec::new()
    };

    // Path params: merge `params:path` with `{name}` extracted from URL.
    let mut path_params = blocks
        .get("params:path")
        .map(|raw| parse_bru_dict(raw))
        .unwrap_or_default();
    for pname in crate::url::extract_path_params(&draft.url) {
        if !path_params.iter().any(|p| p.key == pname) {
            path_params.push(KeyValue::new(pname, ""));
        }
    }
    path_params.retain(|p| !p.key.is_empty());
    draft.path_params = path_params;

    if let Some(raw) = blocks.get("headers") {
        draft.headers = parse_bru_dict(raw);
    }

    // Auth
    let auth_mode = dict_get(&method_kv, "auth")
        .unwrap_or_default()
        .to_ascii_lowercase();
    draft.auth = parse_bru_auth(&auth_mode, &blocks, &location, &mut bundle.warnings);

    // Body
    let body_mode = dict_get(&method_kv, "body")
        .unwrap_or_default()
        .to_ascii_lowercase();
    draft.body = parse_bru_body(&body_mode, &blocks, &location, &mut bundle.warnings);

    // Scripts & tests
    if let Some(pre) = blocks
        .get("script:pre-request")
        .filter(|s| !s.trim().is_empty())
    {
        draft.pre_script = ScriptSlot {
            enabled: true,
            code: pre.clone(),
        };
    }
    let mut post_parts: Vec<&str> = Vec::new();
    if let Some(post) = blocks
        .get("script:post-response")
        .filter(|s| !s.trim().is_empty())
    {
        post_parts.push(post.as_str());
    }
    if let Some(tests) = blocks.get("tests").filter(|s| !s.trim().is_empty()) {
        post_parts.push(tests.as_str());
    }
    if !post_parts.is_empty() {
        draft.post_script = ScriptSlot {
            enabled: true,
            code: post_parts.join("\n\n"),
        };
    }

    let mut saved = SavedRequest::new(req_name, draft);
    saved.folder = Some(root_id);
    bundle.requests.push(saved);
    Ok(bundle)
}

/// Imports a Bruno JSON collection export into an [`ImportBundle`].
pub fn import_json(value: &Value, _spec_path: Option<&str>) -> Result<ImportBundle, ImportError> {
    let items = value
        .get("items")
        .and_then(Value::as_array)
        .ok_or_else(|| ImportError::Invalid("missing items array".into()))?;

    let name = str_field(value, "name");
    let root_name = if name.trim().is_empty() {
        "Bruno Collection".to_string()
    } else {
        name.trim().to_string()
    };

    let mut cx = JsonCx {
        bundle: ImportBundle::default(),
    };
    let root = Folder::new(root_name.clone(), None);
    let root_id = root.id;
    cx.bundle.folders.push(root);

    if let Some(root_req) = value.pointer("/root/request") {
        cx.apply_folder_root(root_id, root_req, &root_name);
    }

    if let Some(envs) = value.get("environments").and_then(Value::as_array) {
        for env_val in envs {
            let env_name = str_field(env_val, "name");
            let env_name = if env_name.trim().is_empty() {
                "Environment".to_string()
            } else {
                env_name.trim().to_string()
            };
            let mut env = Environment::new(env_name);
            env.variables = json_variables(env_val.get("variables"));
            cx.bundle.environments.push(env);
        }
    }

    cx.import_items(items, root_id, &root_name);
    Ok(cx.bundle)
}

// ---------------------------------------------------------------------------
// .bru DSL parser helpers
// ---------------------------------------------------------------------------

fn parse_block_header(line: &str) -> Option<&str> {
    if line.starts_with(' ') || line.starts_with('\t') {
        return None;
    }
    let trimmed = line.trim_end();
    let name = trimmed.strip_suffix('{')?.trim_end();
    if name.is_empty() {
        return None;
    }
    BRU_KNOWN_BLOCKS.contains(&name).then_some(name)
}

fn parse_bru_blocks(text: &str) -> HashMap<String, String> {
    let lines: Vec<&str> = text.lines().collect();
    let mut blocks: HashMap<String, String> = HashMap::new();
    let mut idx = 0;

    while idx < lines.len() {
        let Some(name) = parse_block_header(lines[idx]) else {
            idx += 1;
            continue;
        };
        let is_raw = BRU_RAW_BLOCKS.contains(&name);
        idx += 1;
        let start = idx;
        let mut brace_depth: i32 = 1;

        while idx < lines.len() {
            let line = lines[idx];
            let is_col0_close =
                !line.starts_with(' ') && !line.starts_with('\t') && line.trim_end() == "}";

            if !is_raw {
                if is_col0_close {
                    break;
                }
                idx += 1;
                continue;
            }

            if is_col0_close {
                let next_is_boundary = lines[idx + 1..]
                    .iter()
                    .find(|l| !l.trim().is_empty())
                    .is_none_or(|next| parse_block_header(next).is_some());
                if brace_depth <= 1 || next_is_boundary {
                    break;
                }
            }

            brace_depth += count_braces_outside_strings(line);
            idx += 1;
        }

        let body = dedent_block(&lines[start..idx]);
        blocks.insert(name.to_string(), body);
        if idx < lines.len() {
            idx += 1;
        }
    }

    blocks
}

fn count_braces_outside_strings(line: &str) -> i32 {
    let mut delta = 0i32;
    let mut in_quote: Option<char> = None;
    let mut escaped = false;
    for ch in line.chars() {
        if let Some(q) = in_quote {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == q {
                in_quote = None;
            }
            continue;
        }
        match ch {
            '"' | '\'' | '`' => in_quote = Some(ch),
            '{' => delta += 1,
            '}' => delta -= 1,
            _ => {}
        }
    }
    delta
}

fn dedent_block(lines: &[&str]) -> String {
    let min_indent = lines
        .iter()
        .filter(|l| !l.trim().is_empty())
        .map(|l| l.len() - l.trim_start_matches([' ', '\t']).len())
        .min()
        .unwrap_or(0);
    let mut dedented: Vec<&str> = lines
        .iter()
        .map(|l| {
            if l.len() >= min_indent {
                &l[min_indent..]
            } else {
                l.trim_start()
            }
        })
        .collect();
    while dedented.first().is_some_and(|l| l.trim().is_empty()) {
        dedented.remove(0);
    }
    while dedented.last().is_some_and(|l| l.trim().is_empty()) {
        dedented.pop();
    }
    dedented.join("\n")
}

fn parse_bru_dict(raw: &str) -> Vec<KeyValue> {
    let mut rows = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with("//") {
            continue;
        }
        let Some((raw_key, raw_val)) = trimmed.split_once(':') else {
            continue;
        };
        let raw_key = raw_key.trim();
        let (enabled, key) = match raw_key.strip_prefix('~') {
            Some(k) => (false, k.trim()),
            None => (true, raw_key),
        };
        if key.is_empty() {
            continue;
        }
        let value = raw_val.trim();
        rows.push(KeyValue {
            key: key.to_string(),
            value: value.to_string(),
            enabled,
            description: String::new(),
        });
    }
    rows
}

fn dict_get(rows: &[KeyValue], key: &str) -> Option<String> {
    rows.iter()
        .find(|r| r.enabled && r.key.eq_ignore_ascii_case(key))
        .map(|r| r.value.clone())
}

fn parse_bru_auth(
    mode: &str,
    blocks: &HashMap<String, String>,
    location: &str,
    warnings: &mut Vec<ImportWarning>,
) -> AuthConfig {
    let effective_mode = if mode.is_empty() || mode == "inherit" {
        if blocks.contains_key("auth:bearer") {
            "bearer"
        } else if blocks.contains_key("auth:basic") {
            "basic"
        } else if blocks.contains_key("auth:apikey") {
            "apikey"
        } else if blocks.contains_key("auth:digest") {
            "digest"
        } else if blocks.contains_key("auth:awsv4") {
            "awsv4"
        } else if blocks.contains_key("auth:oauth2") {
            "oauth2"
        } else {
            return AuthConfig::Inherit;
        }
    } else {
        mode
    };

    let get_dict = |block_name: &str| {
        blocks
            .get(block_name)
            .map(|raw| parse_bru_dict(raw))
            .unwrap_or_default()
    };

    match effective_mode {
        "none" => AuthConfig::None,
        "inherit" => AuthConfig::Inherit,
        "bearer" => {
            let d = get_dict("auth:bearer");
            AuthConfig::Bearer {
                token: dict_get(&d, "token").unwrap_or_default(),
            }
        }
        "basic" => {
            let d = get_dict("auth:basic");
            AuthConfig::Basic {
                username: dict_get(&d, "username").unwrap_or_default(),
                password: dict_get(&d, "password").unwrap_or_default(),
            }
        }
        "apikey" => {
            let d = get_dict("auth:apikey");
            let placement = dict_get(&d, "placement")
                .unwrap_or_default()
                .to_ascii_lowercase();
            AuthConfig::ApiKey {
                key: dict_get(&d, "key").unwrap_or_default(),
                value: dict_get(&d, "value").unwrap_or_default(),
                location: if placement == "query" || placement == "queryparams" {
                    ApiKeyLocation::Query
                } else {
                    ApiKeyLocation::Header
                },
            }
        }
        "digest" => {
            let d = get_dict("auth:digest");
            AuthConfig::Digest {
                username: dict_get(&d, "username").unwrap_or_default(),
                password: dict_get(&d, "password").unwrap_or_default(),
            }
        }
        "awsv4" => {
            let d = get_dict("auth:awsv4");
            AuthConfig::AwsSigV4 {
                access_key: dict_get(&d, "accessKeyId").unwrap_or_default(),
                secret_key: dict_get(&d, "secretAccessKey").unwrap_or_default(),
                session_token: dict_get(&d, "sessionToken").unwrap_or_default(),
                region: dict_get(&d, "region").unwrap_or_default(),
                service: dict_get(&d, "service").unwrap_or_default(),
            }
        }
        "oauth2" => {
            let d = get_dict("auth:oauth2");
            let grant_raw = dict_get(&d, "grant_type")
                .unwrap_or_default()
                .to_ascii_lowercase();
            let grant = match grant_raw.as_str() {
                "client_credentials" => OAuth2Grant::ClientCredentials,
                "" | "authorization_code" => OAuth2Grant::AuthorizationCode,
                other => {
                    warnings.push(ImportWarning {
                        location: location.to_string(),
                        kind: WarningKind::UnsupportedAuth(format!("oauth2 {other}")),
                    });
                    return AuthConfig::Inherit;
                }
            };
            AuthConfig::OAuth2 {
                grant,
                token_url: dict_get(&d, "access_token_url").unwrap_or_default(),
                auth_url: dict_get(&d, "authorization_url").unwrap_or_default(),
                client_id: dict_get(&d, "client_id").unwrap_or_default(),
                client_secret: dict_get(&d, "client_secret").unwrap_or_default(),
                scope: dict_get(&d, "scope").unwrap_or_default(),
                redirect_port: 0,
                username: String::new(),
                password: String::new(),
                device_auth_url: String::new(),
                audience: String::new(),
                client_auth_in_body: false,
                use_id_token: false,
            }
        }
        other => {
            warnings.push(ImportWarning {
                location: location.to_string(),
                kind: WarningKind::UnsupportedAuth(other.to_string()),
            });
            AuthConfig::Inherit
        }
    }
}

fn parse_bru_body(
    mode: &str,
    blocks: &HashMap<String, String>,
    location: &str,
    warnings: &mut Vec<ImportWarning>,
) -> BodyKind {
    let effective_mode = if mode.is_empty() {
        if blocks.contains_key("body:json") {
            "json"
        } else if blocks.contains_key("body:xml") {
            "xml"
        } else if blocks.contains_key("body:text") {
            "text"
        } else if blocks.contains_key("body:form-urlencoded") {
            "formurlencoded"
        } else if blocks.contains_key("body:multipart-form") {
            "multipartform"
        } else if blocks.contains_key("body:graphql") {
            "graphql"
        } else {
            "none"
        }
    } else {
        mode
    };

    match effective_mode {
        "none" => BodyKind::None,
        "json" => BodyKind::Raw {
            format: RawFormat::Json,
            text: blocks.get("body:json").cloned().unwrap_or_default(),
        },
        "xml" => BodyKind::Raw {
            format: RawFormat::Xml,
            text: blocks.get("body:xml").cloned().unwrap_or_default(),
        },
        "text" => BodyKind::Raw {
            format: RawFormat::Text,
            text: blocks.get("body:text").cloned().unwrap_or_default(),
        },
        "formurlencoded" | "form-urlencoded" => BodyKind::FormUrlEncoded {
            fields: blocks
                .get("body:form-urlencoded")
                .map(|raw| parse_bru_dict(raw))
                .unwrap_or_default(),
        },
        "multipartform" | "multipart-form" => {
            let fields = blocks
                .get("body:multipart-form")
                .map(|raw| parse_bru_dict(raw))
                .unwrap_or_default()
                .into_iter()
                .map(|kv| {
                    let value = if let Some(inner) = kv
                        .value
                        .strip_prefix("@file(")
                        .and_then(|s| s.strip_suffix(')'))
                    {
                        FormValue::File {
                            path: inner.trim().into(),
                            content_type: None,
                        }
                    } else {
                        FormValue::Text { value: kv.value }
                    };
                    FormField {
                        key: kv.key,
                        enabled: kv.enabled,
                        description: kv.description,
                        value,
                    }
                })
                .collect();
            BodyKind::FormData { fields }
        }
        "graphql" => BodyKind::GraphQl {
            query: blocks.get("body:graphql").cloned().unwrap_or_default(),
            variables: blocks.get("body:graphql:vars").cloned().unwrap_or_default(),
            operation_name: String::new(),
        },
        other => {
            warnings.push(ImportWarning {
                location: location.to_string(),
                kind: WarningKind::UnsupportedBody(other.to_string()),
            });
            BodyKind::None
        }
    }
}

// ---------------------------------------------------------------------------
// Bruno JSON export helpers
// ---------------------------------------------------------------------------

struct JsonCx {
    bundle: ImportBundle,
}

impl JsonCx {
    fn warn(&mut self, location: &str, kind: WarningKind) {
        self.bundle.warnings.push(ImportWarning {
            location: location.to_string(),
            kind,
        });
    }

    fn folder_mut(&mut self, id: Ulid) -> Option<&mut Folder> {
        self.bundle.folders.iter_mut().find(|f| f.id == id)
    }

    fn apply_folder_root(&mut self, folder_id: Ulid, root_req: &Value, location: &str) {
        let auth = root_req
            .get("auth")
            .map(|a| self.json_auth(a, location))
            .unwrap_or(AuthConfig::Inherit);
        let headers = json_kv_rows(root_req.get("headers"));
        let (pre_script, post_script) = json_scripts(root_req);
        let vars = json_variables(root_req.pointer("/vars/req"));

        if let Some(folder) = self.folder_mut(folder_id) {
            folder.config.auth = auth;
            folder.config.headers = headers;
            if !pre_script.is_empty() {
                folder.config.pre_script = pre_script;
            }
            if !post_script.is_empty() {
                folder.config.post_script = post_script;
            }
        }
        if !vars.is_empty() {
            self.bundle.folder_vars.insert(folder_id, vars);
        }
    }

    fn import_items(&mut self, items: &[Value], folder_id: Ulid, parent_loc: &str) {
        for (idx, item) in items.iter().enumerate() {
            let item_type = str_field(item, "type").to_ascii_lowercase();
            if item_type == "folder" || item.get("items").is_some_and(Value::is_array) {
                let name = str_field(item, "name");
                let name = if name.trim().is_empty() {
                    "Folder".to_string()
                } else {
                    name.trim().to_string()
                };
                let mut child = Folder::new(name.clone(), Some(folder_id));
                child.order = item
                    .get("seq")
                    .and_then(Value::as_i64)
                    .unwrap_or(idx as i64);
                let child_id = child.id;
                let loc = format!("{parent_loc} / {name}");
                self.bundle.folders.push(child);
                if let Some(root_req) = item.pointer("/root/request") {
                    self.apply_folder_root(child_id, root_req, &loc);
                }
                if let Some(children) = item.get("items").and_then(Value::as_array) {
                    self.import_items(children, child_id, &loc);
                }
            } else {
                self.import_request(item, folder_id, parent_loc);
            }
        }
    }

    fn import_request(&mut self, item: &Value, folder_id: Ulid, parent_loc: &str) {
        let Some(req) = item.get("request").filter(|r| r.is_object()) else {
            return;
        };
        let method_raw = str_field(req, "method");
        let method_str = if method_raw.trim().is_empty() {
            "GET"
        } else {
            method_raw.trim()
        };
        let raw_url = str_field(req, "url");
        let name = match str_field(item, "name").trim() {
            "" => format!("{method_str} {raw_url}"),
            n => n.to_string(),
        };
        let location = format!("{parent_loc} / {name}");

        let mut draft = RequestDraft {
            method: Method::parse(method_str).unwrap_or_else(|| {
                self.warn(
                    &location,
                    WarningKind::Unsupported(format!("method {method_str}")),
                );
                Method::Get
            }),
            ..Default::default()
        };

        let (base_url, inline_query) = match raw_url.split_once('?') {
            Some((b, q)) => (b.to_string(), Some(q.to_string())),
            None => (raw_url, None),
        };
        draft.url = colon_to_brace(&base_url);

        let mut query_params = Vec::new();
        let mut path_params = Vec::new();
        if let Some(arr) = req.get("params").and_then(Value::as_array) {
            for p in arr {
                let row = KeyValue {
                    key: str_field(p, "name"),
                    value: str_field(p, "value"),
                    enabled: p.get("enabled").and_then(Value::as_bool) != Some(false),
                    description: str_field(p, "description"),
                };
                if str_field(p, "type").eq_ignore_ascii_case("path") {
                    path_params.push(row);
                } else {
                    query_params.push(row);
                }
            }
        }
        if query_params.is_empty()
            && let Some(q) = inline_query
        {
            for pair in q.split('&').filter(|p| !p.is_empty()) {
                let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
                query_params.push(KeyValue::new(k, v));
            }
        }
        for pname in crate::url::extract_path_params(&draft.url) {
            if !path_params.iter().any(|p| p.key == pname) {
                path_params.push(KeyValue::new(pname, ""));
            }
        }
        path_params.retain(|p| !p.key.is_empty());
        draft.params = query_params;
        draft.path_params = path_params;

        draft.headers = json_kv_rows(req.get("headers"));
        draft.body = self.json_body(req.get("body"), &location);
        draft.auth = match req.get("auth") {
            Some(a) => self.json_auth(a, &location),
            None => AuthConfig::Inherit,
        };
        let (pre_script, post_script) = json_scripts(req);
        draft.pre_script = pre_script;
        draft.post_script = post_script;

        let mut saved = SavedRequest::new(name, draft);
        saved.folder = Some(folder_id);
        self.bundle.requests.push(saved);
    }

    fn json_body(&mut self, body: Option<&Value>, location: &str) -> BodyKind {
        let Some(body) = body.filter(|b| b.is_object()) else {
            return BodyKind::None;
        };
        match str_field(body, "mode").to_ascii_lowercase().as_str() {
            "" | "none" => BodyKind::None,
            "json" => BodyKind::Raw {
                format: RawFormat::Json,
                text: str_field(body, "json"),
            },
            "xml" => BodyKind::Raw {
                format: RawFormat::Xml,
                text: str_field(body, "xml"),
            },
            "text" => BodyKind::Raw {
                format: RawFormat::Text,
                text: str_field(body, "text"),
            },
            "formurlencoded" | "form-urlencoded" => BodyKind::FormUrlEncoded {
                fields: json_kv_rows(body.get("formUrlEncoded")),
            },
            "multipartform" | "multipart-form" => {
                let fields = body
                    .get("multipartForm")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter(|f| f.is_object())
                    .map(|f| {
                        let key = str_field(f, "name");
                        let enabled = f.get("enabled").and_then(Value::as_bool) != Some(false);
                        let description = str_field(f, "description");
                        let is_file = str_field(f, "type").eq_ignore_ascii_case("file");
                        let value = if is_file {
                            let path = match f.get("value") {
                                Some(Value::Array(arr)) => arr
                                    .first()
                                    .and_then(Value::as_str)
                                    .unwrap_or_default()
                                    .to_string(),
                                Some(Value::String(s)) => s.clone(),
                                _ => String::new(),
                            };
                            FormValue::File {
                                path: path.into(),
                                content_type: f
                                    .get("contentType")
                                    .and_then(Value::as_str)
                                    .filter(|s| !s.is_empty())
                                    .map(str::to_string),
                            }
                        } else {
                            FormValue::Text {
                                value: str_field(f, "value"),
                            }
                        };
                        FormField {
                            key,
                            enabled,
                            description,
                            value,
                        }
                    })
                    .collect();
                BodyKind::FormData { fields }
            }
            "graphql" => {
                let gql = body.get("graphql").cloned().unwrap_or(Value::Null);
                let variables = match gql.get("variables") {
                    Some(Value::String(s)) => s.clone(),
                    Some(v @ Value::Object(_)) => {
                        serde_json::to_string_pretty(v).unwrap_or_default()
                    }
                    _ => String::new(),
                };
                BodyKind::GraphQl {
                    query: str_field(&gql, "query"),
                    variables,
                    operation_name: str_field(&gql, "operationName"),
                }
            }
            "file" => {
                let path = body
                    .get("file")
                    .and_then(Value::as_array)
                    .and_then(|arr| {
                        arr.iter()
                            .find(|f| f.get("selected").and_then(Value::as_bool) != Some(false))
                    })
                    .and_then(|f| f.get("filePath"))
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                BodyKind::Binary {
                    path: path.into(),
                    content_type: None,
                }
            }
            other => {
                self.warn(location, WarningKind::UnsupportedBody(other.to_string()));
                BodyKind::None
            }
        }
    }

    fn json_auth(&mut self, auth: &Value, location: &str) -> AuthConfig {
        let mode = str_field(auth, "mode").to_ascii_lowercase();
        match mode.as_str() {
            "" | "inherit" => AuthConfig::Inherit,
            "none" => AuthConfig::None,
            "bearer" => {
                let sub = auth.get("bearer").unwrap_or(&Value::Null);
                AuthConfig::Bearer {
                    token: str_field(sub, "token"),
                }
            }
            "basic" => {
                let sub = auth.get("basic").unwrap_or(&Value::Null);
                AuthConfig::Basic {
                    username: str_field(sub, "username"),
                    password: str_field(sub, "password"),
                }
            }
            "apikey" => {
                let sub = auth.get("apikey").unwrap_or(&Value::Null);
                let placement = str_field(sub, "placement").to_ascii_lowercase();
                AuthConfig::ApiKey {
                    key: str_field(sub, "key"),
                    value: str_field(sub, "value"),
                    location: if placement == "query" || placement == "queryparams" {
                        ApiKeyLocation::Query
                    } else {
                        ApiKeyLocation::Header
                    },
                }
            }
            "digest" => {
                let sub = auth.get("digest").unwrap_or(&Value::Null);
                AuthConfig::Digest {
                    username: str_field(sub, "username"),
                    password: str_field(sub, "password"),
                }
            }
            "awsv4" => {
                let sub = auth.get("awsv4").unwrap_or(&Value::Null);
                AuthConfig::AwsSigV4 {
                    access_key: str_field(sub, "accessKeyId"),
                    secret_key: str_field(sub, "secretAccessKey"),
                    session_token: str_field(sub, "sessionToken"),
                    region: str_field(sub, "region"),
                    service: str_field(sub, "service"),
                }
            }
            "oauth2" => {
                let sub = auth.get("oauth2").unwrap_or(&Value::Null);
                let grant_raw = str_field(sub, "grantType").to_ascii_lowercase();
                let grant = match grant_raw.as_str() {
                    "client_credentials" => OAuth2Grant::ClientCredentials,
                    "" | "authorization_code" => OAuth2Grant::AuthorizationCode,
                    other => {
                        self.warn(
                            location,
                            WarningKind::UnsupportedAuth(format!("oauth2 {other}")),
                        );
                        return AuthConfig::Inherit;
                    }
                };
                AuthConfig::OAuth2 {
                    grant,
                    token_url: str_field(sub, "accessTokenUrl"),
                    auth_url: str_field(sub, "authorizationUrl"),
                    client_id: str_field(sub, "clientId"),
                    client_secret: str_field(sub, "clientSecret"),
                    scope: str_field(sub, "scope"),
                    redirect_port: 0,
                    username: String::new(),
                    password: String::new(),
                    device_auth_url: String::new(),
                    audience: String::new(),
                    client_auth_in_body: false,
                    use_id_token: false,
                }
            }
            other => {
                self.warn(location, WarningKind::UnsupportedAuth(other.to_string()));
                AuthConfig::Inherit
            }
        }
    }
}

fn json_scripts(req: &Value) -> (ScriptSlot, ScriptSlot) {
    let pre = req
        .pointer("/script/req")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(|s| ScriptSlot {
            enabled: true,
            code: s.to_string(),
        })
        .unwrap_or_default();

    let mut post_parts: Vec<&str> = Vec::new();
    if let Some(res) = req
        .pointer("/script/res")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
    {
        post_parts.push(res);
    }
    if let Some(tests) = req
        .get("tests")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
    {
        post_parts.push(tests);
    }
    let post = if post_parts.is_empty() {
        ScriptSlot::default()
    } else {
        ScriptSlot {
            enabled: true,
            code: post_parts.join("\n\n"),
        }
    };
    (pre, post)
}

fn json_kv_rows(v: Option<&Value>) -> Vec<KeyValue> {
    v.and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|r| r.is_object())
        .map(|r| KeyValue {
            key: str_field(r, "name"),
            value: str_field(r, "value"),
            enabled: r.get("enabled").and_then(Value::as_bool) != Some(false),
            description: str_field(r, "description"),
        })
        .collect()
}

fn json_variables(v: Option<&Value>) -> Vec<Variable> {
    v.and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|r| !str_field(r, "name").is_empty())
        .map(|r| Variable {
            key: str_field(r, "name"),
            value: str_field(r, "value"),
            enabled: r.get("enabled").and_then(Value::as_bool) != Some(false),
            secret: r.get("secret").and_then(Value::as_bool) == Some(true),
            description: str_field(r, "description"),
        })
        .collect()
}

fn str_field(v: &Value, key: &str) -> String {
    match v.get(key) {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        Some(Value::Bool(b)) => b.to_string(),
        _ => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::import::bundle::ImportFormat;
    use crate::import::import_collection;

    #[test]
    fn imports_raw_bru_dsl_with_json_body_auth_params_and_scripts() {
        let bru = r#"meta {
  name: Create Order
  type: http
  seq: 2
}

post {
  url: {{baseUrl}}/orders/:orderId
  body: json
  auth: bearer
}

params:query {
  dryRun: true
  ~debug: 1
}

params:path {
  orderId: 99
}

headers {
  Content-Type: application/json
  ~X-Skip: off
}

auth:bearer {
  token: {{accessToken}}
}

body:json {
  {
    "item": "book",
    "qty": 2
  }
}

script:pre-request {
  console.log("before");
}

script:post-response {
  env.set("lastOrder", "99");
}

tests {
  test("status ok", () => {
    expect(response.status).toBe(201);
  });
}
"#;

        assert!(looks_like_bru(bru));
        let (fmt, bundle) = import_collection(bru, Some("/workspace/Orders/create.bru")).unwrap();
        assert_eq!(fmt, ImportFormat::Bruno);
        assert!(bundle.warnings.is_empty());
        assert_eq!(bundle.folders[0].name, "Orders");
        assert_eq!(bundle.requests.len(), 1);

        let r = &bundle.requests[0];
        assert_eq!(r.name, "Create Order");
        assert_eq!(r.draft.method, Method::Post);
        assert_eq!(r.draft.url, "{{baseUrl}}/orders/{orderId}");
        assert_eq!(r.draft.path_params, vec![KeyValue::new("orderId", "99")]);
        assert_eq!(r.draft.params.len(), 2);
        assert!(r.draft.params[0].enabled);
        assert!(!r.draft.params[1].enabled);
        assert_eq!(r.draft.params[1].key, "debug");
        assert_eq!(r.draft.headers.len(), 2);
        assert!(!r.draft.headers[1].enabled);
        assert_eq!(
            r.draft.auth,
            AuthConfig::Bearer {
                token: "{{accessToken}}".into()
            }
        );
        let BodyKind::Raw { format, text } = &r.draft.body else {
            panic!("expected raw json body");
        };
        assert_eq!(*format, RawFormat::Json);
        let parsed: Value = serde_json::from_str(text).unwrap();
        assert_eq!(parsed["item"], "book");
        assert_eq!(parsed["qty"], 2);
        assert_eq!(r.draft.pre_script.code, "console.log(\"before\");");
        assert!(r.draft.post_script.code.contains("env.set(\"lastOrder\""));
        assert!(r.draft.post_script.code.contains("test(\"status ok\""));
    }

    #[test]
    fn imports_raw_bru_graphql_multipart_form_and_apikey_auth() {
        let gql_bru = r#"meta {
  name: Viewer
  type: graphql
}

post {
  url: https://api.example.com/graphql
  body: graphql
  auth: apikey
}

auth:apikey {
  key: x-api-key
  value: my-key
  placement: query
}

body:graphql {
  query Viewer($id: ID!) {
    user(id: $id) {
      name
    }
  }
}

body:graphql:vars {
  {
    "id": "1"
  }
}
"#;
        let (fmt, b) = import_collection(gql_bru, None).unwrap();
        assert_eq!(fmt, ImportFormat::Bruno);
        let r = &b.requests[0];
        assert_eq!(
            r.draft.auth,
            AuthConfig::ApiKey {
                key: "x-api-key".into(),
                value: "my-key".into(),
                location: ApiKeyLocation::Query,
            }
        );
        let BodyKind::GraphQl {
            query, variables, ..
        } = &r.draft.body
        else {
            panic!("expected graphql body");
        };
        assert!(query.contains("user(id: $id)"));
        let v: Value = serde_json::from_str(variables).unwrap();
        assert_eq!(v["id"], "1");

        let multi_bru = r#"meta {
  name: Upload
  type: http
}

put {
  url: https://api.example.com/upload
  body: multipartForm
  auth: basic
}

auth:basic {
  username: u
  password: p
}

body:multipart-form {
  note: hello
  avatar: @file(/tmp/pic.png)
}
"#;
        let (_, b2) = import_collection(multi_bru, None).unwrap();
        let r2 = &b2.requests[0];
        assert_eq!(
            r2.draft.auth,
            AuthConfig::Basic {
                username: "u".into(),
                password: "p".into()
            }
        );
        let BodyKind::FormData { fields } = &r2.draft.body else {
            panic!("expected multipart body");
        };
        assert_eq!(fields[0], FormField::text("note", "hello"));
        assert_eq!(
            fields[1].value,
            FormValue::File {
                path: "/tmp/pic.png".into(),
                content_type: None
            }
        );
    }

    #[test]
    fn imports_bruno_json_collection_export() {
        let doc = serde_json::json!({
            "name": "Payments",
            "version": "1",
            "root": {
                "request": {
                    "auth": { "mode": "bearer", "bearer": { "token": "{{tok}}" } },
                    "vars": { "req": [{ "name": "baseUrl", "value": "https://pay.test", "enabled": true }] }
                }
            },
            "environments": [
                {
                    "name": "Sandbox",
                    "variables": [
                        { "name": "tok", "value": "sb-123", "enabled": true, "secret": true }
                    ]
                }
            ],
            "items": [
                {
                    "type": "folder",
                    "name": "Charges",
                    "seq": 1,
                    "items": [
                        {
                            "type": "http",
                            "name": "Get Charge",
                            "request": {
                                "method": "GET",
                                "url": "{{baseUrl}}/charges/:id",
                                "params": [
                                    { "name": "expand", "value": "customer", "type": "query", "enabled": true },
                                    { "name": "id", "value": "ch_1", "type": "path", "enabled": true }
                                ],
                                "headers": [{ "name": "Accept", "value": "application/json", "enabled": true }],
                                "auth": { "mode": "inherit" },
                                "body": { "mode": "none" },
                                "script": { "req": "console.log('pre');", "res": "console.log('post');" },
                                "tests": "expect(response.status).toBe(200);"
                            }
                        }
                    ]
                },
                {
                    "type": "http",
                    "name": "Create Form",
                    "request": {
                        "method": "POST",
                        "url": "{{baseUrl}}/forms",
                        "body": {
                            "mode": "formUrlEncoded",
                            "formUrlEncoded": [{ "name": "a", "value": "1", "enabled": true }]
                        }
                    }
                }
            ]
        })
        .to_string();

        let (fmt, bundle) = import_collection(&doc, None).unwrap();
        assert_eq!(fmt, ImportFormat::Bruno);
        assert!(bundle.warnings.is_empty());
        assert_eq!(bundle.folders.len(), 2);
        assert_eq!(bundle.folders[0].name, "Payments");
        assert_eq!(
            bundle.folders[0].config.auth,
            AuthConfig::Bearer {
                token: "{{tok}}".into()
            }
        );
        assert_eq!(
            bundle.folder_vars[&bundle.folders[0].id][0],
            Variable::new("baseUrl", "https://pay.test")
        );
        assert_eq!(bundle.environments.len(), 1);
        assert_eq!(bundle.environments[0].name, "Sandbox");
        assert!(bundle.environments[0].variables[0].secret);

        assert_eq!(bundle.requests.len(), 2);
        let charge = &bundle.requests[0];
        assert_eq!(charge.folder, Some(bundle.folders[1].id));
        assert_eq!(charge.draft.url, "{{baseUrl}}/charges/{id}");
        assert_eq!(
            charge.draft.params,
            vec![KeyValue::new("expand", "customer")]
        );
        assert_eq!(charge.draft.path_params, vec![KeyValue::new("id", "ch_1")]);
        assert_eq!(charge.draft.pre_script.code, "console.log('pre');");
        assert!(
            charge
                .draft
                .post_script
                .code
                .contains("console.log('post');")
        );
        assert!(
            charge
                .draft
                .post_script
                .code
                .contains("expect(response.status).toBe(200);")
        );

        let form = &bundle.requests[1];
        assert_eq!(
            form.draft.body,
            BodyKind::FormUrlEncoded {
                fields: vec![KeyValue::new("a", "1")]
            }
        );
    }
}
