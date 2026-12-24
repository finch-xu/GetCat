//! OpenAPI 3.1.0 exporter (JSON and YAML).
//!
//! Exports a folder and its descendant saved HTTP requests into an OpenAPI `3.1.0` specification:
//! `info`, `servers` (from root folder `base_url` or common origin), `tags` from subfolders,
//! `paths` with path/query/header parameters and `requestBody` (with inferred JSON schemas and
//! parsed JSON examples), and `components.securitySchemes` from Bearer/Basic/ApiKey/OAuth2/Digest
//! authentication.

use std::collections::{BTreeMap, HashSet};

use serde_json::{Map, Value, json};
use url::Url;

use crate::folders::Collections;
use crate::folders::effective::compose;
use crate::import::postman::colon_to_brace;
use crate::model::{
    ApiKeyLocation, AuthConfig, BodyKind, FormValue, KeyValue, OAuth2Grant, RawFormat, RequestKind,
    ResponseExample, SavedRequest, Ulid,
};

/// Exports `root` folder and its descendant HTTP requests as pretty-printed OpenAPI 3.1.0 JSON.
/// Returns `None` if `root` does not exist in `tree`.
pub fn export_openapi_json(
    tree: &Collections,
    root: Ulid,
    requests: &[SavedRequest],
) -> Option<String> {
    let doc = build_openapi_value(tree, root, requests)?;
    serde_json::to_string_pretty(&doc).ok()
}

/// Exports `root` folder and its descendant HTTP requests as OpenAPI 3.1.0 YAML.
/// Returns `None` if `root` does not exist in `tree`.
pub fn export_openapi_yaml(
    tree: &Collections,
    root: Ulid,
    requests: &[SavedRequest],
) -> Option<String> {
    let doc = build_openapi_value(tree, root, requests)?;
    serde_yaml_ng::to_string(&doc).ok()
}

/// Builds the OpenAPI 3.1.0 document as a [`serde_json::Value`].
pub fn build_openapi_value(
    tree: &Collections,
    root: Ulid,
    requests: &[SavedRequest],
) -> Option<Value> {
    let root_folder = tree.get(root)?;

    let mut entries: Vec<CollectedRequest> = Vec::new();
    let mut tags: Vec<(String, String)> = Vec::new();
    collect_folder(tree, root, None, requests, &mut tags, &mut entries);

    // Determine primary server from root folder (or ancestor) base_url, or common origin across requests.
    let inherited_base = tree
        .config_chain(Some(root))
        .into_iter()
        .rev()
        .find_map(|(_, cfg)| {
            let trimmed = cfg.base_url.trim().trim_end_matches('/');
            (!trimmed.is_empty()).then(|| trimmed.to_string())
        });

    let mut server_urls: Vec<String> = Vec::new();
    if let Some(base) = inherited_base {
        server_urls.push(base);
    } else {
        for item in &entries {
            if let Some(origin) = extract_server_prefix(&item.effective_url)
                && !server_urls.contains(&origin)
            {
                server_urls.push(origin);
            }
        }
    }

    let mut paths: BTreeMap<String, Map<String, Value>> = BTreeMap::new();
    let mut security_schemes: BTreeMap<String, Value> = BTreeMap::new();
    let mut used_op_ids: HashSet<String> = HashSet::new();

    for item in entries {
        let (path, inline_query) = extract_path_and_query(&item.effective_url, &server_urls);
        let method_key = item.draft.method.as_str().to_ascii_lowercase();

        let mut op = Map::new();
        op.insert("summary".into(), json!(item.name));
        if !item.draft.description.is_empty() {
            op.insert("description".into(), json!(item.draft.description));
        }
        let op_id = unique_operation_id(&item.name, &method_key, &path, &mut used_op_ids);
        op.insert("operationId".into(), json!(op_id));

        if let Some(tag) = &item.tag {
            op.insert("tags".into(), json!([tag]));
        }

        let params = build_parameters(
            &path,
            &item.draft.path_params,
            &item.draft.params,
            &inline_query,
            &item.draft.headers,
        );
        if !params.is_empty() {
            op.insert("parameters".into(), Value::Array(params));
        }

        if let Some(req_body) = build_request_body(&item.draft.body, &item.draft.headers) {
            op.insert("requestBody".into(), req_body);
        }

        if let Some((scheme_name, scopes)) =
            register_security(&item.draft.auth, &mut security_schemes)
        {
            let mut req_obj = Map::new();
            req_obj.insert(scheme_name, json!(scopes));
            op.insert(
                "security".into(),
                Value::Array(vec![Value::Object(req_obj)]),
            );
        }

        op.insert("responses".into(), build_responses(&item.examples));

        paths
            .entry(path)
            .or_default()
            .insert(method_key, Value::Object(op));
    }

    let mut doc = Map::new();
    doc.insert("openapi".into(), json!("3.1.0"));
    let mut info = Map::new();
    info.insert("title".into(), json!(root_folder.name));
    info.insert("version".into(), json!("1.0.0"));
    if !root_folder.config.description.is_empty() {
        info.insert("description".into(), json!(root_folder.config.description));
    }
    doc.insert("info".into(), Value::Object(info));

    if !server_urls.is_empty() {
        let servers: Vec<Value> = server_urls
            .into_iter()
            .map(|u| json!({ "url": u }))
            .collect();
        doc.insert("servers".into(), Value::Array(servers));
    }

    if !tags.is_empty() {
        let tag_objs: Vec<Value> = tags
            .into_iter()
            .map(|(name, desc)| {
                let mut obj = Map::new();
                obj.insert("name".into(), json!(name));
                if !desc.is_empty() {
                    obj.insert("description".into(), json!(desc));
                }
                Value::Object(obj)
            })
            .collect();
        doc.insert("tags".into(), Value::Array(tag_objs));
    }

    let mut paths_map = Map::new();
    for (p, methods) in paths {
        paths_map.insert(p, Value::Object(methods));
    }
    doc.insert("paths".into(), Value::Object(paths_map));

    if !security_schemes.is_empty() {
        let mut schemes_map = Map::new();
        for (k, v) in security_schemes {
            schemes_map.insert(k, v);
        }
        doc.insert(
            "components".into(),
            json!({
                "securitySchemes": Value::Object(schemes_map),
            }),
        );
    }

    Some(Value::Object(doc))
}

