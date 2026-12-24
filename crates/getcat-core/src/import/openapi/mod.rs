//! OpenAPI 3.0 / 3.1（以及转换后的 Swagger 2）导入。
//!
//! 规范 → 根文件夹（名 = info.title，base URL = servers[0]，记下规范路径供重新同步），
//! 每个 tag 一个子文件夹（取 operation 的第一个 tag，没有 tag 的放根上），每个 operation
//! 一条请求。URL 用规范里的相对路径，`{param}` 与 GetCat 的路径参数占位符同形。

pub mod sample;
pub mod swagger2;
pub mod sync;

use std::collections::BTreeMap;

use serde_json::Value;

use self::sample::{literal_example, resolve, sample};
use super::bundle::{ImportBundle, ImportError, ImportWarning, WarningKind};
use crate::folders::Folder;
use crate::model::{
    ApiKeyLocation, AuthConfig, BodyKind, FormField, KeyValue, Method, OAuth2Grant, RawFormat,
    RequestDraft, ResponseExample, SavedRequest, Source, SourceKind, Ulid, Variable,
};

const METHODS: [&str; 8] = [
    "get", "put", "post", "delete", "options", "head", "patch", "trace",
];

/// 把已识别为 OpenAPI 3 的 JSON 值转成导入结果。
pub fn import(doc: &Value, spec_path: Option<&str>) -> Result<ImportBundle, ImportError> {
    let paths = doc
        .get("paths")
        .and_then(Value::as_object)
        .ok_or_else(|| ImportError::Invalid("missing paths".into()))?;
    let title = doc
        .pointer("/info/title")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("OpenAPI");
    let spec = spec_path.unwrap_or_default().to_string();
    let mut root = Folder::new(title, None);
    root.config.base_url = server_url(doc);
    if let Some(desc) = doc
        .pointer("/info/description")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
    {
        root.config.description = desc.to_string();
    }
    root.source = Some(Source {
        kind: SourceKind::OpenApi,
        spec: spec.clone(),
        operation_id: None,
        server: Some(root.config.base_url.clone()),
    });
    let mut cx = Cx {
        doc,
        bundle: ImportBundle::default(),
        root: root.id,
        title: title.to_string(),
        tag_folders: BTreeMap::new(),
        spec,
    };
    let global_security = doc.get("security");
    if let Some(security) = global_security {
        root.config.auth = cx.security(security, title);
    }
    cx.bundle.folders.push(root);
    // 先按顶层 tags 的声明顺序建文件夹，保持作者排好的顺序
    for tag in doc
        .get("tags")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let Some(name) = tag.get("name").and_then(Value::as_str) else {
            continue;
        };
        let id = cx.tag_folder(name);
        if let Some(desc) = tag
            .get("description")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            && let Some(folder) = cx.bundle.folders.iter_mut().find(|f| f.id == id)
        {
            folder.config.description = desc.to_string();
        }
    }
    for (path, item) in paths {
        let item = match item.get("$ref").and_then(Value::as_str) {
            Some(r) => match resolve(r, doc) {
                Some(v) => v,
                None => {
                    cx.warn(
                        &format!("{title} / {path}"),
                        WarningKind::Unsupported(format!("$ref {r}")),
                    );
                    continue;
                }
            },
            None => item,
        };
        let shared = item.get("parameters");
        for method in METHODS {
            if let Some(op) = item.get(method) {
                cx.operation(path, method, op, shared, global_security);
            }
        }
    }
    // 没有任何请求的 tag 文件夹不要
    let used: Vec<Ulid> = cx.bundle.requests.iter().filter_map(|r| r.folder).collect();
    let root_id = cx.root;
    cx.bundle
        .folders
        .retain(|f| f.id == root_id || used.contains(&f.id));
    Ok(cx.bundle)
}

