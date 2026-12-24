//! Insomnia v4 export importer (JSON and YAML).
//!
//! Maps `workspace` → root folder, `request_group` → nested folders,
//! `environment` → environments and folder variables, and `request` → HTTP/GraphQL
//! [`SavedRequest`].

use std::collections::{BTreeMap, HashMap};

use serde_json::Value;

use super::bundle::{ImportBundle, ImportError, ImportWarning, WarningKind};
use super::postman::colon_to_brace;
use crate::folders::Folder;
use crate::model::{
    ApiKeyLocation, AuthConfig, BodyKind, Environment, FormField, FormValue, KeyValue, Method,
    OAuth2Grant, RawFormat, RequestDraft, SavedRequest, ScriptSlot, Ulid, Variable,
};

/// Imports an Insomnia v4 export JSON/YAML value into an [`ImportBundle`].
pub fn import(value: &Value, _spec_path: Option<&str>) -> Result<ImportBundle, ImportError> {
    let resources = value
        .get("resources")
        .and_then(Value::as_array)
        .ok_or_else(|| ImportError::Invalid("missing resources array".into()))?;

    let mut workspaces: Vec<&Value> = Vec::new();
    let mut groups: Vec<&Value> = Vec::new();
    let mut environments: Vec<&Value> = Vec::new();
    let mut requests: Vec<&Value> = Vec::new();

    for res in resources {
        match str_field(res, "_type").as_str() {
            "workspace" => workspaces.push(res),
            "request_group" => groups.push(res),
            "environment" => environments.push(res),
            "request" => requests.push(res),
            _ => {}
        }
    }

    let mut cx = Cx {
        bundle: ImportBundle::default(),
        id_map: HashMap::new(),
        location_map: HashMap::new(),
    };

    // Establish a single root folder invariant (`folders[0]` is always the root).
    let default_root_id = match workspaces.as_slice() {
        [] => {
            let root = Folder::new("Insomnia Export", None);
            let id = root.id;
            cx.bundle.folders.push(root);
            cx.location_map.insert(id, "Insomnia Export".to_string());
            id
        }
        [ws] => {
            let name = non_empty_name(ws, "Insomnia Workspace");
            let root = Folder::new(name.clone(), None);
            let id = root.id;
            cx.bundle.folders.push(root);
            let ws_id = str_field(ws, "_id");
            if !ws_id.is_empty() {
                cx.id_map.insert(ws_id, id);
            }
            cx.location_map.insert(id, name);
            id
        }
        many => {
            let root = Folder::new("Insomnia Export", None);
            let root_id = root.id;
            cx.bundle.folders.push(root);
            cx.location_map
                .insert(root_id, "Insomnia Export".to_string());
            for (idx, ws) in many.iter().enumerate() {
                let name = non_empty_name(ws, "Workspace");
                let mut child = Folder::new(name.clone(), Some(root_id));
                child.order = idx as i64;
                let id = child.id;
                cx.bundle.folders.push(child);
                let ws_id = str_field(ws, "_id");
                if !ws_id.is_empty() {
                    cx.id_map.insert(ws_id, id);
                }
                cx.location_map
                    .insert(id, format!("Insomnia Export / {name}"));
            }
            root_id
        }
    };

    // Sort groups deterministically by metaSortKey then name.
    groups.sort_by(|a, b| {
        sort_key(a)
            .total_cmp(&sort_key(b))
            .then_with(|| str_field(a, "name").cmp(&str_field(b, "name")))
    });

    // Insert request_groups in parent-before-child topological order.
    let mut pending: Vec<&Value> = groups;
    let mut order_counters: HashMap<Ulid, i64> = HashMap::new();
    while !pending.is_empty() {
        let mut next_pending = Vec::new();
        let mut progressed = false;

        for grp in pending {
            let parent_raw = str_field(grp, "parentId");
            let parent_id = if parent_raw.is_empty() {
                Some(default_root_id)
            } else {
                cx.id_map.get(&parent_raw).copied()
            };

            if let Some(pid) = parent_id {
                cx.add_group(grp, pid, &mut order_counters);
                progressed = true;
            } else {
                next_pending.push(grp);
            }
        }

        if !progressed {
            // Attach orphaned or cyclic groups directly to the root folder so nothing is dropped.
            for grp in next_pending {
                cx.add_group(grp, default_root_id, &mut order_counters);
            }
            break;
        }
        pending = next_pending;
    }

    // Import environments: base environments (parent is a workspace) populate root folder_vars;
    // all environments with variables (or named sub-environments) populate `bundle.environments`.
    environments.sort_by(|a, b| {
        sort_key(a)
            .total_cmp(&sort_key(b))
            .then_with(|| str_field(a, "name").cmp(&str_field(b, "name")))
    });
    for env_res in environments {
        let name = non_empty_name(env_res, "Environment");
        let vars = flatten_env_data(env_res.get("data"));
        let parent_raw = str_field(env_res, "parentId");
        let is_base_for_workspace = cx.id_map.get(&parent_raw).copied();

        if let Some(folder_id) = is_base_for_workspace
            && !vars.is_empty()
        {
            cx.bundle
                .folder_vars
                .entry(folder_id)
                .or_default()
                .extend(vars.clone());
        }

        let is_sub_env = is_base_for_workspace.is_none();
        if !vars.is_empty() || is_sub_env {
            let mut env = Environment::new(name);
            env.variables = vars;
            env.color = env_res
                .get("color")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            cx.bundle.environments.push(env);
        }
    }

    // Import requests in metaSortKey order.
    requests.sort_by(|a, b| {
        sort_key(a)
            .total_cmp(&sort_key(b))
            .then_with(|| str_field(a, "name").cmp(&str_field(b, "name")))
    });
    for req in requests {
        let parent_raw = str_field(req, "parentId");
        let folder_id = cx
            .id_map
            .get(&parent_raw)
            .copied()
            .unwrap_or(default_root_id);
        cx.add_request(req, folder_id);
    }

    Ok(cx.bundle)
}

