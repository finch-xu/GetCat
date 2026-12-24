//! Postman Collection v2.1（兼容 v2.0）导入。
//!
//! 集合 → 根文件夹，item-group → 子文件夹，item → 已保存请求。集合 / 文件夹上的
//! `auth` 进文件夹继承配置，`variable` 进文件夹变量，`event` 中的 `prerequest` / `test`
//! 脚本导入到对应的 `pre_script` / `post_script`。

use serde_json::Value;

use super::bundle::{ImportBundle, ImportError, ImportWarning, WarningKind};
use crate::folders::Folder;
use crate::model::{
    ApiKeyLocation, AuthConfig, BodyKind, FormField, FormValue, KeyValue, Method, OAuth2Grant,
    RawFormat, RequestDraft, ResponseExample, SavedRequest, ScriptSlot, Source, SourceKind, Ulid,
    Variable,
};

/// 把已识别为 Postman 集合的 JSON 值转成导入结果。
pub fn import(value: &Value, spec_path: Option<&str>) -> Result<ImportBundle, ImportError> {
    let info = value
        .get("info")
        .and_then(Value::as_object)
        .ok_or_else(|| ImportError::Invalid("missing info".into()))?;
    let name = info
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Postman Collection");
    let mut cx = Cx {
        bundle: ImportBundle::default(),
        spec: spec_path.unwrap_or_default().to_string(),
    };
    let mut root = Folder::new(name, None);
    if let Some(info_val) = value.get("info") {
        root.config.description = description(info_val);
    }
    let root_id = root.id;
    cx.bundle.folders.push(root);
    cx.group(value, root_id, name);
    Ok(cx.bundle)
}

struct Cx {
    bundle: ImportBundle,
    spec: String,
}

impl Cx {
    fn warn(&mut self, location: &str, kind: WarningKind) {
        self.bundle.warnings.push(ImportWarning {
            location: location.to_string(),
            kind,
        });
    }

    fn folder_mut(&mut self, id: Ulid) -> &mut Folder {
        self.bundle
            .folders
            .iter_mut()
            .find(|f| f.id == id)
            .expect("folder was just created")
    }

    /// 集合本身或一个 item-group：配置写到 `folder`，再递归子项。
    fn group(&mut self, node: &Value, folder: Ulid, location: &str) {
        if let Some(auth) = node.get("auth") {
            let auth = self.auth(auth, location);
            self.folder_mut(folder).config.auth = auth;
        }
        let vars = variables(node.get("variable"));
        if !vars.is_empty() {
            self.bundle.folder_vars.insert(folder, vars);
        }
        let (pre_script, post_script) = extract_scripts(node.get("event"));
        if !pre_script.is_empty() {
            self.folder_mut(folder).config.pre_script = pre_script;
        }
        if !post_script.is_empty() {
            self.folder_mut(folder).config.post_script = post_script;
        }
        let Some(items) = node.get("item").and_then(Value::as_array) else {
            return;
        };
        for (order, item) in items.iter().enumerate() {
            let name = str_field(item, "name");
            if item.get("item").is_some_and(Value::is_array) {
                let name = if name.trim().is_empty() {
                    "Folder".to_string()
                } else {
                    name.trim().to_string()
                };
                let mut child = Folder::new(name.clone(), Some(folder));
                child.order = order as i64;
                child.config.description = description(item);
                let id = child.id;
                self.bundle.folders.push(child);
                self.group(item, id, &format!("{location} / {name}"));
            } else {
                self.request(item, folder, location);
            }
        }
    }

    fn request(&mut self, item: &Value, folder: Ulid, parent: &str) {
        let req = item.get("request").cloned().unwrap_or(Value::Null);
        // v2 允许 request 直接写成 URL 字符串
        let req = match req {
            Value::String(url) => serde_json::json!({ "method": "GET", "url": url }),
            other => other,
        };
        let mut draft = RequestDraft::default();
        let method = str_field(&req, "method");
        let method_name = if method.is_empty() { "GET" } else { &method };
        let (url, params, path_params) = url_parts(req.get("url"));
        let name = match str_field(item, "name").trim() {
            "" => format!("{method_name} {url}"),
            n => n.to_string(),
        };
        let location = format!("{parent} / {name}");
        draft.method = Method::parse(method_name).unwrap_or_else(|| {
            self.warn(
                &location,
                WarningKind::Unsupported(format!("method {method_name}")),
            );
            Method::Get
        });
        draft.url = url;
        draft.params = params;
        draft.path_params = path_params;
        draft.headers = rows(req.get("header"));
        draft.body = self.body(req.get("body"), &draft.headers, &location);
        draft.auth = match req.get("auth") {
            Some(auth) => self.auth(auth, &location),
            None => AuthConfig::Inherit,
        };
        let (pre_script, post_script) = extract_scripts(item.get("event"));
        draft.pre_script = pre_script;
        draft.post_script = post_script;
        let req_desc = description(&req);
        draft.description = if !req_desc.is_empty() {
            req_desc
        } else {
            description(item)
        };
        let mut saved = SavedRequest::new(name, draft);
        saved.folder = Some(folder);
        saved.examples = response_examples(item.get("response"));
        saved.source = Some(Source {
            kind: SourceKind::Postman,
            spec: self.spec.clone(),
            operation_id: item.get("id").and_then(Value::as_str).map(str::to_string),
            server: None,
        });
        self.bundle.requests.push(saved);
    }