struct CollectedRequest {
    name: String,
    tag: Option<String>,
    effective_url: String,
    draft: crate::model::RequestDraft,
    examples: Vec<ResponseExample>,
}

fn collect_folder(
    tree: &Collections,
    folder_id: Ulid,
    tag_prefix: Option<&str>,
    requests: &[SavedRequest],
    tags: &mut Vec<(String, String)>,
    out: &mut Vec<CollectedRequest>,
) {
    let mut own: Vec<&SavedRequest> = requests
        .iter()
        .filter(|r| r.folder == Some(folder_id) && r.draft.kind == RequestKind::Http)
        .collect();
    own.sort_by_key(|r| r.name.to_lowercase());

    for req in own {
        let configs = tree.config_chain(req.folder);
        let (effective, _) = compose(req.draft.clone(), &configs);
        let effective_url = effective.url.trim().to_string();
        out.push(CollectedRequest {
            name: req.name.clone(),
            tag: tag_prefix.map(str::to_string),
            effective_url,
            draft: effective,
            examples: req.examples.clone(),
        });
    }

    for child in tree.children(Some(folder_id)) {
        let child_tag = match tag_prefix {
            Some(parent) => format!("{parent} / {}", child.name),
            None => child.name.clone(),
        };
        if !tags.iter().any(|(name, _)| name == &child_tag) {
            tags.push((child_tag.clone(), child.config.description.clone()));
        }
        collect_folder(tree, child.id, Some(&child_tag), requests, tags, out);
    }
}

fn extract_server_prefix(raw_url: &str) -> Option<String> {
    let trimmed = raw_url.trim();
    if trimmed.is_empty() || trimmed.starts_with('/') {
        return None;
    }
    if let Ok(parsed) = Url::parse(trimmed)
        && matches!(parsed.scheme(), "http" | "https")
        && let Some(host) = parsed.host_str()
    {
        return Some(match parsed.port() {
            Some(port) => format!("{}://{host}:{port}", parsed.scheme()),
            None => format!("{}://{host}", parsed.scheme()),
        });
    }
    // Template-prefixed URL like `{{baseUrl}}/users`.
    if trimmed.starts_with("{{")
        && let Some(end) = trimmed.find("}}")
    {
        let token = &trimmed[..end + 2];
        let rest = &trimmed[end + 2..];
        if rest.is_empty() || rest.starts_with('/') {
            return Some(token.to_string());
        }
    }
    None
}

fn extract_path_and_query(raw_url: &str, servers: &[String]) -> (String, Vec<(String, String)>) {
    let (without_frag, _) = raw_url.split_once('#').unwrap_or((raw_url, ""));
    let (without_query, inline_query_raw) = without_frag
        .split_once('?')
        .map(|(b, q)| (b, Some(q)))
        .unwrap_or((without_frag, None));

    let inline_query: Vec<(String, String)> = inline_query_raw
        .map(|q| {
            url::form_urlencoded::parse(q.as_bytes())
                .map(|(k, v)| (k.into_owned(), v.into_owned()))
                .collect()
        })
        .unwrap_or_default();

    let mut path_str = without_query.trim().to_string();
    let mut matched = false;
    for srv in servers {
        let srv_clean = srv.trim_end_matches('/');
        if let Some(rest) = path_str.strip_prefix(srv_clean)
            && (rest.is_empty() || rest.starts_with('/'))
        {
            path_str = if rest.is_empty() {
                "/".to_string()
            } else {
                rest.to_string()
            };
            matched = true;
            break;
        }
    }

    if !matched {
        if let Ok(parsed) = Url::parse(&path_str) {
            let p = parsed.path();
            path_str = if p.is_empty() {
                "/".to_string()
            } else {
                p.to_string()
            };
        } else if let Some(prefix) = extract_server_prefix(&path_str)
            && let Some(rest) = path_str.strip_prefix(&prefix)
        {
            path_str = if rest.is_empty() {
                "/".to_string()
            } else {
                rest.to_string()
            };
        }
    }

    path_str = colon_to_brace(&path_str);
    if !path_str.starts_with('/') {
        path_str.insert(0, '/');
    }

    (path_str, inline_query)
}