struct Cx {
    bundle: ImportBundle,
    id_map: HashMap<String, Ulid>,
    location_map: HashMap<Ulid, String>,
}

impl Cx {
    fn warn(&mut self, location: &str, kind: WarningKind) {
        self.bundle.warnings.push(ImportWarning {
            location: location.to_string(),
            kind,
        });
    }

    fn add_group(&mut self, grp: &Value, parent_id: Ulid, order_counters: &mut HashMap<Ulid, i64>) {
        let name = non_empty_name(grp, "Folder");
        let parent_loc = self
            .location_map
            .get(&parent_id)
            .cloned()
            .unwrap_or_default();
        let location = if parent_loc.is_empty() {
            name.clone()
        } else {
            format!("{parent_loc} / {name}")
        };
        let order = order_counters.entry(parent_id).or_insert(0);
        let mut folder = Folder::new(name, Some(parent_id));
        folder.order = *order;
        *order += 1;

        if let Some(auth) = grp.get("authentication") {
            folder.config.auth = self.auth(auth, &location);
        }
        let headers = kv_rows(grp.get("headers"));
        if !headers.is_empty() {
            folder.config.headers = headers;
        }
        if let Some(code) = non_empty_str(grp, "preRequestScript") {
            folder.config.pre_script = ScriptSlot {
                enabled: true,
                code,
            };
        }
        if let Some(code) = non_empty_str(grp, "afterResponseScript") {
            folder.config.post_script = ScriptSlot {
                enabled: true,
                code,
            };
        }

        let id = folder.id;
        let group_vars = flatten_env_data(grp.get("environment"));
        if !group_vars.is_empty() {
            self.bundle.folder_vars.insert(id, group_vars);
        }
        let raw_id = str_field(grp, "_id");
        if !raw_id.is_empty() {
            self.id_map.insert(raw_id, id);
        }
        self.location_map.insert(id, location);
        self.bundle.folders.push(folder);
    }