    fn body(&mut self, body: Option<&Value>, headers: &[KeyValue], location: &str) -> BodyKind {
        let Some(body) = body.filter(|b| b.is_object()) else {
            return BodyKind::None;
        };
        if body.get("disabled").and_then(Value::as_bool) == Some(true) {
            return BodyKind::None;
        }
        match str_field(body, "mode").as_str() {
            "" => BodyKind::None,
            "raw" => {
                let text = str_field(body, "raw");
                let language = body
                    .pointer("/options/raw/language")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                BodyKind::Raw {
                    format: raw_format(language, headers),
                    text,
                }
            }
            "urlencoded" => BodyKind::FormUrlEncoded {
                fields: rows(body.get("urlencoded")),
            },
            "formdata" => {
                let mut fields = Vec::new();
                for row in body
                    .get("formdata")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                {
                    let key = str_field(row, "key");
                    let enabled = row.get("disabled").and_then(Value::as_bool) != Some(true);
                    let description = description(row);
                    let value = if str_field(row, "type") == "file" {
                        let paths: Vec<String> = match row.get("src") {
                            Some(Value::String(s)) => vec![s.clone()],
                            Some(Value::Array(a)) => a
                                .iter()
                                .filter_map(|v| v.as_str().map(str::to_string))
                                .collect(),
                            _ => Vec::new(),
                        };
                        if paths.len() > 1 {
                            self.warn(
                                location,
                                WarningKind::Unsupported(format!("multiple files in field {key}")),
                            );
                        }
                        FormValue::File {
                            path: paths.into_iter().next().unwrap_or_default().into(),
                            content_type: row
                                .get("contentType")
                                .and_then(Value::as_str)
                                .filter(|s| !s.is_empty())
                                .map(str::to_string),
                        }
                    } else {
                        FormValue::Text {
                            value: str_field(row, "value"),
                        }
                    };
                    fields.push(FormField {
                        key,
                        enabled,
                        description,
                        value,
                    });
                }
                BodyKind::FormData { fields }
            }
            "file" => BodyKind::Binary {
                path: body
                    .pointer("/file/src")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .into(),
                content_type: None,
            },
            "graphql" => {
                let gql = body.get("graphql").cloned().unwrap_or(Value::Null);
                // Postman 存的是 JSON 文本；个别导出器直接给对象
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
            other => {
                self.warn(location, WarningKind::UnsupportedBody(other.to_string()));
                BodyKind::None
            }
        }
    }

    fn auth(&mut self, auth: &Value, location: &str) -> AuthConfig {
        let kind = str_field(auth, "type");
        let p = |key: &str| auth_param(auth, &kind, key);
        match kind.as_str() {
            "" | "inherit" => AuthConfig::Inherit,
            "noauth" => AuthConfig::None,
            "bearer" => AuthConfig::Bearer { token: p("token") },
            "basic" => AuthConfig::Basic {
                username: p("username"),
                password: p("password"),
            },
            "digest" => AuthConfig::Digest {
                username: p("username"),
                password: p("password"),
            },
            "apikey" => AuthConfig::ApiKey {
                key: p("key"),
                value: p("value"),
                location: if p("in") == "query" {
                    ApiKeyLocation::Query
                } else {
                    ApiKeyLocation::Header
                },
            },
            "awsv4" => AuthConfig::AwsSigV4 {
                access_key: p("accessKey"),
                secret_key: p("secretKey"),
                session_token: p("sessionToken"),
                region: p("region"),
                service: p("service"),
            },
            "oauth2" => {
                let grant = match p("grant_type").as_str() {
                    "client_credentials" => OAuth2Grant::ClientCredentials,
                    // Postman 的默认就是授权码；GetCat 的授权码固定带 PKCE
                    "" | "authorization_code" | "authorization_code_with_pkce" => {
                        OAuth2Grant::AuthorizationCode
                    }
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
                    token_url: p("accessTokenUrl"),
                    auth_url: p("authUrl"),
                    client_id: p("clientId"),
                    client_secret: p("clientSecret"),
                    scope: p("scope"),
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

/// Extracts `prerequest` and `test` JavaScript scripts from Postman `event` arrays.
fn extract_scripts(events: Option<&Value>) -> (ScriptSlot, ScriptSlot) {
    let Some(events) = events.and_then(Value::as_array) else {
        return (ScriptSlot::default(), ScriptSlot::default());
    };
    let mut pre_parts: Vec<String> = Vec::new();
    let mut pre_enabled = false;
    let mut post_parts: Vec<String> = Vec::new();
    let mut post_enabled = false;

    for e in events {
        let listen = str_field(e, "listen");
        let exec = e.get("script").and_then(|s| s.get("exec"));
        let code = match exec {
            Some(Value::String(s)) => s.clone(),
            Some(Value::Array(lines)) => lines
                .iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join("\n"),
            _ => continue,
        };
        if code.trim().is_empty() {
            continue;
        }
        let disabled = e.get("disabled").and_then(Value::as_bool) == Some(true);
        match listen.as_str() {
            "prerequest" => {
                pre_parts.push(code);
                if !disabled {
                    pre_enabled = true;
                }
            }
            "test" => {
                post_parts.push(code);
                if !disabled {
                    post_enabled = true;
                }
            }
            _ => {}
        }
    }

    let pre = if pre_parts.is_empty() {
        ScriptSlot::default()
    } else {
        ScriptSlot {
            enabled: pre_enabled,
            code: pre_parts.join("\n"),
        }
    };
    let post = if post_parts.is_empty() {
        ScriptSlot::default()
    } else {
        ScriptSlot {
            enabled: post_enabled,
            code: post_parts.join("\n"),
        }
    };
    (pre, post)
}

/// 鉴权参数：v2.1 是 `[{key, value, type}]` 数组，v2.0 是 `{key: value}` 对象。
fn auth_param(auth: &Value, kind: &str, key: &str) -> String {
    match auth.get(kind) {
        Some(Value::Array(rows)) => rows
            .iter()
            .find(|r| r.get("key").and_then(Value::as_str) == Some(key))
            .and_then(|r| r.get("value"))
            .map(scalar)
            .unwrap_or_default(),
        Some(Value::Object(map)) => map.get(key).map(scalar).unwrap_or_default(),
        _ => String::new(),
    }
}

/// 字符串原样，数字 / 布尔转文本，其它当空。
fn scalar(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        _ => String::new(),
    }
}

fn str_field(v: &Value, key: &str) -> String {
    v.get(key).map(scalar).unwrap_or_default()
}

fn description(row: &Value) -> String {
    match row.get("description") {
        Some(Value::String(s)) => s.clone(),
        // 也可以是 {content, type}
        Some(Value::Object(o)) => o
            .get("content")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        _ => String::new(),
    }
}

/// Extracts saved response examples from Postman v2.1 item `response` arrays.
fn response_examples(v: Option<&Value>) -> Vec<ResponseExample> {
    let Some(arr) = v.and_then(Value::as_array) else {
        return Vec::new();
    };
    arr.iter()
        .filter(|r| r.is_object())
        .map(|r| {
            let status = r
                .get("code")
                .and_then(|c| {
                    c.as_u64()
                        .and_then(|n| u16::try_from(n).ok())
                        .or_else(|| c.as_str().and_then(|s| s.trim().parse::<u16>().ok()))
                })
                .unwrap_or(0);
            let status_text = str_field(r, "status");
            let raw_name = str_field(r, "name");
            let name = if !raw_name.trim().is_empty() {
                raw_name
            } else if status > 0 && !status_text.is_empty() {
                format!("{status} {status_text}")
            } else if status > 0 {
                status.to_string()
            } else {
                "Example".to_string()
            };
            let headers = r
                .get("header")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|h| {
                    let k = str_field(h, "key");
                    (!k.is_empty()).then(|| (k, str_field(h, "value")))
                })
                .collect();
            let body = match r.get("body") {
                Some(Value::String(s)) => s.clone(),
                Some(Value::Null) | None => String::new(),
                Some(other) => serde_json::to_string_pretty(other).unwrap_or_default(),
            };
            ResponseExample {
                id: Ulid::generate(),
                name,
                status,
                status_text,
                headers,
                body,
                created_at: 0,
            }
        })
        .collect()
}

/// header / query / urlencoded 这类 `[{key, value, disabled, description}]` 行。
fn rows(v: Option<&Value>) -> Vec<KeyValue> {
    v.and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|r| r.is_object())
        .map(|r| KeyValue {
            key: str_field(r, "key"),
            value: str_field(r, "value"),
            enabled: r.get("disabled").and_then(Value::as_bool) != Some(true),
            description: description(r),
        })
        .collect()
}

fn variables(v: Option<&Value>) -> Vec<Variable> {
    v.and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|r| !str_field(r, "key").is_empty())
        .map(|r| Variable {
            key: str_field(r, "key"),
            value: str_field(r, "value"),
            enabled: r.get("disabled").and_then(Value::as_bool) != Some(true),
            secret: str_field(r, "type") == "secret",
            description: description(r),
        })
        .collect()
}

fn raw_format(language: &str, headers: &[KeyValue]) -> RawFormat {
    let from_ct = || {
        let ct = headers
            .iter()
            .find(|h| h.enabled && h.key.eq_ignore_ascii_case("content-type"))
            .map(|h| h.value.to_ascii_lowercase())
            .unwrap_or_default();
        if ct.contains("json") {
            RawFormat::Json
        } else if ct.contains("xml") {
            RawFormat::Xml
        } else {
            RawFormat::Text
        }
    };
    match language {
        "json" => RawFormat::Json,
        "xml" | "html" => RawFormat::Xml,
        "" => from_ct(),
        _ => RawFormat::Text,
    }
}

/// URL：`(不带 query 的 URL, query 参数, path 参数)`。Postman 的 `:id` 路径段换成 GetCat 的 `{id}`。
fn url_parts(url: Option<&Value>) -> (String, Vec<KeyValue>, Vec<KeyValue>) {
    let Some(url) = url else {
        return Default::default();
    };
    let (raw, query, vars) = match url {
        Value::String(s) => (s.clone(), None, None),
        Value::Object(_) => {
            let raw = match url.get("raw").and_then(Value::as_str) {
                Some(raw) => raw.to_string(),
                None => compose_raw(url),
            };
            (raw, url.get("query"), url.get("variable"))
        }
        _ => return Default::default(),
    };
    let (base, raw_query) = match raw.split_once('?') {
        Some((b, q)) => (b.to_string(), Some(q.to_string())),
        None => (raw, None),
    };
    let params = match query {
        Some(q) => rows(Some(q)),
        None => raw_query
            .iter()
            .flat_map(|q| q.split('&'))
            .filter(|p| !p.is_empty())
            .map(|p| {
                let (k, v) = p.split_once('=').unwrap_or((p, ""));
                KeyValue::new(k, v)
            })
            .collect(),
    };
    let url = colon_to_brace(&base);
    let mut path_params: Vec<KeyValue> = rows(vars);
    // url.variable 里没列出的 `:name` 也补一行，免得发送时占位符原样发出
    for name in crate::url::extract_path_params(&url) {
        if !path_params.iter().any(|p| p.key == name) {
            path_params.push(KeyValue::new(name, ""));
        }
    }
    path_params.retain(|p| !p.key.is_empty());
    (url, params, path_params)
}

fn compose_raw(url: &Value) -> String {
    let join = |v: Option<&Value>, sep: &str| match v {
        Some(Value::Array(a)) => a.iter().map(scalar).collect::<Vec<_>>().join(sep),
        Some(v) => scalar(v),
        None => String::new(),
    };
    let mut out = String::new();
    let protocol = str_field(url, "protocol");
    if !protocol.is_empty() {
        out.push_str(&protocol);
        out.push_str("://");
    }
    out.push_str(&join(url.get("host"), "."));
    let port = str_field(url, "port");
    if !port.is_empty() {
        out.push(':');
        out.push_str(&port);
    }
    let path = join(url.get("path"), "/");
    if !path.is_empty() {
        out.push('/');
        out.push_str(path.trim_start_matches('/'));
    }
    out
}

/// Replaces whole `:name` path segments with `{name}` (hosts/ports never start a segment with `:`).
pub(crate) fn colon_to_brace(url: &str) -> String {
    url.split('/')
        .map(|seg| match seg.strip_prefix(':') {
            Some(name)
                if !name.is_empty()
                    && name
                        .chars()
                        .all(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '.')) =>
            {
                format!("{{{name}}}")
            }
            _ => seg.to_string(),
        })
        .collect::<Vec<_>>()
        .join("/")
}

/// 导出用：整段的 `{name}` 换回 `:name`。
pub(crate) fn brace_to_colon(url: &str) -> String {
    url.split('/')
        .map(|seg| {
            match seg
                .strip_prefix('{')
                .and_then(|s| s.strip_suffix('}'))
                .filter(|n| !n.is_empty() && !n.contains(['{', '}']))
            {
                Some(name) => format!(":{name}"),
                None => seg.to_string(),
            }
        })
        .collect::<Vec<_>>()
        .join("/")
}

/// 测试用：按文件夹名查文件夹变量。
#[cfg(test)]
pub(crate) fn vars_by_folder(
    bundle: &ImportBundle,
) -> std::collections::BTreeMap<String, Vec<Variable>> {
    bundle
        .folder_vars
        .iter()
        .filter_map(|(id, vars)| {
            let f = bundle.folders.iter().find(|f| f.id == *id)?;
            Some((f.name.clone(), vars.clone()))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::import::bundle::detect;

    fn import_str(text: &str) -> ImportBundle {
        let (_, value) = detect(text).unwrap();
        import(&value, Some("/tmp/c.json")).unwrap()
    }

    fn collection(items: Value) -> String {
        serde_json::json!({
            "info": {
                "name": "Demo",
                "schema": "https://schema.getpostman.com/json/collection/v2.1.0/collection.json"
            },
            "item": items
        })
        .to_string()
    }

    fn only_request(bundle: &ImportBundle) -> &SavedRequest {
        assert_eq!(bundle.requests.len(), 1);
        &bundle.requests[0]
    }

    #[test]
    fn postman_url_object_with_query_and_path_vars() {
        let b = import_str(&collection(serde_json::json!([{
            "name": "Get user",
            "request": {
                "method": "GET",
                "url": {
                    "raw": "{{baseUrl}}/users/:id/posts?limit=10&draft=true",
                    "host": ["{{baseUrl}}"],
                    "path": ["users", ":id", "posts"],
                    "query": [
                        {"key": "limit", "value": "10"},
                        {"key": "draft", "value": "true", "disabled": true, "description": "only drafts"}
                    ],
                    "variable": [{"key": "id", "value": "42"}]
                }
            }
        }])));
        let r = only_request(&b);
        assert_eq!(r.name, "Get user");
        assert_eq!(r.draft.url, "{{baseUrl}}/users/{id}/posts");
        assert_eq!(r.draft.params[0], KeyValue::new("limit", "10"));
        assert!(!r.draft.params[1].enabled);
        assert_eq!(r.draft.params[1].description, "only drafts");
        assert_eq!(r.draft.path_params, vec![KeyValue::new("id", "42")]);
        assert_eq!(r.folder, Some(b.folders[0].id));
        let source = r.source.as_ref().unwrap();
        assert_eq!(source.kind, SourceKind::Postman);
        assert_eq!(source.spec, "/tmp/c.json");
    }

    #[test]
    fn postman_url_string_and_composed_url() {
        let b = import_str(&collection(serde_json::json!([
            {"name": "s", "request": {"method": "post", "url": "https://h.example:8080/a/:b?x=1"}},
            {"name": "c", "request": {"url": {"protocol": "https", "host": ["api", "example", "com"], "path": ["v1", "items"]}}},
            {"name": "bare", "request": "https://h.example/ping"}
        ])));
        let s = &b.requests[0];
        assert_eq!(s.draft.method, Method::Post);
        assert_eq!(s.draft.url, "https://h.example:8080/a/{b}");
        assert_eq!(s.draft.params, vec![KeyValue::new("x", "1")]);
        assert_eq!(s.draft.path_params, vec![KeyValue::new("b", "")]);
        assert_eq!(b.requests[1].draft.url, "https://api.example.com/v1/items");
        assert_eq!(b.requests[1].draft.method, Method::Get);
        assert_eq!(b.requests[2].draft.url, "https://h.example/ping");
    }

    #[test]
    fn postman_bodies_map() {
        let b = import_str(&collection(serde_json::json!([
            {"name": "json", "request": {"method": "POST", "url": "h/x", "body": {
                "mode": "raw", "raw": "{\"a\":1}", "options": {"raw": {"language": "json"}}}}},
            {"name": "xml-by-header", "request": {"method": "POST", "url": "h/x",
                "header": [{"key": "Content-Type", "value": "application/xml"}],
                "body": {"mode": "raw", "raw": "<a/>"}}},
            {"name": "form", "request": {"method": "POST", "url": "h/x", "body": {
                "mode": "urlencoded", "urlencoded": [{"key": "a", "value": "1"}, {"key": "b", "value": "2", "disabled": true}]}}},
            {"name": "multipart", "request": {"method": "POST", "url": "h/x", "body": {
                "mode": "formdata", "formdata": [
                    {"key": "t", "value": "v", "type": "text"},
                    {"key": "f", "src": "/tmp/a.png", "type": "file", "contentType": "image/png"}]}}},
            {"name": "binary", "request": {"method": "PUT", "url": "h/x", "body": {
                "mode": "file", "file": {"src": "/tmp/blob.bin"}}}},
            {"name": "gql", "request": {"method": "POST", "url": "h/x", "body": {
                "mode": "graphql", "graphql": {"query": "{ me { id } }", "variables": "{\"a\":1}"}}}},
            {"name": "off", "request": {"method": "POST", "url": "h/x", "body": {
                "mode": "raw", "raw": "x", "disabled": true}}}
        ])));
        let body = |i: usize| &b.requests[i].draft.body;
        assert_eq!(
            *body(0),
            BodyKind::Raw {
                format: RawFormat::Json,
                text: "{\"a\":1}".into()
            }
        );
        assert!(matches!(
            body(1),
            BodyKind::Raw {
                format: RawFormat::Xml,
                ..
            }
        ));
        let BodyKind::FormUrlEncoded { fields } = body(2) else {
            panic!("{:?}", body(2))
        };
        assert_eq!(fields.len(), 2);
        assert!(!fields[1].enabled);
        let BodyKind::FormData { fields } = body(3) else {
            panic!()
        };
        assert_eq!(fields[0], FormField::text("t", "v"));
        assert_eq!(
            fields[1].value,
            FormValue::File {
                path: "/tmp/a.png".into(),
                content_type: Some("image/png".into())
            }
        );
        assert_eq!(
            *body(4),
            BodyKind::Binary {
                path: "/tmp/blob.bin".into(),
                content_type: None
            }
        );
        let BodyKind::GraphQl {
            query, variables, ..
        } = body(5)
        else {
            panic!("{:?}", body(5))
        };
        assert_eq!(query, "{ me { id } }");
        let v: Value = serde_json::from_str(variables).unwrap();
        assert_eq!(v["a"], 1);
        assert_eq!(*body(6), BodyKind::None);
    }

    #[test]
    fn postman_disabled_rows_stay_disabled() {
        let b = import_str(&collection(serde_json::json!([{
            "name": "h", "request": {"url": "h/x", "header": [
                {"key": "A", "value": "1"},
                {"key": "B", "value": "2", "disabled": true, "description": {"content": "why", "type": "text/plain"}}
            ]}
        }])));
        let h = &only_request(&b).draft.headers;
        assert!(h[0].enabled);
        assert!(!h[1].enabled);
        assert_eq!(h[1].description, "why");
    }

    #[test]
    fn postman_folders_nest_in_order() {
        let b = import_str(&collection(serde_json::json!([
            {"name": "Users", "item": [
                {"name": "Admin", "item": [{"name": "list admins", "request": {"url": "h/a"}}]},
                {"name": "list users", "request": {"url": "h/u"}}
            ]},
            {"name": "Health", "item": []},
            {"name": "ping", "request": {"url": "h/p"}}
        ])));
        let names: Vec<&str> = b.folders.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(names, ["Demo", "Users", "Admin", "Health"]);
        let root = b.folders[0].id;
        assert_eq!(b.folders[1].parent, Some(root));
        assert_eq!(b.folders[2].parent, Some(b.folders[1].id));
        assert!(b.folders[1].order < b.folders[3].order);
        let folder_of = |name: &str| {
            b.requests
                .iter()
                .find(|r| r.name == name)
                .and_then(|r| r.folder)
        };
        assert_eq!(folder_of("list admins"), Some(b.folders[2].id));
        assert_eq!(folder_of("list users"), Some(b.folders[1].id));
        assert_eq!(folder_of("ping"), Some(root));
    }

    #[test]
    fn postman_auth_maps_every_supported_type() {
        let a = |auth: Value| {
            let b = import_str(&collection(serde_json::json!([
                {"name": "r", "request": {"url": "h/x", "auth": auth}}
            ])));
            b.requests[0].draft.auth.clone()
        };
        let kv = |pairs: &[(&str, &str)]| {
            Value::Array(
                pairs
                    .iter()
                    .map(|(k, v)| serde_json::json!({"key": k, "value": v, "type": "string"}))
                    .collect(),
            )
        };
        assert_eq!(a(serde_json::json!({"type": "noauth"})), AuthConfig::None);
        assert_eq!(
            a(serde_json::json!({"type": "bearer", "bearer": kv(&[("token", "T")])})),
            AuthConfig::Bearer { token: "T".into() }
        );
        // v2.0 的对象形式
        assert_eq!(
            a(serde_json::json!({"type": "bearer", "bearer": {"token": "T0"}})),
            AuthConfig::Bearer { token: "T0".into() }
        );
        assert_eq!(
            a(
                serde_json::json!({"type": "basic", "basic": kv(&[("username", "u"), ("password", "p")])})
            ),
            AuthConfig::Basic {
                username: "u".into(),
                password: "p".into()
            }
        );
        assert_eq!(
            a(
                serde_json::json!({"type": "digest", "digest": kv(&[("username", "u"), ("password", "p")])})
            ),
            AuthConfig::Digest {
                username: "u".into(),
                password: "p".into()
            }
        );
        assert_eq!(
            a(
                serde_json::json!({"type": "apikey", "apikey": kv(&[("key", "k"), ("value", "v"), ("in", "query")])})
            ),
            AuthConfig::ApiKey {
                key: "k".into(),
                value: "v".into(),
                location: ApiKeyLocation::Query
            }
        );
        assert_eq!(
            a(serde_json::json!({"type": "awsv4", "awsv4": kv(&[
                ("accessKey", "AK"), ("secretKey", "SK"), ("sessionToken", "ST"),
                ("region", "us-east-1"), ("service", "s3")])})),
            AuthConfig::AwsSigV4 {
                access_key: "AK".into(),
                secret_key: "SK".into(),
                session_token: "ST".into(),
                region: "us-east-1".into(),
                service: "s3".into()
            }
        );
        assert_eq!(
            a(serde_json::json!({"type": "oauth2", "oauth2": kv(&[
                ("grant_type", "client_credentials"), ("accessTokenUrl", "https://a/token"),
                ("clientId", "cid"), ("clientSecret", "sec"), ("scope", "read")])})),
            AuthConfig::OAuth2 {
                grant: OAuth2Grant::ClientCredentials,
                token_url: "https://a/token".into(),
                auth_url: String::new(),
                client_id: "cid".into(),
                client_secret: "sec".into(),
                scope: "read".into(),
                redirect_port: 0,
                username: String::new(),
                password: String::new(),
                device_auth_url: String::new(),
                audience: String::new(),
                client_auth_in_body: false,
                use_id_token: false,
            }
        );
        assert!(matches!(
            a(serde_json::json!({"type": "oauth2", "oauth2": kv(&[("grant_type", "authorization_code_with_pkce"), ("authUrl", "https://a/auth")])})),
            AuthConfig::OAuth2 { grant: OAuth2Grant::AuthorizationCode, ref auth_url, .. } if auth_url == "https://a/auth"
        ));
        // 请求上没写 auth = 继承
        let b = import_str(&collection(
            serde_json::json!([{"name": "r", "request": {"url": "h/x"}}]),
        ));
        assert_eq!(b.requests[0].draft.auth, AuthConfig::Inherit);
    }

    #[test]
    fn postman_unknown_auth_warns_and_inherits() {
        let b = import_str(&collection(serde_json::json!([
            {"name": "r", "request": {"url": "h/x", "auth": {"type": "hawk", "hawk": []}}},
            {"name": "p", "request": {"url": "h/x", "auth": {"type": "oauth2", "oauth2": [{"key": "grant_type", "value": "password"}]}}}
        ])));
        assert_eq!(b.requests[0].draft.auth, AuthConfig::Inherit);
        assert_eq!(b.requests[1].draft.auth, AuthConfig::Inherit);
        assert_eq!(
            b.warnings,
            vec![
                ImportWarning {
                    location: "Demo / r".into(),
                    kind: WarningKind::UnsupportedAuth("hawk".into())
                },
                ImportWarning {
                    location: "Demo / p".into(),
                    kind: WarningKind::UnsupportedAuth("oauth2 password".into())
                }
            ]
        );
    }

    #[test]
    fn postman_collection_and_folder_auth_and_variables() {
        let text = serde_json::json!({
            "info": {"name": "Demo", "_postman_id": "x"},
            "auth": {"type": "bearer", "bearer": [{"key": "token", "value": "{{tok}}"}]},
            "variable": [
                {"key": "baseUrl", "value": "https://api.example.com"},
                {"key": "tok", "value": "s3cr3t", "type": "secret"},
                {"key": "off", "value": "1", "disabled": true}
            ],
            "item": [{"name": "Public", "auth": {"type": "noauth"},
                      "variable": [{"key": "v", "value": "1"}], "item": []}]
        })
        .to_string();
        let b = import_str(&text);
        assert_eq!(
            b.folders[0].config.auth,
            AuthConfig::Bearer {
                token: "{{tok}}".into()
            }
        );
        assert_eq!(b.folders[1].config.auth, AuthConfig::None);
        let vars = vars_by_folder(&b);
        let root = &vars["Demo"];
        assert_eq!(root.len(), 3);
        assert!(root[1].secret);
        assert!(!root[2].enabled);
        assert_eq!(vars["Public"], vec![Variable::new("v", "1")]);
    }

    #[test]
    fn postman_scripts_are_imported_on_collection_folders_and_requests() {
        let ev = |listen: &str, exec: Value| serde_json::json!({"listen": listen, "script": {"exec": exec}});
        let text = serde_json::json!({
            "info": {"name": "Demo", "_postman_id": "x"},
            "event": [
                ev("prerequest", serde_json::json!(["console.log('root pre');"])),
                ev("test", serde_json::json!(["pm.test('ok', () => {});"]))
            ],
            "item": [
                {
                    "name": "F",
                    "event": [
                        ev("prerequest", serde_json::json!([""])),
                        ev("test", serde_json::json!(["// folder test", "pm.expect(1).to.equal(1);"]))
                    ],
                    "item": [
                        {
                            "name": "r",
                            "event": [
                                ev("prerequest", serde_json::json!("pm.variables.set('x', '1');")),
                                ev("test", serde_json::json!(["pm.response.to.have.status(200);"]))
                            ],
                            "request": {"url": "h/x"}
                        }
                    ]
                }
            ]
        })
        .to_string();
        let b = import_str(&text);
        assert!(
            !b.warnings
                .iter()
                .any(|w| w.kind == WarningKind::ScriptSkipped)
        );
        assert_eq!(
            b.folders[0].config.pre_script,
            ScriptSlot {
                enabled: true,
                code: "console.log('root pre');".into()
            }
        );
        assert_eq!(
            b.folders[0].config.post_script,
            ScriptSlot {
                enabled: true,
                code: "pm.test('ok', () => {});".into()
            }
        );
        // Empty prerequest script on folder F stays empty.
        assert!(b.folders[1].config.pre_script.is_empty());
        assert_eq!(
            b.folders[1].config.post_script,
            ScriptSlot {
                enabled: true,
                code: "// folder test\npm.expect(1).to.equal(1);".into()
            }
        );
        assert_eq!(
            b.requests[0].draft.pre_script,
            ScriptSlot {
                enabled: true,
                code: "pm.variables.set('x', '1');".into()
            }
        );
        assert_eq!(
            b.requests[0].draft.post_script,
            ScriptSlot {
                enabled: true,
                code: "pm.response.to.have.status(200);".into()
            }
        );
    }

    #[test]
    fn postman_fixture_sample_collection() {
        let text = include_str!("../../tests/fixtures/postman_sample.json");
        let b = import_str(text);
        assert_eq!(b.folders[0].name, "Sample API");
        assert_eq!(b.folders.len(), 3);
        assert_eq!(b.requests.len(), 6);
        assert!(
            !b.warnings
                .iter()
                .any(|w| w.kind == WarningKind::ScriptSkipped)
        );
        assert_eq!(
            b.folders[0].config.pre_script,
            ScriptSlot {
                enabled: true,
                code: "console.log('collection pre-request');".into(),
            }
        );
        let login = b.requests.iter().find(|r| r.name == "Login").unwrap();
        assert_eq!(login.draft.method, Method::Post);
        assert!(matches!(
            login.draft.body,
            BodyKind::Raw {
                format: RawFormat::Json,
                ..
            }
        ));
        assert_eq!(login.draft.auth, AuthConfig::None);
        assert_eq!(
            login.draft.post_script,
            ScriptSlot {
                enabled: true,
                code: "pm.collectionVariables.set('accessToken', pm.response.json().token);".into(),
            }
        );
    }

    #[test]
    fn colon_and_brace_segments_convert_both_ways() {
        assert_eq!(
            colon_to_brace("{{h}}:8080/a/:id/:x.y"),
            "{{h}}:8080/a/{id}/{x.y}"
        );
        assert_eq!(colon_to_brace("https://h/a:b/:"), "https://h/a:b/:");
        assert_eq!(brace_to_colon("{{h}}/a/{id}/x{y}"), "{{h}}/a/:id/x{y}");
        assert_eq!(brace_to_colon("{{h}}/a"), "{{h}}/a");
    }
}