/// servers[0].url，server variables 用 default 代入；末尾的 `/` 去掉，便于和 `/path` 拼接。
pub fn server_url(doc: &Value) -> String {
    let Some(server) = doc
        .get("servers")
        .and_then(Value::as_array)
        .and_then(|a| a.first())
    else {
        return String::new();
    };
    let mut url = server
        .get("url")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    if let Some(vars) = server.get("variables").and_then(Value::as_object) {
        for (name, var) in vars {
            let default = var.get("default").map(text_of).unwrap_or_default();
            url = url.replace(&format!("{{{name}}}"), &default);
        }
    }
    url.trim_end_matches('/').to_string()
}

struct Cx<'a> {
    doc: &'a Value,
    bundle: ImportBundle,
    root: Ulid,
    title: String,
    tag_folders: BTreeMap<String, Ulid>,
    spec: String,
}

impl<'a> Cx<'a> {
    fn warn(&mut self, location: &str, kind: WarningKind) {
        self.bundle.warnings.push(ImportWarning {
            location: location.to_string(),
            kind,
        });
    }

    fn deref<'v>(&self, v: &'v Value) -> Option<&'v Value>
    where
        'a: 'v,
    {
        match v.get("$ref").and_then(Value::as_str) {
            Some(r) => resolve(r, self.doc),
            None => Some(v),
        }
    }

    fn tag_folder(&mut self, tag: &str) -> Ulid {
        if let Some(id) = self.tag_folders.get(tag) {
            return *id;
        }
        let mut folder = Folder::new(tag.trim(), Some(self.root));
        folder.order = self.tag_folders.len() as i64;
        let id = folder.id;
        self.bundle.folders.push(folder);
        self.tag_folders.insert(tag.to_string(), id);
        id
    }

    fn root_var(&mut self, key: &str, secret: bool) {
        let vars = self.bundle.folder_vars.entry(self.root).or_default();
        if !vars.iter().any(|v| v.key == key) {
            vars.push(Variable {
                secret,
                ..Variable::new(key, "")
            });
        }
    }

    fn operation(
        &mut self,
        path: &str,
        method: &str,
        op: &Value,
        shared: Option<&Value>,
        global_security: Option<&Value>,
    ) {
        let upper = method.to_ascii_uppercase();
        let tag = op
            .get("tags")
            .and_then(Value::as_array)
            .and_then(|t| t.first())
            .and_then(Value::as_str)
            .filter(|t| !t.trim().is_empty());
        let (folder, folder_label) = match tag {
            Some(tag) => (
                self.tag_folder(tag),
                format!("{} / {}", self.title, tag.trim()),
            ),
            None => (self.root, self.title.clone()),
        };
        let name = op
            .get("summary")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| op.get("operationId").and_then(Value::as_str))
            .map(str::to_string)
            .unwrap_or_else(|| format!("{upper} {path}"));
        let location = format!("{folder_label} / {name}");
        let Some(method) = Method::parse(&upper) else {
            self.warn(
                &location,
                WarningKind::Unsupported(format!("method {upper}")),
            );
            return;
        };
        let mut draft = RequestDraft {
            method,
            url: path.to_string(),
            description: op
                .get("description")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            ..Default::default()
        };
        self.parameters(&mut draft, shared, op.get("parameters"), &location);
        // 规范没声明的 `{name}` 也补一行，免得占位符原样发出去
        for name in crate::url::extract_path_params(path) {
            if !draft.path_params.iter().any(|p| p.key == name) {
                draft.path_params.push(KeyValue::new(name, ""));
            }
        }
        if let Some(body) = op.get("requestBody").and_then(|b| self.deref(b)) {
            draft.body = self.request_body(body, &mut draft.headers, &location);
        }
        if let Some(security) = op.get("security")
            && Some(security) != global_security
        {
            draft.auth = self.security(security, &location);
        }
        let mut saved = SavedRequest::new(name, draft);
        saved.folder = Some(folder);
        saved.examples = self.response_examples(op.get("responses"));
        saved.source = Some(Source {
            kind: SourceKind::OpenApi,
            spec: self.spec.clone(),
            operation_id: Some(operation_key(op, &upper, path)),
            server: None,
        });
        self.bundle.requests.push(saved);
    }

    fn parameters(
        &mut self,
        draft: &mut RequestDraft,
        shared: Option<&Value>,
        own: Option<&Value>,
        location: &str,
    ) {
        // path 级在前、operation 级覆盖同 (name, in)
        let mut merged: Vec<&Value> = Vec::new();
        for list in [shared, own].into_iter().flatten() {
            for p in list.as_array().into_iter().flatten() {
                let Some(p) = self.deref(p) else {
                    continue;
                };
                let key = |v: &Value| (text_of(&v["name"]), text_of(&v["in"]));
                merged.retain(|e| key(e) != key(p));
                merged.push(p);
            }
        }
        for p in merged {
            let name = text_of(&p["name"]);
            if name.is_empty() {
                continue;
            }
            let required = p.get("required").and_then(Value::as_bool) == Some(true);
            let row = KeyValue {
                key: name.clone(),
                value: self.param_value(p),
                enabled: required,
                description: text_of(&p["description"]),
            };
            match text_of(&p["in"]).as_str() {
                "query" => draft.params.push(row),
                // 规范规定这三个头由 content / security 决定，写在 parameters 里的忽略
                "header"
                    if ["accept", "content-type", "authorization"]
                        .contains(&name.to_ascii_lowercase().as_str()) => {}
                "header" => draft.headers.push(row),
                "path" => draft.path_params.push(KeyValue {
                    enabled: true,
                    ..row
                }),
                other => self.warn(
                    location,
                    WarningKind::Unsupported(format!("{other} parameter {name}")),
                ),
            }
        }
    }

    /// 参数只用规范写好的示例值；造出来的 "string" 之类放进 URL 只会误导。
    fn param_value(&self, p: &Value) -> String {
        if let Some(v) = p.get("example") {
            return text_of(v);
        }
        if let Some(v) = p
            .get("examples")
            .and_then(Value::as_object)
            .and_then(|m| m.values().next())
            .and_then(|e| self.deref(e))
            .and_then(|e| e.get("value"))
        {
            return text_of(v);
        }
        p.get("schema")
            .and_then(|s| self.deref(s))
            .and_then(literal_example)
            .map(|v| text_of(&v))
            .unwrap_or_default()
    }

    /// Extracts saved response examples from OpenAPI `responses.<status>.content.<mime>.examples`
    /// (and singular `.example`).
    fn response_examples(&self, responses: Option<&Value>) -> Vec<ResponseExample> {
        let Some(map) = responses.and_then(Value::as_object) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for (status_str, resp_val) in map {
            let Ok(status) = status_str.trim().parse::<u16>() else {
                continue;
            };
            let Some(resp) = self.deref(resp_val) else {
                continue;
            };
            let resp_desc = resp
                .get("description")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let extra_headers: Vec<(String, String)> = resp
                .get("headers")
                .and_then(Value::as_object)
                .into_iter()
                .flatten()
                .filter_map(|(k, v)| {
                    let h = self.deref(v)?;
                    let val = h
                        .get("example")
                        .or_else(|| h.pointer("/schema/example"))
                        .map(text_of)
                        .unwrap_or_default();
                    Some((k.clone(), val))
                })
                .collect();
            let Some(content) = resp.get("content").and_then(Value::as_object) else {
                continue;
            };
            for (mime, media) in content {
                let mut headers = Vec::with_capacity(extra_headers.len() + 1);
                headers.push(("Content-Type".to_string(), mime.clone()));
                for (hk, hv) in &extra_headers {
                    if !hk.eq_ignore_ascii_case("content-type") {
                        headers.push((hk.clone(), hv.clone()));
                    }
                }
                if let Some(examples) = media.get("examples").and_then(Value::as_object) {
                    for (ex_key, ex_val) in examples {
                        let Some(ex) = self.deref(ex_val) else {
                            continue;
                        };
                        let Some(val) = ex.get("value") else {
                            continue;
                        };
                        let name = ex
                            .get("summary")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .unwrap_or(ex_key)
                            .to_string();
                        out.push(ResponseExample {
                            id: Ulid::generate(),
                            name,
                            status,
                            status_text: resp_desc.clone(),
                            headers: headers.clone(),
                            body: format_example_body(val),
                            created_at: 0,
                        });
                    }
                } else if let Some(val) = media.get("example") {
                    let name = if !resp_desc.trim().is_empty() {
                        resp_desc.clone()
                    } else {
                        format!("{status} {mime}")
                    };
                    out.push(ResponseExample {
                        id: Ulid::generate(),
                        name,
                        status,
                        status_text: resp_desc.clone(),
                        headers,
                        body: format_example_body(val),
                        created_at: 0,
                    });
                }
            }
        }
        out
    }

    /// 媒体类型上写好的 example / examples 首项。
    fn explicit_media_example(&self, media: &Value) -> Option<Value> {
        if let Some(v) = media.get("example") {
            return Some(v.clone());
        }
        media
            .get("examples")
            .and_then(Value::as_object)
            .and_then(|m| m.values().next())
            .and_then(|e| self.deref(e))
            .and_then(|e| e.get("value"))
            .cloned()
    }

    fn media_example(&self, media: &Value) -> Value {
        self.explicit_media_example(media).unwrap_or_else(|| {
            media
                .get("schema")
                .map(|s| sample(s, self.doc))
                .unwrap_or(Value::Null)
        })
    }

    fn request_body(
        &mut self,
        body: &Value,
        headers: &mut Vec<KeyValue>,
        location: &str,
    ) -> BodyKind {
        let Some(content) = body.get("content").and_then(Value::as_object) else {
            return BodyKind::None;
        };
        let Some((media_type, media)) = pick_media(content) else {
            return BodyKind::None;
        };
        let mt = media_type.to_ascii_lowercase();
        let essence = mt.split(';').next().unwrap_or("").trim().to_string();
        // 表单类：(字段名, 属性 schema, 媒体级 example 里写好的值)
        let properties = |cx: &Self| -> Vec<(String, Value, Option<Value>)> {
            let schema = media.get("schema").and_then(|s| cx.deref(s));
            let example = cx.explicit_media_example(media);
            schema
                .and_then(|s| s.get("properties"))
                .and_then(Value::as_object)
                .map(|props| {
                    props
                        .iter()
                        .map(|(k, v)| {
                            let given = example.as_ref().and_then(|e| e.get(k)).cloned();
                            (k.clone(), v.clone(), given)
                        })
                        .collect()
                })
                .unwrap_or_default()
        };
        if is_json(&essence) {
            if essence != "application/json" {
                headers.push(KeyValue::new("Content-Type", media_type));
            }
            let example = self.media_example(media);
            let text = if example.is_null() {
                String::new()
            } else {
                serde_json::to_string_pretty(&example).unwrap_or_default()
            };
            return BodyKind::Raw {
                format: RawFormat::Json,
                text,
            };
        }
        match essence.as_str() {
            "application/x-www-form-urlencoded" => BodyKind::FormUrlEncoded {
                fields: properties(self)
                    .into_iter()
                    .map(|(k, schema, given)| KeyValue::new(k, self.field_value(&schema, given)))
                    .collect(),
            },
            "multipart/form-data" => BodyKind::FormData {
                fields: properties(self)
                    .into_iter()
                    .map(|(k, v, given)| {
                        let schema = self.deref(&v).unwrap_or(&v);
                        let binary = matches!(
                            schema.get("format").and_then(Value::as_str),
                            Some("binary" | "base64")
                        ) || schema.get("contentMediaType").is_some();
                        if binary {
                            FormField::file(k, Default::default())
                        } else {
                            FormField::text(k, self.field_value(&v, given))
                        }
                    })
                    .collect(),
            },
            t if t.contains("xml") => BodyKind::Raw {
                format: RawFormat::Xml,
                text: media
                    .get("example")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
            },
            t if t.starts_with("text/") => BodyKind::Raw {
                format: RawFormat::Text,
                text: media.get("example").map(text_of).unwrap_or_default(),
            },
            t if t == "application/octet-stream"
                || t.starts_with("image/")
                || t.starts_with("audio/")
                || t.starts_with("video/")
                || t == "application/pdf"
                || t == "application/zip" =>
            {
                BodyKind::Binary {
                    path: Default::default(),
                    content_type: Some(media_type),
                }
            }
            _ => {
                self.warn(location, WarningKind::UnsupportedBody(media_type));
                BodyKind::None
            }
        }
    }

    /// 表单字段值：媒体级 example 写了就用，否则由属性 schema 生成（对象 / 数组用 JSON 文本）。
    /// 生成出来的占位 "string" 当空，免得用户以为是真值。
    fn field_value(&self, schema: &Value, given: Option<Value>) -> String {
        if let Some(v) = given {
            return text_of(&v);
        }
        match sample(schema, self.doc) {
            Value::String(s) if s == "string" => String::new(),
            other => text_of(&other),
        }
    }

    /// security requirement 列表 → 鉴权。`[]` 表示明确不需要鉴权；多个备选取第一个。
    fn security(&mut self, requirements: &Value, location: &str) -> AuthConfig {
        let Some(list) = requirements.as_array() else {
            return AuthConfig::Inherit;
        };
        let Some(first) = list.first().and_then(Value::as_object) else {
            return AuthConfig::None;
        };
        let Some((name, scopes)) = first.iter().next() else {
            // `- {}` 表示「可以匿名」
            return AuthConfig::None;
        };
        let Some(scheme) = self
            .doc
            .pointer(&format!(
                "/components/securitySchemes/{}",
                pointer_escape(name)
            ))
            .and_then(|s| self.deref(s))
            .cloned()
        else {
            self.warn(location, WarningKind::UnsupportedAuth(name.clone()));
            return AuthConfig::Inherit;
        };
        let var = var_name(name);
        let kind = text_of(&scheme["type"]);
        match kind.as_str() {
            "http" => match text_of(&scheme["scheme"]).to_ascii_lowercase().as_str() {
                "bearer" => {
                    self.root_var(&var, true);
                    AuthConfig::Bearer {
                        token: format!("{{{{{var}}}}}"),
                    }
                }
                "basic" => AuthConfig::Basic {
                    username: String::new(),
                    password: String::new(),
                },
                "digest" => AuthConfig::Digest {
                    username: String::new(),
                    password: String::new(),
                },
                other => {
                    self.warn(
                        location,
                        WarningKind::UnsupportedAuth(format!("http {other}")),
                    );
                    AuthConfig::Inherit
                }
            },
            "apiKey" => {
                let location_kind = match text_of(&scheme["in"]).as_str() {
                    "header" => ApiKeyLocation::Header,
                    "query" => ApiKeyLocation::Query,
                    other => {
                        self.warn(
                            location,
                            WarningKind::UnsupportedAuth(format!("apiKey in {other}")),
                        );
                        return AuthConfig::Inherit;
                    }
                };
                self.root_var(&var, true);
                AuthConfig::ApiKey {
                    key: text_of(&scheme["name"]),
                    value: format!("{{{{{var}}}}}"),
                    location: location_kind,
                }
            }
            "oauth2" => {
                let scope = scopes
                    .as_array()
                    .map(|s| s.iter().map(text_of).collect::<Vec<_>>().join(" "))
                    .unwrap_or_default();
                let flows = &scheme["flows"];
                if let Some(flow) = flows.get("clientCredentials") {
                    AuthConfig::OAuth2 {
                        grant: OAuth2Grant::ClientCredentials,
                        token_url: text_of(&flow["tokenUrl"]),
                        auth_url: String::new(),
                        client_id: String::new(),
                        client_secret: String::new(),
                        scope,
                        redirect_port: 0,
                        username: String::new(),
                        password: String::new(),
                        device_auth_url: String::new(),
                        audience: String::new(),
                        client_auth_in_body: false,
                        use_id_token: false,
                    }
                } else if let Some(flow) = flows.get("authorizationCode") {
                    AuthConfig::OAuth2 {
                        grant: OAuth2Grant::AuthorizationCode,
                        token_url: text_of(&flow["tokenUrl"]),
                        auth_url: text_of(&flow["authorizationUrl"]),
                        client_id: String::new(),
                        client_secret: String::new(),
                        scope,
                        redirect_port: 0,
                        username: String::new(),
                        password: String::new(),
                        device_auth_url: String::new(),
                        audience: String::new(),
                        client_auth_in_body: false,
                        use_id_token: false,
                    }
                } else {
                    self.warn(
                        location,
                        WarningKind::UnsupportedAuth(format!("oauth2 {name}")),
                    );
                    AuthConfig::Inherit
                }
            }
            other => {
                self.warn(location, WarningKind::UnsupportedAuth(other.to_string()));
                AuthConfig::Inherit
            }
        }
    }
}