    fn add_request(&mut self, req: &Value, folder_id: Ulid) {
        let parent_loc = self
            .location_map
            .get(&folder_id)
            .cloned()
            .unwrap_or_default();
        let method_raw = str_field(req, "method");
        let method_str = if method_raw.trim().is_empty() {
            "GET"
        } else {
            method_raw.trim()
        };
        let raw_url = normalize_insomnia_templates(&str_field(req, "url"));
        let name = match str_field(req, "name").trim() {
            "" => format!("{method_str} {raw_url}"),
            n => n.to_string(),
        };
        let location = if parent_loc.is_empty() {
            name.clone()
        } else {
            format!("{parent_loc} / {name}")
        };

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

        // Split inline query string if parameters array is absent/empty.
        let (base_url, inline_query) = match raw_url.split_once('?') {
            Some((b, q)) => (b.to_string(), Some(q.to_string())),
            None => (raw_url, None),
        };
        draft.url = colon_to_brace(&base_url);

        let mut params = kv_rows(req.get("parameters"));
        if params.is_empty()
            && let Some(q) = inline_query
        {
            for pair in q.split('&').filter(|p| !p.is_empty()) {
                let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
                params.push(KeyValue::new(k, v));
            }
        }
        draft.params = params;

        let mut path_params = kv_rows(req.get("pathParameters"));
        for pname in crate::url::extract_path_params(&draft.url) {
            if !path_params.iter().any(|p| p.key == pname) {
                path_params.push(KeyValue::new(pname, ""));
            }
        }
        path_params.retain(|p| !p.key.is_empty());
        draft.path_params = path_params;

        draft.headers = kv_rows(req.get("headers"));
        draft.body = self.body(req.get("body"), &draft.headers, &location);
        draft.auth = match req.get("authentication") {
            Some(auth) => self.auth(auth, &location),
            None => AuthConfig::Inherit,
        };
        if let Some(code) = non_empty_str(req, "preRequestScript") {
            draft.pre_script = ScriptSlot {
                enabled: true,
                code,
            };
        }
        if let Some(code) = non_empty_str(req, "afterResponseScript") {
            draft.post_script = ScriptSlot {
                enabled: true,
                code,
            };
        }

        let mut saved = SavedRequest::new(name, draft);
        saved.folder = Some(folder_id);
        self.bundle.requests.push(saved);
    }