fn build_parameters(
    path: &str,
    path_params: &[KeyValue],
    query_params: &[KeyValue],
    inline_query: &[(String, String)],
    headers: &[KeyValue],
) -> Vec<Value> {
    let mut out = Vec::new();

    // Path parameters from `{name}` placeholders in path.
    for pname in crate::url::extract_path_params(path) {
        let row = path_params.iter().find(|p| p.key == pname);
        let mut param = json!({
            "name": pname,
            "in": "path",
            "required": true,
            "schema": { "type": "string" },
        });
        if let Some(r) = row {
            if !r.value.is_empty() {
                param["example"] = json!(r.value);
            }
            if !r.description.is_empty() {
                param["description"] = json!(r.description);
            }
        }
        out.push(param);
    }

    // Query parameters (enabled params + any inline query pairs not already present).
    let mut seen_query: HashSet<String> = HashSet::new();
    for p in query_params
        .iter()
        .filter(|p| p.enabled && !p.key.trim().is_empty())
    {
        seen_query.insert(p.key.clone());
        let mut param = json!({
            "name": p.key,
            "in": "query",
            "schema": { "type": "string" },
        });
        if !p.value.is_empty() {
            param["example"] = json!(p.value);
        }
        if !p.description.is_empty() {
            param["description"] = json!(p.description);
        }
        out.push(param);
    }
    for (k, v) in inline_query {
        if k.trim().is_empty() || seen_query.contains(k) {
            continue;
        }
        seen_query.insert(k.clone());
        let mut param = json!({
            "name": k,
            "in": "query",
            "schema": { "type": "string" },
        });
        if !v.is_empty() {
            param["example"] = json!(v);
        }
        out.push(param);
    }

    // Header parameters (skip Accept, Content-Type, Authorization per OpenAPI 3.1 spec).
    for h in headers
        .iter()
        .filter(|h| h.enabled && !h.key.trim().is_empty())
    {
        let k = h.key.trim();
        if k.eq_ignore_ascii_case("accept")
            || k.eq_ignore_ascii_case("content-type")
            || k.eq_ignore_ascii_case("authorization")
        {
            continue;
        }
        let mut param = json!({
            "name": k,
            "in": "header",
            "schema": { "type": "string" },
        });
        if !h.value.is_empty() {
            param["example"] = json!(h.value);
        }
        if !h.description.is_empty() {
            param["description"] = json!(h.description);
        }
        out.push(param);
    }

    out
}

fn build_responses(examples: &[ResponseExample]) -> Value {
    if examples.is_empty() {
        return json!({
            "200": {
                "description": "Successful response"
            }
        });
    }
    let mut by_status: BTreeMap<String, Vec<&ResponseExample>> = BTreeMap::new();
    for ex in examples {
        let code = if ex.status == 0 { 200 } else { ex.status };
        by_status.entry(code.to_string()).or_default().push(ex);
    }
    let mut responses = Map::new();
    for (status_key, group) in by_status {
        let desc = group
            .iter()
            .find(|ex| !ex.status_text.trim().is_empty())
            .map(|ex| ex.status_text.clone())
            .unwrap_or_else(|| format!("HTTP {status_key} response"));

        let mut resp_headers = Map::new();
        let mut by_mime: BTreeMap<String, Vec<&ResponseExample>> = BTreeMap::new();
        for ex in &group {
            let mut mime: Option<String> = None;
            for (hk, hv) in &ex.headers {
                if hk.trim().eq_ignore_ascii_case("content-type") {
                    if let Some(essence) = hv.split(';').next().map(str::trim)
                        && !essence.is_empty()
                    {
                        mime = Some(essence.to_string());
                    }
                } else if !hk.trim().is_empty() && !resp_headers.contains_key(hk.trim()) {
                    let mut h_obj = json!({ "schema": { "type": "string" } });
                    if !hv.is_empty() {
                        h_obj["example"] = json!(hv);
                    }
                    resp_headers.insert(hk.trim().to_string(), h_obj);
                }
            }
            let resolved_mime = mime.unwrap_or_else(|| {
                if !ex.body.trim().is_empty() && serde_json::from_str::<Value>(&ex.body).is_ok() {
                    "application/json".to_string()
                } else {
                    "text/plain".to_string()
                }
            });
            by_mime.entry(resolved_mime).or_default().push(ex);
        }

        let mut content = Map::new();
        for (mime, mime_examples) in by_mime {
            let is_json_mime = {
                let low = mime.to_ascii_lowercase();
                low == "application/json" || low.ends_with("+json") || low == "text/json"
            };
            let mut used_keys: HashSet<String> = HashSet::new();
            let mut examples_map = Map::new();
            let mut inferred_schema: Option<Value> = None;

            for ex in mime_examples {
                let key = unique_example_key(&ex.name, &status_key, &mut used_keys);
                let value = if is_json_mime {
                    match serde_json::from_str::<Value>(&ex.body) {
                        Ok(parsed) => {
                            if inferred_schema.is_none() {
                                inferred_schema = Some(infer_json_schema(&parsed));
                            }
                            parsed
                        }
                        Err(_) => json!(ex.body),
                    }
                } else {
                    json!(ex.body)
                };
                let mut ex_obj = Map::new();
                if !ex.name.trim().is_empty() {
                    ex_obj.insert("summary".into(), json!(ex.name));
                }
                ex_obj.insert("value".into(), value);
                examples_map.insert(key, Value::Object(ex_obj));
            }

            let mut media = Map::new();
            media.insert(
                "schema".into(),
                inferred_schema.unwrap_or_else(|| json!({ "type": "string" })),
            );
            media.insert("examples".into(), Value::Object(examples_map));
            content.insert(mime, Value::Object(media));
        }

        let mut resp_obj = Map::new();
        resp_obj.insert("description".into(), json!(desc));
        if !resp_headers.is_empty() {
            resp_obj.insert("headers".into(), Value::Object(resp_headers));
        }
        resp_obj.insert("content".into(), Value::Object(content));
        responses.insert(status_key, Value::Object(resp_obj));
    }
    Value::Object(responses)
}