/// 重新同步用的 operation 标识：operationId，没有时 `METHOD path`。
pub fn operation_key(op: &Value, upper_method: &str, path: &str) -> String {
    op.get("operationId")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("{upper_method} {path}"))
}

fn is_json(essence: &str) -> bool {
    essence == "application/json" || essence.ends_with("+json") || essence == "text/json"
}

/// 多个媒体类型时的偏好：JSON > urlencoded > multipart > 其它（按出现顺序）。
fn pick_media(content: &serde_json::Map<String, Value>) -> Option<(String, &Value)> {
    let rank = |mt: &str| {
        let e = mt.to_ascii_lowercase();
        let e = e.split(';').next().unwrap_or("").trim().to_string();
        if is_json(&e) {
            0
        } else if e == "application/x-www-form-urlencoded" {
            1
        } else if e == "multipart/form-data" {
            2
        } else {
            3
        }
    };
    content
        .iter()
        .min_by_key(|(mt, _)| rank(mt))
        .map(|(mt, v)| (mt.clone(), v))
}

fn format_example_body(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        other => serde_json::to_string_pretty(other).unwrap_or_else(|_| other.to_string()),
    }
}

fn text_of(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        other => other.to_string(),
    }
}

fn pointer_escape(s: &str) -> String {
    s.replace('~', "~0").replace('/', "~1")
}