    fn body(&mut self, body: Option<&Value>, headers: &[KeyValue], location: &str) -> BodyKind {
        let Some(body) = body.and_then(Value::as_object) else {
            return BodyKind::None;
        };
        if body.is_empty() {
            return BodyKind::None;
        }
        let mime = body
            .get("mimeType")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        let text = body
            .get("text")
            .and_then(Value::as_str)
            .map(normalize_insomnia_templates)
            .unwrap_or_default();

        match mime.as_str() {
            "application/graphql" => {
                if let Ok(parsed) = serde_json::from_str::<Value>(&text)
                    && parsed.is_object()
                {
                    let query = str_field(&parsed, "query");
                    let variables = match parsed.get("variables") {
                        Some(Value::String(s)) => s.clone(),
                        Some(v @ Value::Object(_)) => {
                            serde_json::to_string_pretty(v).unwrap_or_default()
                        }
                        _ => String::new(),
                    };
                    let operation_name = str_field(&parsed, "operationName");
                    return BodyKind::GraphQl {
                        query,
                        variables,
                        operation_name,
                    };
                }
                BodyKind::GraphQl {
                    query: text,
                    variables: String::new(),
                    operation_name: String::new(),
                }
            }
            "application/x-www-form-urlencoded" => BodyKind::FormUrlEncoded {
                fields: kv_rows(body.get("params")),
            },
            "multipart/form-data" => {
                let fields = body
                    .get("params")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter(|p| p.is_object())
                    .map(|p| {
                        let key = str_field(p, "name");
                        let enabled = p.get("disabled").and_then(Value::as_bool) != Some(true);
                        let description = str_field(p, "description");
                        let is_file = str_field(p, "type") == "file"
                            || p.get("fileName")
                                .and_then(Value::as_str)
                                .is_some_and(|s| !s.is_empty());
                        let value = if is_file {
                            FormValue::File {
                                path: str_field(p, "fileName").into(),
                                content_type: None,
                            }
                        } else {
                            FormValue::Text {
                                value: normalize_insomnia_templates(&str_field(p, "value")),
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
            "application/octet-stream" => {
                let path = body
                    .get("fileName")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                BodyKind::Binary {
                    path: path.into(),
                    content_type: Some("application/octet-stream".into()),
                }
            }
            m if m.contains("json") => BodyKind::Raw {
                format: RawFormat::Json,
                text,
            },
            m if m.contains("xml") || m.contains("html") => BodyKind::Raw {
                format: RawFormat::Xml,
                text,
            },
            "" => {
                if let Some(file_name) = body
                    .get("fileName")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    return BodyKind::Binary {
                        path: file_name.into(),
                        content_type: None,
                    };
                }
                if text.is_empty() {
                    BodyKind::None
                } else {
                    BodyKind::Raw {
                        format: infer_raw_format(headers),
                        text,
                    }
                }
            }
            m if m.starts_with("text/") => BodyKind::Raw {
                format: RawFormat::Text,
                text,
            },
            other => {
                if !text.is_empty() {
                    BodyKind::Raw {
                        format: RawFormat::Text,
                        text,
                    }
                } else {
                    self.warn(location, WarningKind::UnsupportedBody(other.to_string()));
                    BodyKind::None
                }
            }
        }
    }

    fn auth(&mut self, auth: &Value, location: &str) -> AuthConfig {
        let Some(obj) = auth.as_object() else {
            return AuthConfig::Inherit;
        };
        if obj.is_empty() {
            return AuthConfig::Inherit;
        }
        if obj.get("disabled").and_then(Value::as_bool) == Some(true) {
            return AuthConfig::Inherit;
        }
        let kind = str_field(auth, "type").to_ascii_lowercase();
        let field = |k: &str| normalize_insomnia_templates(&str_field(auth, k));
        match kind.as_str() {
            "" => AuthConfig::Inherit,
            "none" => AuthConfig::None,
            "bearer" => AuthConfig::Bearer {
                token: field("token"),
            },
            "basic" => AuthConfig::Basic {
                username: field("username"),
                password: field("password"),
            },
            "apikey" => {
                let add_to = str_field(auth, "addTo").to_ascii_lowercase();
                let location = if add_to == "queryparams" || add_to == "query" {
                    ApiKeyLocation::Query
                } else {
                    ApiKeyLocation::Header
                };
                AuthConfig::ApiKey {
                    key: field("key"),
                    value: field("value"),
                    location,
                }
            }
            "digest" => AuthConfig::Digest {
                username: field("username"),
                password: field("password"),
            },
            "iam" | "aws" | "awsv4" => AuthConfig::AwsSigV4 {
                access_key: field("accessKeyId"),
                secret_key: field("secretAccessKey"),
                session_token: field("sessionToken"),
                region: field("region"),
                service: field("service"),
            },
            "oauth2" => {
                let grant_raw = str_field(auth, "grantType").to_ascii_lowercase();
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
                    token_url: field("accessTokenUrl"),
                    auth_url: field("authorizationUrl"),
                    client_id: field("clientId"),
                    client_secret: field("clientSecret"),
                    scope: field("scope"),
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

/// Converts Insomnia `{{ _.var }}` / `{{ var }}` template references to GetCat's `{{var}}`.
fn normalize_insomnia_templates(input: &str) -> String {
    if !input.contains("{{") {
        return input.to_string();
    }
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(start) = rest.find("{{") {
        out.push_str(&rest[..start]);
        let after_open = &rest[start + 2..];
        let Some(end) = after_open.find("}}") else {
            out.push_str(&rest[start..]);
            return out;
        };
        let inner = after_open[..end].trim();
        let stripped = inner.strip_prefix("_.").unwrap_or(inner).trim();
        if !stripped.is_empty()
            && stripped
                .chars()
                .all(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '.'))
        {
            out.push_str("{{");
            out.push_str(stripped);
            out.push_str("}}");
        } else {
            out.push_str(&rest[start..start + 2 + end + 2]);
        }
        rest = &after_open[end + 2..];
    }
    out.push_str(rest);
    out
}

/// Flattens an Insomnia environment `data` JSON object into sorted [`Variable`] entries.
fn flatten_env_data(data: Option<&Value>) -> Vec<Variable> {
    let Some(obj) = data.and_then(Value::as_object) else {
        return Vec::new();
    };
    let mut flat: BTreeMap<String, String> = BTreeMap::new();
    flatten_object("", obj, &mut flat);
    flat.into_iter().map(|(k, v)| Variable::new(k, v)).collect()
}

fn flatten_object(
    prefix: &str,
    map: &serde_json::Map<String, Value>,
    out: &mut BTreeMap<String, String>,
) {
    for (k, v) in map {
        let key = if prefix.is_empty() {
            k.clone()
        } else {
            format!("{prefix}.{k}")
        };
        match v {
            Value::Object(nested) => flatten_object(&key, nested, out),
            Value::Null => {}
            Value::String(s) => {
                out.insert(key, s.clone());
            }
            Value::Number(n) => {
                out.insert(key, n.to_string());
            }
            Value::Bool(b) => {
                out.insert(key, b.to_string());
            }
            Value::Array(_) => {
                if let Ok(s) = serde_json::to_string(v) {
                    out.insert(key, s);
                }
            }
        }
    }
}

fn kv_rows(v: Option<&Value>) -> Vec<KeyValue> {
    v.and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|r| r.is_object())
        .map(|r| KeyValue {
            key: str_field(r, "name"),
            value: normalize_insomnia_templates(&str_field(r, "value")),
            enabled: r.get("disabled").and_then(Value::as_bool) != Some(true),
            description: str_field(r, "description"),
        })
        .collect()
}

fn infer_raw_format(headers: &[KeyValue]) -> RawFormat {
    let ct = headers
        .iter()
        .find(|h| h.enabled && h.key.eq_ignore_ascii_case("content-type"))
        .map(|h| h.value.to_ascii_lowercase())
        .unwrap_or_default();
    if ct.contains("json") {
        RawFormat::Json
    } else if ct.contains("xml") || ct.contains("html") {
        RawFormat::Xml
    } else {
        RawFormat::Text
    }
}

fn sort_key(v: &Value) -> f64 {
    v.get("metaSortKey").and_then(Value::as_f64).unwrap_or(0.0)
}

fn non_empty_name(v: &Value, fallback: &str) -> String {
    let name = str_field(v, "name");
    let trimmed = name.trim();
    if trimmed.is_empty() {
        fallback.to_string()
    } else {
        trimmed.to_string()
    }
}

fn non_empty_str(v: &Value, key: &str) -> Option<String> {
    v.get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(str::to_string)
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
    use crate::import::bundle::{ImportFormat, detect};
    use crate::import::import_collection;

    #[test]
    fn imports_insomnia_v4_json_workspace_groups_envs_bodies_and_auth() {
        let doc = serde_json::json!({
            "_type": "export",
            "__export_format": 4,
            "resources": [
                { "_id": "wrk_1", "_type": "workspace", "name": "Store API", "parentId": null },
                {
                    "_id": "env_base",
                    "_type": "environment",
                    "parentId": "wrk_1",
                    "name": "Base Environment",
                    "data": { "base_url": "https://api.store.test", "auth": { "token": "tok-1" } }
                },
                {
                    "_id": "env_prod",
                    "_type": "environment",
                    "parentId": "env_base",
                    "name": "Production",
                    "color": "#ef4444",
                    "data": { "base_url": "https://prod.store.test" }
                },
                {
                    "_id": "fld_child",
                    "_type": "request_group",
                    "parentId": "fld_users",
                    "name": "Admin",
                    "metaSortKey": 2
                },
                {
                    "_id": "fld_users",
                    "_type": "request_group",
                    "parentId": "wrk_1",
                    "name": "Users",
                    "metaSortKey": 1,
                    "authentication": { "type": "bearer", "token": "{{ _.auth.token }}" }
                },
                {
                    "_id": "req_json",
                    "_type": "request",
                    "parentId": "fld_users",
                    "name": "Create User",
                    "method": "POST",
                    "url": "{{ _.base_url }}/users/:id",
                    "headers": [
                        { "name": "Content-Type", "value": "application/json" },
                        { "name": "X-Debug", "value": "1", "disabled": true }
                    ],
                    "parameters": [
                        { "name": "notify", "value": "true" }
                    ],
                    "pathParameters": [
                        { "name": "id", "value": "7" }
                    ],
                    "body": {
                        "mimeType": "application/json",
                        "text": "{\"name\":\"Alice\"}"
                    },
                    "authentication": {
                        "type": "apikey",
                        "key": "X-API-Key",
                        "value": "secret",
                        "addTo": "header"
                    },
                    "metaSortKey": 1
                },
                {
                    "_id": "req_gql",
                    "_type": "request",
                    "parentId": "fld_child",
                    "name": "Viewer Query",
                    "method": "POST",
                    "url": "{{ _.base_url }}/graphql",
                    "body": {
                        "mimeType": "application/graphql",
                        "text": "{\"query\":\"{ viewer { id } }\",\"variables\":{\"limit\":5},\"operationName\":\"Viewer\"}"
                    },
                    "authentication": {
                        "type": "basic",
                        "username": "admin",
                        "password": "pw"
                    },
                    "metaSortKey": 2
                },
                {
                    "_id": "req_form",
                    "_type": "request",
                    "parentId": "wrk_1",
                    "name": "Form Submit",
                    "method": "POST",
                    "url": "https://api.store.test/form",
                    "body": {
                        "mimeType": "application/x-www-form-urlencoded",
                        "params": [
                            { "name": "a", "value": "1" },
                            { "name": "b", "value": "2", "disabled": true }
                        ]
                    },
                    "authentication": { "type": "digest", "username": "du", "password": "dp" },
                    "metaSortKey": 3
                },
                {
                    "_id": "req_multi",
                    "_type": "request",
                    "parentId": "wrk_1",
                    "name": "Upload",
                    "method": "PUT",
                    "url": "https://api.store.test/upload",
                    "body": {
                        "mimeType": "multipart/form-data",
                        "params": [
                            { "name": "caption", "value": "hi" },
                            { "name": "avatar", "type": "file", "fileName": "/tmp/a.png" }
                        ]
                    },
                    "authentication": {
                        "type": "oauth2",
                        "grantType": "client_credentials",
                        "accessTokenUrl": "https://auth.store.test/token",
                        "clientId": "cid",
                        "clientSecret": "csec",
                        "scope": "read"
                    },
                    "metaSortKey": 4
                },
                {
                    "_id": "req_xml",
                    "_type": "request",
                    "parentId": "wrk_1",
                    "name": "XML Ping",
                    "method": "POST",
                    "url": "https://api.store.test/xml",
                    "body": { "mimeType": "application/xml", "text": "<ping/>" },
                    "metaSortKey": 5
                }
            ]
        })
        .to_string();

        let (fmt, bundle) = import_collection(&doc, None).unwrap();
        assert_eq!(fmt, ImportFormat::Insomnia);
        assert!(bundle.warnings.is_empty(), "{:?}", bundle.warnings);

        // Folders in topological order: Store API -> Users -> Admin
        let names: Vec<&str> = bundle.folders.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(names, ["Store API", "Users", "Admin"]);
        assert_eq!(bundle.folders[1].parent, Some(bundle.folders[0].id));
        assert_eq!(bundle.folders[2].parent, Some(bundle.folders[1].id));
        assert_eq!(
            bundle.folders[1].config.auth,
            AuthConfig::Bearer {
                token: "{{auth.token}}".into()
            }
        );

        // Environments & root folder vars
        let root_vars = &bundle.folder_vars[&bundle.folders[0].id];
        assert!(
            root_vars
                .iter()
                .any(|v| v.key == "base_url" && v.value == "https://api.store.test")
        );
        assert!(
            root_vars
                .iter()
                .any(|v| v.key == "auth.token" && v.value == "tok-1")
        );
        let prod = bundle
            .environments
            .iter()
            .find(|e| e.name == "Production")
            .unwrap();
        assert_eq!(prod.color.as_deref(), Some("#ef4444"));
        assert_eq!(prod.variables[0].value, "https://prod.store.test");

        // Requests
        assert_eq!(bundle.requests.len(), 5);
        let create = &bundle.requests[0];
        assert_eq!(create.draft.url, "{{base_url}}/users/{id}");
        assert_eq!(create.draft.path_params, vec![KeyValue::new("id", "7")]);
        assert_eq!(create.draft.params, vec![KeyValue::new("notify", "true")]);
        assert!(!create.draft.headers[1].enabled);
        assert_eq!(
            create.draft.body,
            BodyKind::Raw {
                format: RawFormat::Json,
                text: "{\"name\":\"Alice\"}".into()
            }
        );
        assert_eq!(
            create.draft.auth,
            AuthConfig::ApiKey {
                key: "X-API-Key".into(),
                value: "secret".into(),
                location: ApiKeyLocation::Header,
            }
        );

        let gql = &bundle.requests[1];
        assert_eq!(gql.folder, Some(bundle.folders[2].id));
        assert!(matches!(
            &gql.draft.body,
            BodyKind::GraphQl { query, operation_name, .. }
                if query == "{ viewer { id } }" && operation_name == "Viewer"
        ));
        assert_eq!(
            gql.draft.auth,
            AuthConfig::Basic {
                username: "admin".into(),
                password: "pw".into()
            }
        );

        let form = &bundle.requests[2];
        assert!(matches!(form.draft.body, BodyKind::FormUrlEncoded { .. }));
        assert_eq!(
            form.draft.auth,
            AuthConfig::Digest {
                username: "du".into(),
                password: "dp".into()
            }
        );

        let multi = &bundle.requests[3];
        let BodyKind::FormData { fields } = &multi.draft.body else {
            panic!("expected multipart body");
        };
        assert_eq!(fields[0], FormField::text("caption", "hi"));
        assert_eq!(
            fields[1].value,
            FormValue::File {
                path: "/tmp/a.png".into(),
                content_type: None
            }
        );
        assert!(matches!(
            multi.draft.auth,
            AuthConfig::OAuth2 {
                grant: OAuth2Grant::ClientCredentials,
                ..
            }
        ));

        let xml = &bundle.requests[4];
        assert_eq!(
            xml.draft.body,
            BodyKind::Raw {
                format: RawFormat::Xml,
                text: "<ping/>".into()
            }
        );
    }

    #[test]
    fn imports_insomnia_v4_yaml() {
        let yaml = r#"
_type: export
__export_format: 4
resources:
  - _id: wrk_yaml
    _type: workspace
    name: YAML Workspace
    parentId: null
  - _id: req_1
    _type: request
    parentId: wrk_yaml
    name: Health
    method: GET
    url: https://example.com/health?verbose=1
    headers:
      - name: Accept
        value: text/plain
    body:
      mimeType: text/plain
      text: hello
"#;
        let (fmt, _) = detect(yaml).unwrap();
        assert_eq!(fmt, ImportFormat::Insomnia);
        let (fmt, bundle) = import_collection(yaml, None).unwrap();
        assert_eq!(fmt, ImportFormat::Insomnia);
        assert_eq!(bundle.folders[0].name, "YAML Workspace");
        assert_eq!(bundle.requests.len(), 1);
        assert_eq!(bundle.requests[0].draft.url, "https://example.com/health");
        assert_eq!(
            bundle.requests[0].draft.params,
            vec![KeyValue::new("verbose", "1")]
        );
        assert_eq!(
            bundle.requests[0].draft.body,
            BodyKind::Raw {
                format: RawFormat::Text,
                text: "hello".into()
            }
        );
    }
}