fn unique_example_key(name: &str, status_key: &str, used: &mut HashSet<String>) -> String {
    let base: String = name
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    let base = base.trim_matches('_').to_string();
    let base = if base.is_empty() {
        format!("example_{status_key}")
    } else {
        base
    };
    if used.insert(base.clone()) {
        return base;
    }
    let mut n = 2usize;
    loop {
        let candidate = format!("{base}_{n}");
        if used.insert(candidate.clone()) {
            return candidate;
        }
        n += 1;
    }
}

fn build_request_body(body: &BodyKind, headers: &[KeyValue]) -> Option<Value> {
    let ct_header = headers
        .iter()
        .find(|h| h.enabled && h.key.trim().eq_ignore_ascii_case("content-type"))
        .and_then(|h| h.value.split(';').next())
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let (media_type, media_obj) = match body {
        BodyKind::None => return None,
        BodyKind::Raw {
            format: RawFormat::Json,
            text,
        } => {
            let mt = ct_header
                .filter(|ct| ct.to_ascii_lowercase().contains("json"))
                .unwrap_or("application/json");
            let obj = match serde_json::from_str::<Value>(text) {
                Ok(parsed) => {
                    let schema = infer_json_schema(&parsed);
                    json!({
                        "schema": schema,
                        "example": parsed,
                    })
                }
                Err(_) => {
                    let mut m = json!({ "schema": { "type": "object" } });
                    if !text.trim().is_empty() {
                        m["example"] = json!(text);
                    }
                    m
                }
            };
            (mt.to_string(), obj)
        }
        BodyKind::Raw {
            format: RawFormat::Xml,
            text,
        } => {
            let mt = ct_header
                .filter(|ct| {
                    let low = ct.to_ascii_lowercase();
                    low.contains("xml") || low.contains("html")
                })
                .unwrap_or("application/xml");
            let mut obj = json!({ "schema": { "type": "string" } });
            if !text.is_empty() {
                obj["example"] = json!(text);
            }
            (mt.to_string(), obj)
        }
        BodyKind::Raw {
            format: RawFormat::Text,
            text,
        } => {
            let mt = ct_header.unwrap_or("text/plain");
            let mut obj = json!({ "schema": { "type": "string" } });
            if !text.is_empty() {
                obj["example"] = json!(text);
            }
            (mt.to_string(), obj)
        }
        BodyKind::FormUrlEncoded { fields } => {
            let mut props = Map::new();
            for f in fields
                .iter()
                .filter(|f| f.enabled && !f.key.trim().is_empty())
            {
                let mut prop = json!({ "type": "string" });
                if !f.value.is_empty() {
                    prop["example"] = json!(f.value);
                }
                if !f.description.is_empty() {
                    prop["description"] = json!(f.description);
                }
                props.insert(f.key.clone(), prop);
            }
            (
                "application/x-www-form-urlencoded".to_string(),
                json!({
                    "schema": {
                        "type": "object",
                        "properties": Value::Object(props),
                    }
                }),
            )
        }
        BodyKind::FormData { fields } => {
            let mut props = Map::new();
            for f in fields
                .iter()
                .filter(|f| f.enabled && !f.key.trim().is_empty())
            {
                let mut prop = match &f.value {
                    FormValue::Text { value } => {
                        let mut p = json!({ "type": "string" });
                        if !value.is_empty() {
                            p["example"] = json!(value);
                        }
                        p
                    }
                    FormValue::File { content_type, .. } => {
                        let mut p = json!({
                            "type": "string",
                            "format": "binary",
                        });
                        if let Some(ct) = content_type {
                            p["contentMediaType"] = json!(ct);
                        }
                        p
                    }
                };
                if !f.description.is_empty() {
                    prop["description"] = json!(f.description);
                }
                props.insert(f.key.clone(), prop);
            }
            (
                "multipart/form-data".to_string(),
                json!({
                    "schema": {
                        "type": "object",
                        "properties": Value::Object(props),
                    }
                }),
            )
        }
        BodyKind::Binary { content_type, .. } => {
            let mt = content_type
                .as_deref()
                .or(ct_header)
                .unwrap_or("application/octet-stream");
            (
                mt.to_string(),
                json!({
                    "schema": {
                        "type": "string",
                        "format": "binary",
                    }
                }),
            )
        }
        BodyKind::GraphQl {
            query,
            variables,
            operation_name,
        } => {
            let mut example = json!({ "query": query });
            if !variables.trim().is_empty() {
                if let Ok(parsed_vars) = serde_json::from_str::<Value>(variables) {
                    example["variables"] = parsed_vars;
                } else {
                    example["variables"] = json!(variables);
                }
            }
            if !operation_name.trim().is_empty() {
                example["operationName"] = json!(operation_name);
            }
            let schema = infer_json_schema(&example);
            (
                "application/json".to_string(),
                json!({
                    "schema": schema,
                    "example": example,
                }),
            )
        }
    };

    let mut content = Map::new();
    content.insert(media_type, media_obj);
    Some(json!({
        "required": true,
        "content": Value::Object(content),
    }))
}