/// 鉴权占位变量名：scheme 名里变量语法不接受的字符换成 `_`。
fn var_name(scheme: &str) -> String {
    let s: String = scheme
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || matches!(c, '_' | '-' | '.') {
                c
            } else {
                '_'
            }
        })
        .collect();
    if s.is_empty() { "token".into() } else { s }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::import::bundle::detect;
    use serde_json::json;

    fn petstore() -> ImportBundle {
        let (_, v) = detect(include_str!("../../../tests/fixtures/petstore.yaml")).unwrap();
        import(&v, Some("/specs/petstore.yaml")).unwrap()
    }

    fn by_op<'a>(b: &'a ImportBundle, id: &str) -> &'a SavedRequest {
        b.requests
            .iter()
            .find(|r| r.source.as_ref().and_then(|s| s.operation_id.as_deref()) == Some(id))
            .unwrap_or_else(|| panic!("no {id}"))
    }

    fn doc(paths: Value) -> Value {
        json!({"openapi": "3.1.0", "info": {"title": "T", "version": "1"}, "paths": paths})
    }

    #[test]
    fn openapi_petstore_fixture() {
        let b = petstore();
        let names: Vec<&str> = b.folders.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(names, ["Petstore", "pet", "store"]);
        let root = &b.folders[0];
        assert_eq!(root.config.base_url, "https://api.petstore.example.com/v1");
        assert_eq!(
            root.source,
            Some(Source {
                kind: SourceKind::OpenApi,
                spec: "/specs/petstore.yaml".into(),
                operation_id: None,
                server: Some("https://api.petstore.example.com/v1".into())
            })
        );
        assert_eq!(b.requests.len(), 7);
        let list = by_op(&b, "listPets");
        assert_eq!(list.name, "List all pets");
        assert_eq!(list.folder, Some(b.folders[1].id));
        assert_eq!(list.draft.url, "/pets");
        // 没 tag 的放根上，名字退回 METHOD path，标识同理
        let health = by_op(&b, "GET /health");
        assert_eq!(health.folder, Some(root.id));
        assert_eq!(health.name, "GET /health");
        assert_eq!(by_op(&b, "deletePet").name, "deletePet");
    }

    #[test]
    fn openapi_params_split_by_location() {
        let b = petstore();
        let list = by_op(&b, "listPets");
        assert_eq!(
            list.draft.params,
            vec![KeyValue {
                enabled: false,
                ..KeyValue::new("limit", "20")
            }]
        );
        // $ref 参数解析
        assert_eq!(list.draft.headers[0].key, "X-Trace");
        let show = by_op(&b, "showPetById");
        assert_eq!(show.draft.url, "/pets/{petId}");
        assert_eq!(show.draft.path_params, vec![KeyValue::new("petId", "42")]);
        assert_eq!(show.draft.headers.len(), 1);
        assert!(show.draft.headers[0].enabled);
        assert!(b.warnings.contains(&ImportWarning {
            location: "Petstore / pet / Info for a specific pet".into(),
            kind: WarningKind::Unsupported("cookie parameter session".into())
        }));
        // operation 级覆盖 path 级同名参数（这里没有 example，值为空）
        let upload = by_op(&b, "uploadImage");
        assert_eq!(upload.draft.path_params, vec![KeyValue::new("petId", "")]);
    }

    #[test]
    fn openapi_json_body_from_schema() {
        let b = petstore();
        let BodyKind::Raw { format, text } = &by_op(&b, "createPet").draft.body else {
            panic!()
        };
        assert_eq!(*format, RawFormat::Json);
        let v: Value = serde_json::from_str(text).unwrap();
        assert_eq!(v, json!({"id": 0, "name": "doggie", "tag": "string"}));
        // vendor JSON 类型补 Content-Type
        let d = doc(json!({"/x": {"post": {"requestBody": {"content": {
            "application/vnd.api+json": {"example": {"a": 1}}}}}}}));
        let b = import(&d, None).unwrap();
        let r = &b.requests[0];
        assert_eq!(
            r.draft.headers,
            vec![KeyValue::new("Content-Type", "application/vnd.api+json")]
        );
        assert!(matches!(&r.draft.body, BodyKind::Raw { text, .. } if text.contains("\"a\": 1")));
    }

    #[test]
    fn openapi_form_and_multipart_bodies() {
        let b = petstore();
        assert_eq!(
            by_op(&b, "placeOrder").draft.body,
            BodyKind::FormUrlEncoded {
                fields: vec![KeyValue::new("petId", "7"), KeyValue::new("quantity", "0")]
            }
        );
        // 字段顺序取决于 serde_json 是否开了 preserve_order（工作区里由别的依赖打开），按名字比
        let BodyKind::FormData { mut fields } = by_op(&b, "uploadImage").draft.body.clone() else {
            panic!()
        };
        fields.sort_by(|a, b| a.key.cmp(&b.key));
        assert_eq!(
            fields,
            vec![
                FormField::file("file", Default::default()),
                FormField::text("note", "front")
            ]
        );
        let d = doc(json!({"/x": {"put": {"requestBody": {"content": {
            "application/octet-stream": {}}}}, "post": {"requestBody": {"content": {
            "application/x-protobuf": {}}}}}}));
        let b = import(&d, None).unwrap();
        assert!(matches!(b.requests[0].draft.body, BodyKind::Binary { .. }));
        assert_eq!(b.requests[1].draft.body, BodyKind::None);
        assert_eq!(
            b.warnings[0].kind,
            WarningKind::UnsupportedBody("application/x-protobuf".into())
        );
    }

    #[test]
    fn openapi_security_maps_to_folder_and_request_auth() {
        let b = petstore();
        let root = &b.folders[0];
        assert_eq!(
            root.config.auth,
            AuthConfig::ApiKey {
                key: "X-API-Key".into(),
                value: "{{api_key}}".into(),
                location: ApiKeyLocation::Header
            }
        );
        assert_eq!(by_op(&b, "listPets").draft.auth, AuthConfig::Inherit);
        assert_eq!(by_op(&b, "deletePet").draft.auth, AuthConfig::None);
        assert_eq!(
            by_op(&b, "placeOrder").draft.auth,
            AuthConfig::Bearer {
                token: "{{bearerAuth}}".into()
            }
        );
        let vars = &b.folder_vars[&root.id];
        let keys: Vec<&str> = vars.iter().map(|v| v.key.as_str()).collect();
        assert_eq!(keys, ["api_key", "bearerAuth"]);
        assert!(vars.iter().all(|v| v.secret && v.value.is_empty()));

        let mut d = doc(json!({"/x": {"get": {"security": [{"oauth": ["read", "write"]}]}}}));
        d["components"] = json!({"securitySchemes": {
            "oauth": {"type": "oauth2", "flows": {"authorizationCode": {
                "authorizationUrl": "https://a/auth", "tokenUrl": "https://a/token", "scopes": {}}}},
            "oidc": {"type": "openIdConnect", "openIdConnectUrl": "https://a/.well-known"}
        }});
        let b = import(&d, None).unwrap();
        assert_eq!(
            b.requests[0].draft.auth,
            AuthConfig::OAuth2 {
                grant: OAuth2Grant::AuthorizationCode,
                token_url: "https://a/token".into(),
                auth_url: "https://a/auth".into(),
                client_id: String::new(),
                client_secret: String::new(),
                scope: "read write".into(),
                redirect_port: 0,
                username: String::new(),
                password: String::new(),
                device_auth_url: String::new(),
                audience: String::new(),
                client_auth_in_body: false,
                use_id_token: false,
            }
        );
        d["paths"]["/x"]["get"]["security"] = json!([{"oidc": []}]);
        let b = import(&d, None).unwrap();
        assert_eq!(b.requests[0].draft.auth, AuthConfig::Inherit);
        assert_eq!(
            b.warnings[0].kind,
            WarningKind::UnsupportedAuth("openIdConnect".into())
        );
    }

    #[test]
    fn openapi_operation_params_override_path_level_and_same_security_inherits() {
        let mut d = doc(json!({"/a/{id}": {
            "parameters": [
                {"name": "id", "in": "path", "required": true, "example": "path-level"},
                {"name": "q", "in": "query", "example": "1"}
            ],
            "get": {
                "parameters": [{"name": "id", "in": "path", "required": true, "example": "op-level"}],
                "security": [{"k": []}]
            }
        }}));
        d["security"] = json!([{"k": []}]);
        d["components"] =
            json!({"securitySchemes": {"k": {"type": "apiKey", "in": "query", "name": "key"}}});
        let b = import(&d, None).unwrap();
        let r = &b.requests[0];
        assert_eq!(r.draft.path_params, vec![KeyValue::new("id", "op-level")]);
        // 没声明的路径占位符补空行
        let d = doc(json!({"/u/{uid}/x": {"get": {}}}));
        let undeclared = import(&d, None).unwrap();
        assert_eq!(
            undeclared.requests[0].draft.path_params,
            vec![KeyValue::new("uid", "")]
        );
        assert_eq!(r.draft.params.len(), 1);
        // 与全局一致的 operation security 不重复写在请求上
        assert_eq!(r.draft.auth, AuthConfig::Inherit);
        assert!(matches!(
            b.folders[0].config.auth,
            AuthConfig::ApiKey {
                location: ApiKeyLocation::Query,
                ..
            }
        ));
    }

    #[test]
    fn openapi_server_variables_use_defaults() {
        let mut d = doc(json!({}));
        d["servers"] = json!([{"url": "https://{region}.x.com:{port}/api/", "variables": {
            "region": {"default": "eu"}, "port": {"default": 8443}}}]);
        assert_eq!(server_url(&d), "https://eu.x.com:8443/api");
        assert_eq!(server_url(&doc(json!({}))), "");
    }

    #[test]
    fn openapi_unused_tags_get_no_folder_and_missing_paths_is_invalid() {
        let mut d = doc(json!({"/x": {"get": {"tags": ["b"]}}}));
        d["tags"] = json!([{"name": "a"}, {"name": "b"}]);
        let b = import(&d, None).unwrap();
        let names: Vec<&str> = b.folders.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(names, ["T", "b"]);
        assert!(matches!(
            import(&json!({"openapi": "3.0.0"}), None),
            Err(ImportError::Invalid(_))
        ));
    }
}