fn infer_json_schema(val: &Value) -> Value {
    match val {
        Value::Null => json!({ "type": "null" }),
        Value::Bool(_) => json!({ "type": "boolean" }),
        Value::Number(n) => {
            if n.is_i64() || n.is_u64() {
                json!({ "type": "integer" })
            } else {
                json!({ "type": "number" })
            }
        }
        Value::String(_) => json!({ "type": "string" }),
        Value::Array(arr) => {
            let items = arr
                .first()
                .map(infer_json_schema)
                .unwrap_or_else(|| json!({}));
            json!({
                "type": "array",
                "items": items,
            })
        }
        Value::Object(map) => {
            let mut props = Map::new();
            for (k, v) in map {
                props.insert(k.clone(), infer_json_schema(v));
            }
            json!({
                "type": "object",
                "properties": Value::Object(props),
            })
        }
    }
}

fn register_security(
    auth: &AuthConfig,
    schemes: &mut BTreeMap<String, Value>,
) -> Option<(String, Vec<String>)> {
    let (base_name, scheme_def, scopes) = match auth {
        AuthConfig::Inherit | AuthConfig::None | AuthConfig::AwsSigV4 { .. } => return None,
        AuthConfig::Bearer { .. } | AuthConfig::JwtBearer { .. } => (
            "bearerAuth".to_string(),
            json!({ "type": "http", "scheme": "bearer" }),
            Vec::new(),
        ),
        AuthConfig::Basic { .. } => (
            "basicAuth".to_string(),
            json!({ "type": "http", "scheme": "basic" }),
            Vec::new(),
        ),
        AuthConfig::Digest { .. } => (
            "digestAuth".to_string(),
            json!({ "type": "http", "scheme": "digest" }),
            Vec::new(),
        ),
        AuthConfig::ApiKey { key, location, .. } => {
            let param_name = if key.trim().is_empty() {
                "X-API-Key"
            } else {
                key.trim()
            };
            let in_str = match location {
                ApiKeyLocation::Header => "header",
                ApiKeyLocation::Query => "query",
                ApiKeyLocation::Cookie => "cookie",
            };
            (
                "apiKeyAuth".to_string(),
                json!({
                    "type": "apiKey",
                    "name": param_name,
                    "in": in_str,
                }),
                Vec::new(),
            )
        }
        AuthConfig::OAuth2 {
            grant,
            token_url,
            auth_url,
            scope,
            ..
        } => {
            let scope_list: Vec<String> = scope
                .split_whitespace()
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect();
            let mut scopes_map = Map::new();
            for s in &scope_list {
                scopes_map.insert(s.clone(), json!(""));
            }
            let flow = match grant {
                OAuth2Grant::ClientCredentials | OAuth2Grant::DeviceCode => json!({
                    "clientCredentials": {
                        "tokenUrl": token_url,
                        "scopes": Value::Object(scopes_map),
                    }
                }),
                OAuth2Grant::Password => json!({
                    "password": {
                        "tokenUrl": token_url,
                        "scopes": Value::Object(scopes_map),
                    }
                }),
                OAuth2Grant::AuthorizationCode => json!({
                    "authorizationCode": {
                        "authorizationUrl": auth_url,
                        "tokenUrl": token_url,
                        "scopes": Value::Object(scopes_map),
                    }
                }),
            };
            (
                "oauth2Auth".to_string(),
                json!({
                    "type": "oauth2",
                    "flows": flow,
                }),
                scope_list,
            )
        }
    };

    // Reuse an identical existing scheme, or disambiguate if another auth config uses the same base name.
    if let Some((existing_name, _)) = schemes.iter().find(|(_, v)| *v == &scheme_def) {
        return Some((existing_name.clone(), scopes));
    }
    let name = if !schemes.contains_key(&base_name) {
        base_name
    } else {
        let mut suffix = 2usize;
        loop {
            let candidate = format!("{base_name}{suffix}");
            if !schemes.contains_key(&candidate) {
                break candidate;
            }
            suffix += 1;
        }
    };
    schemes.insert(name.clone(), scheme_def);
    Some((name, scopes))
}

fn unique_operation_id(name: &str, method: &str, path: &str, used: &mut HashSet<String>) -> String {
    let base: String = name
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    let base = base.trim_matches('_').to_string();
    let base = if base.is_empty() {
        let path_part: String = path
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
            .collect();
        format!("{method}_{}", path_part.trim_matches('_'))
    } else {
        base
    };
    if used.insert(base.clone()) {
        return base;
    }
    let mut n = 2usize;
    loop {
        let candidate = format!("{base}_{n}");
        if used.insert(candidate.clone()) {
            return candidate;
        }
        n += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::folders::Folder;
    use crate::import::bundle::ImportFormat;
    use crate::import::import_collection;
    use crate::model::{FormField, Method, RequestDraft};

    #[test]
    fn exports_openapi_31_json_and_yaml_with_servers_tags_params_bodies_and_security() {
        let mut root = Folder::new("Orders API", None);
        root.config.base_url = "https://api.orders.test/v1".into();
        root.config.auth = AuthConfig::Bearer {
            token: "{{token}}".into(),
        };

        let users = Folder::new("Users", Some(root.id));
        let mut admin = Folder::new("Admin", Some(users.id));
        admin.config.auth = AuthConfig::Basic {
            username: "u".into(),
            password: "p".into(),
        };

        let tree = Collections {
            folders: vec![root.clone(), users.clone(), admin.clone()],
        };

        let mut get_user = SavedRequest::new(
            "Get User",
            RequestDraft {
                method: Method::Get,
                url: "/users/{userId}".into(),
                path_params: vec![KeyValue::new("userId", "42")],
                params: vec![KeyValue::new("verbose", "true")],
                headers: vec![
                    KeyValue::new("X-Request-Id", "req-1"),
                    KeyValue::new("Authorization", "Bearer ignore-me"),
                    KeyValue::new("Accept", "application/json"),
                ],
                auth: AuthConfig::Inherit,
                ..Default::default()
            },
        );
        get_user.folder = Some(users.id);

        let mut create_user = SavedRequest::new(
            "Create User",
            RequestDraft {
                method: Method::Post,
                url: "/users".into(),
                body: BodyKind::Raw {
                    format: RawFormat::Json,
                    text: r#"{"name":"Alice","age":30,"roles":["admin"]}"#.into(),
                },
                auth: AuthConfig::ApiKey {
                    key: "X-API-Key".into(),
                    value: "secret".into(),
                    location: ApiKeyLocation::Header,
                },
                ..Default::default()
            },
        );
        create_user.folder = Some(users.id);

        let mut upload_avatar = SavedRequest::new(
            "Upload Avatar",
            RequestDraft {
                method: Method::Put,
                url: "/users/{userId}/avatar".into(),
                body: BodyKind::FormData {
                    fields: vec![
                        FormField::text("caption", "me"),
                        FormField {
                            key: "file".into(),
                            enabled: true,
                            description: String::new(),
                            value: FormValue::File {
                                path: "/tmp/a.png".into(),
                                content_type: Some("image/png".into()),
                            },
                        },
                    ],
                },
                auth: AuthConfig::Inherit,
                ..Default::default()
            },
        );
        upload_avatar.folder = Some(admin.id);

        let mut token_req = SavedRequest::new(
            "Token Form",
            RequestDraft {
                method: Method::Post,
                url: "/oauth/token".into(),
                body: BodyKind::FormUrlEncoded {
                    fields: vec![KeyValue::new("grant_type", "client_credentials")],
                },
                auth: AuthConfig::OAuth2 {
                    grant: OAuth2Grant::ClientCredentials,
                    token_url: "https://auth.orders.test/token".into(),
                    auth_url: String::new(),
                    client_id: "cid".into(),
                    client_secret: "sec".into(),
                    scope: "orders:read orders:write".into(),
                    redirect_port: 0,
                    username: String::new(),
                    password: String::new(),
                    device_auth_url: String::new(),
                    audience: String::new(),
                    client_auth_in_body: false,
                    use_id_token: false,
                },
                ..Default::default()
            },
        );
        token_req.folder = Some(root.id);

        let mut xml_req = SavedRequest::new(
            "XML Webhook",
            RequestDraft {
                method: Method::Post,
                url: "/webhooks/xml".into(),
                body: BodyKind::Raw {
                    format: RawFormat::Xml,
                    text: "<event/>".into(),
                },
                auth: AuthConfig::None,
                ..Default::default()
            },
        );
        xml_req.folder = Some(root.id);

        let requests = vec![get_user, create_user, upload_avatar, token_req, xml_req];

        let json_str = export_openapi_json(&tree, root.id, &requests).unwrap();
        let doc: Value = serde_json::from_str(&json_str).unwrap();

        assert_eq!(doc["openapi"], "3.1.0");
        assert_eq!(doc["info"]["title"], "Orders API");
        assert_eq!(doc["servers"][0]["url"], "https://api.orders.test/v1");

        // Tags from subfolders
        let tag_names: Vec<&str> = doc["tags"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        assert_eq!(tag_names, ["Users", "Users / Admin"]);

        // GET /users/{userId}
        let get_op = &doc["paths"]["/users/{userId}"]["get"];
        assert_eq!(get_op["summary"], "Get User");
        assert_eq!(get_op["tags"], json!(["Users"]));
        let params = get_op["parameters"].as_array().unwrap();
        // Should contain path userId, query verbose, header X-Request-Id (NOT Authorization/Accept)
        assert_eq!(params.len(), 3);
        assert_eq!(params[0]["in"], "path");
        assert_eq!(params[0]["name"], "userId");
        assert_eq!(params[0]["required"], true);
        assert_eq!(params[1]["in"], "query");
        assert_eq!(params[1]["name"], "verbose");
        assert_eq!(params[2]["in"], "header");
        assert_eq!(params[2]["name"], "X-Request-Id");
        assert_eq!(get_op["security"], json!([{ "bearerAuth": [] }]));

        // POST /users with parsed JSON example & inferred schema
        let post_op = &doc["paths"]["/users"]["post"];
        let json_media = &post_op["requestBody"]["content"]["application/json"];
        assert_eq!(json_media["example"]["name"], "Alice");
        assert_eq!(json_media["example"]["age"], 30);
        assert_eq!(json_media["schema"]["properties"]["age"]["type"], "integer");
        assert_eq!(
            json_media["schema"]["properties"]["roles"]["items"]["type"],
            "string"
        );
        assert_eq!(post_op["security"], json!([{ "apiKeyAuth": [] }]));

        // PUT /users/{userId}/avatar multipart + inherited basic auth from Admin folder
        let put_op = &doc["paths"]["/users/{userId}/avatar"]["put"];
        assert_eq!(put_op["tags"], json!(["Users / Admin"]));
        assert_eq!(
            put_op["requestBody"]["content"]["multipart/form-data"]["schema"]["properties"]["file"]
                ["format"],
            "binary"
        );
        assert_eq!(put_op["security"], json!([{ "basicAuth": [] }]));

        // Security schemes
        let schemes = &doc["components"]["securitySchemes"];
        assert_eq!(schemes["bearerAuth"]["scheme"], "bearer");
        assert_eq!(schemes["basicAuth"]["scheme"], "basic");
        assert_eq!(schemes["apiKeyAuth"]["type"], "apiKey");
        assert_eq!(schemes["apiKeyAuth"]["name"], "X-API-Key");
        assert_eq!(schemes["oauth2Auth"]["type"], "oauth2");
        assert_eq!(
            schemes["oauth2Auth"]["flows"]["clientCredentials"]["tokenUrl"],
            "https://auth.orders.test/token"
        );

        // XML body & no security
        let xml_op = &doc["paths"]["/webhooks/xml"]["post"];
        assert_eq!(
            xml_op["requestBody"]["content"]["application/xml"]["example"],
            "<event/>"
        );
        assert!(xml_op.get("security").is_none());

        // YAML export parses cleanly and round-trips through GetCat's OpenAPI 3 importer!
        let yaml_str = export_openapi_yaml(&tree, root.id, &requests).unwrap();
        let (fmt, imported) = import_collection(&yaml_str, None).unwrap();
        assert_eq!(fmt, ImportFormat::OpenApi3);
        assert_eq!(imported.folders[0].name, "Orders API");
        assert_eq!(imported.requests.len(), 5);

        // Non-existent root returns None.
        assert!(export_openapi_json(&tree, Ulid::generate(), &requests).is_none());
    }

    #[test]
    fn infers_servers_from_common_origin_when_root_base_url_is_empty() {
        let root = Folder::new("Common Origin API", None);
        let tree = Collections {
            folders: vec![root.clone()],
        };
        let mut req = SavedRequest::new(
            "List Items",
            RequestDraft {
                method: Method::Get,
                url: "https://shop.example.com:8443/v2/items?limit=10".into(),
                ..Default::default()
            },
        );
        req.folder = Some(root.id);

        let json_str = export_openapi_json(&tree, root.id, &[req]).unwrap();
        let doc: Value = serde_json::from_str(&json_str).unwrap();
        assert_eq!(doc["servers"][0]["url"], "https://shop.example.com:8443");
        assert!(doc["paths"]["/v2/items"]["get"].is_object());
        assert_eq!(
            doc["paths"]["/v2/items"]["get"]["parameters"][0]["name"],
            "limit"
        );
    }

    #[test]
    fn openapi_description_and_response_examples_round_trip() {
        let mut root = Folder::new("Billing API", None);
        root.config.base_url = "https://billing.example.com/v1".into();
        root.config.description = "Billing and invoice endpoints.".into();

        let mut invoices = Folder::new("Invoices", Some(root.id));
        invoices.config.description = "Manage customer invoices.".into();

        let mut get_invoice = SavedRequest::new(
            "Get Invoice",
            RequestDraft {
                method: Method::Get,
                url: "/invoices/{invoiceId}".into(),
                path_params: vec![KeyValue::new("invoiceId", "inv_123")],
                description: "Returns full invoice details including line items.".into(),
                ..Default::default()
            },
        );
        get_invoice.folder = Some(invoices.id);
        get_invoice.examples = vec![
            ResponseExample {
                id: Ulid::generate(),
                name: "Paid Invoice".into(),
                status: 200,
                status_text: "OK".into(),
                headers: vec![
                    ("Content-Type".into(), "application/json".into()),
                    ("X-RateLimit-Remaining".into(), "99".into()),
                ],
                body: r#"{"id":"inv_123","paid":true}"#.into(),
                created_at: 0,
            },
            ResponseExample {
                id: Ulid::generate(),
                name: "Invoice Missing".into(),
                status: 404,
                status_text: "Not Found".into(),
                headers: vec![("Content-Type".into(), "application/json".into())],
                body: r#"{"error":"invoice_not_found"}"#.into(),
                created_at: 0,
            },
        ];

        let tree = Collections {
            folders: vec![root.clone(), invoices.clone()],
        };

        let json_str = export_openapi_json(&tree, root.id, &[get_invoice]).unwrap();
        let doc: Value = serde_json::from_str(&json_str).unwrap();
        assert_eq!(doc["info"]["description"], "Billing and invoice endpoints.");
        assert_eq!(doc["tags"][0]["description"], "Manage customer invoices.");
        let op = &doc["paths"]["/invoices/{invoiceId}"]["get"];
        assert_eq!(op["summary"], "Get Invoice");
        assert_eq!(
            op["description"],
            "Returns full invoice details including line items."
        );
        let ok_ex =
            &op["responses"]["200"]["content"]["application/json"]["examples"]["Paid_Invoice"];
        assert_eq!(ok_ex["summary"], "Paid Invoice");
        assert_eq!(ok_ex["value"], json!({"id": "inv_123", "paid": true}));
        assert_eq!(
            op["responses"]["404"]["content"]["application/json"]["examples"]["Invoice_Missing"]["value"],
            json!({"error": "invoice_not_found"})
        );

        // Round-trip through YAML export -> OpenAPI importer
        let yaml_str = export_openapi_yaml(&tree, root.id, &[]).unwrap();
        assert!(yaml_str.contains("Billing and invoice endpoints."));

        let (fmt, imported) = import_collection(&json_str, None).unwrap();
        assert_eq!(fmt, ImportFormat::OpenApi3);
        assert_eq!(
            imported.folders[0].config.description,
            "Billing and invoice endpoints."
        );
        assert_eq!(
            imported.folders[1].config.description,
            "Manage customer invoices."
        );
        let back = &imported.requests[0];
        assert_eq!(back.name, "Get Invoice");
        assert_eq!(
            back.draft.description,
            "Returns full invoice details including line items."
        );
        assert_eq!(back.examples.len(), 2);
        let ex_200 = back.examples.iter().find(|e| e.status == 200).unwrap();
        assert_eq!(ex_200.name, "Paid Invoice");
        assert_eq!(ex_200.status_text, "OK");
        let parsed_200: Value = serde_json::from_str(&ex_200.body).unwrap();
        assert_eq!(parsed_200, json!({"id": "inv_123", "paid": true}));
        assert!(
            ex_200
                .headers
                .iter()
                .any(|(k, v)| k == "X-RateLimit-Remaining" && v == "99")
        );
        let ex_404 = back.examples.iter().find(|e| e.status == 404).unwrap();
        assert_eq!(ex_404.name, "Invoice Missing");
        assert_eq!(ex_404.status_text, "Not Found");
        let parsed_404: Value = serde_json::from_str(&ex_404.body).unwrap();
        assert_eq!(parsed_404, json!({"error": "invoice_not_found"}));
    }
}
