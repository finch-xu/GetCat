//! 导出为 Postman Collection v2.1。
//!
//! 结构原样保留：文件夹 → item-group，文件夹鉴权 → item-group 的 `auth`，文件夹变量 →
//! `variable`。Postman 没有对应物的 GetCat 配置按「发出去的请求一样」的原则就地展开：
//! 文件夹 base URL 拼进相对 URL、文件夹请求头并进每个请求。前后置操作没有对应物（Postman
//! 用脚本），不导出，位置列在 [`PostmanExport::ops_skipped`] 里。

use serde_json::{Value, json};

use crate::folders::effective::{compose, inherited_auth};
use crate::folders::{Collections, FolderConfig};
use crate::import::postman::brace_to_colon;
use crate::model::{
    ApiKeyLocation, AuthConfig, BodyKind, FormValue, KeyValue, OAuth2Grant, RawFormat,
    ResponseExample, SavedRequest, ScriptSlot, Ulid, Variable, VariableSets,
};

pub const SCHEMA_V21: &str = "https://schema.getpostman.com/json/collection/v2.1.0/collection.json";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PostmanExport {
    pub json: String,
    /// 有前后置操作没导出的位置（「文件夹 / 请求」路径）。
    pub ops_skipped: Vec<String>,
}

/// 导出 `root` 文件夹及其子树。`root` 不存在时返回 None。
pub fn render(
    tree: &Collections,
    root: Ulid,
    requests: &[SavedRequest],
    vars: &VariableSets,
) -> Option<PostmanExport> {
    let folder = tree.get(root)?;
    let mut cx = Cx {
        tree,
        requests,
        vars,
        ops_skipped: Vec::new(),
    };
    let chain = tree.chain(Some(root));
    // 导出的是子文件夹时，上层的鉴权与变量也要带上，导出的集合单独用时才和在 GetCat 里一样
    let configs = tree.config_chain(Some(root));
    let auth = match &folder.config.auth {
        AuthConfig::Inherit => inherited_auth(&configs)
            .map(|(_, a)| a.clone())
            .unwrap_or(AuthConfig::Inherit),
        own => own.clone(),
    };
    let mut collection_vars: Vec<Variable> = Vec::new();
    for id in &chain {
        for v in vars.folder_vars(*id) {
            collection_vars.retain(|e| e.key != v.key);
            collection_vars.push(v.clone());
        }
    }
    let ancestors_have_ops = configs.iter().any(|(_, c)| has_ops(c));
    if ancestors_have_ops {
        cx.ops_skipped.push(tree.path_label(root));
    }
    let mut info = json!({
        "_postman_id": uuid::Uuid::new_v4().to_string(),
        "name": folder.name,
        "schema": SCHEMA_V21,
    });
    if !folder.config.description.is_empty() {
        info["description"] = json!(folder.config.description);
    }
    let mut out = json!({
        "info": info,
        "item": cx.items(root, &folder.name),
    });
    if let Some(auth) = auth_json(&auth) {
        out["auth"] = auth;
    }
    if !collection_vars.is_empty() {
        out["variable"] = variables_json(&collection_vars);
    }
    let root_pre = combine_folder_scripts(&configs, |c| &c.pre_script);
    let root_post = combine_folder_scripts(&configs, |c| &c.post_script);
    if let Some(events) = events_json(&root_pre, &root_post) {
        out["event"] = events;
    }
    Some(PostmanExport {
        json: serde_json::to_string_pretty(&out).unwrap_or_default(),
        ops_skipped: cx.ops_skipped,
    })
}

struct Cx<'a> {
    tree: &'a Collections,
    requests: &'a [SavedRequest],
    vars: &'a VariableSets,
    ops_skipped: Vec<String>,
}

impl Cx<'_> {
    fn items(&mut self, folder: Ulid, location: &str) -> Value {
        let mut items = Vec::new();
        for child in self.tree.children(Some(folder)) {
            let location = format!("{location} / {}", child.name);
            if has_ops(&child.config) {
                self.ops_skipped.push(location.clone());
            }
            let mut item = json!({
                "name": child.name,
                "item": self.items(child.id, &location),
            });
            if !child.config.description.is_empty() {
                item["description"] = json!(child.config.description);
            }
            if let Some(auth) = auth_json(&child.config.auth) {
                item["auth"] = auth;
            }
            let vars = self.vars.folder_vars(child.id);
            if !vars.is_empty() {
                item["variable"] = variables_json(vars);
            }
            if let Some(events) = events_json(&child.config.pre_script, &child.config.post_script) {
                item["event"] = events;
            }
            items.push(item);
        }
        let mut own: Vec<&SavedRequest> = self
            .requests
            .iter()
            .filter(|r| r.folder == Some(folder))
            .collect();
        own.sort_by_key(|r| r.name.to_lowercase());
        for request in own {
            let location = format!("{location} / {}", request.name);
            items.push(self.request(request, &location));
        }
        Value::Array(items)
    }

    fn request(&mut self, request: &SavedRequest, location: &str) -> Value {
        if !request.draft.pre_ops.is_empty() || !request.draft.post_ops.is_empty() {
            self.ops_skipped.push(location.to_string());
        }
        let configs = self.tree.config_chain(request.folder);
        // 只借 compose 展开 base URL 与请求头；鉴权保持「继承」，由 Postman 自己沿父级继承
        let own_auth = request.draft.auth.clone();
        let (effective, _) = compose(request.draft.clone(), &configs);
        let draft = &effective;
        let mut req = json!({
            "method": draft.method.as_str(),
            "header": rows_json(&draft.headers),
            "url": url_json(&draft.url, &draft.params, &draft.path_params),
        });
        if !draft.description.is_empty() {
            req["description"] = json!(draft.description);
        }
        if let Some(body) = body_json(&draft.body) {
            req["body"] = body;
        }
        if let Some(auth) = auth_json(&own_auth) {
            req["auth"] = auth;
        }
        let mut item = json!({ "name": request.name, "request": req });
        if let Some(events) = events_json(&request.draft.pre_script, &request.draft.post_script) {
            item["event"] = events;
        }
        if let Some(responses) = responses_json(&request.examples) {
            item["response"] = responses;
        }
        item
    }
}

fn has_ops(config: &FolderConfig) -> bool {
    !config.pre_ops.is_empty() || !config.post_ops.is_empty()
}

fn combine_folder_scripts(
    configs: &[(Ulid, &FolderConfig)],
    pick: impl Fn(&FolderConfig) -> &ScriptSlot,
) -> ScriptSlot {
    let mut parts = Vec::new();
    let mut any_enabled = false;
    for (_, cfg) in configs {
        let slot = pick(cfg);
        if !slot.is_empty() {
            parts.push(slot.code.as_str());
            if slot.enabled {
                any_enabled = true;
            }
        }
    }
    if parts.is_empty() {
        ScriptSlot::default()
    } else {
        ScriptSlot {
            enabled: any_enabled,
            code: parts.join("\n"),
        }
    }
}

fn events_json(pre: &ScriptSlot, post: &ScriptSlot) -> Option<Value> {
    let mut events = Vec::new();
    for (listen, slot) in [("prerequest", pre), ("test", post)] {
        if slot.is_empty() {
            continue;
        }
        let exec: Vec<&str> = slot.code.lines().collect();
        let mut ev = json!({
            "listen": listen,
            "script": {
                "type": "text/javascript",
                "exec": exec,
            },
        });
        if !slot.enabled {
            ev["disabled"] = json!(true);
        }
        events.push(ev);
    }
    (!events.is_empty()).then_some(Value::Array(events))
}

fn responses_json(examples: &[ResponseExample]) -> Option<Value> {
    if examples.is_empty() {
        return None;
    }
    let arr: Vec<Value> = examples
        .iter()
        .map(|ex| {
            let mut obj = json!({
                "name": ex.name,
                "status": ex.status_text,
                "code": ex.status,
                "body": ex.body,
            });
            if !ex.headers.is_empty() {
                obj["header"] = Value::Array(
                    ex.headers
                        .iter()
                        .map(|(k, v)| json!({ "key": k, "value": v }))
                        .collect(),
                );
            }
            obj
        })
        .collect();
    Some(Value::Array(arr))
}

fn rows_json(rows: &[KeyValue]) -> Value {
    Value::Array(
        rows.iter()
            .map(|r| {
                let mut row = json!({ "key": r.key, "value": r.value, "type": "text" });
                if !r.enabled {
                    row["disabled"] = json!(true);
                }
                if !r.description.is_empty() {
                    row["description"] = json!(r.description);
                }
                row
            })
            .collect(),
    )
}

fn variables_json(vars: &[Variable]) -> Value {
    Value::Array(
        vars.iter()
            .map(|v| {
                let mut row = json!({
                    "key": v.key,
                    "value": v.value,
                    "type": if v.secret { "secret" } else { "string" },
                });
                if !v.enabled {
                    row["disabled"] = json!(true);
                }
                if !v.description.is_empty() {
                    row["description"] = json!(v.description);
                }
                row
            })
            .collect(),
    )
}

fn url_json(url: &str, params: &[KeyValue], path_params: &[KeyValue]) -> Value {
    let base = brace_to_colon(url.trim());
    let enabled: Vec<String> = params
        .iter()
        .filter(|p| p.enabled && !p.key.is_empty())
        .map(|p| format!("{}={}", p.key, p.value))
        .collect();
    let raw = if enabled.is_empty() {
        base.clone()
    } else {
        format!("{base}?{}", enabled.join("&"))
    };
    let (protocol, rest) = match base.split_once("://") {
        Some((p, r)) => (Some(p.to_string()), r.to_string()),
        None => (None, base.clone()),
    };
    let (host, path) = match rest.split_once('/') {
        Some((h, p)) => (h.to_string(), p.to_string()),
        None => (rest, String::new()),
    };
    let (host, port) = match host.rsplit_once(':') {
        Some((h, p)) if !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()) => {
            (h.to_string(), Some(p.to_string()))
        }
        _ => (host, None),
    };
    let mut out = json!({
        "raw": raw,
        "host": host.split('.').collect::<Vec<_>>(),
        "path": path.split('/').filter(|s| !s.is_empty()).collect::<Vec<_>>(),
    });
    if let Some(protocol) = protocol {
        out["protocol"] = json!(protocol);
    }
    if let Some(port) = port {
        out["port"] = json!(port);
    }
    if !params.is_empty() {
        out["query"] = rows_json(params);
    }
    if !path_params.is_empty() {
        out["variable"] = rows_json(path_params);
    }
    out
}

fn body_json(body: &BodyKind) -> Option<Value> {
    Some(match body {
        BodyKind::None => return None,
        BodyKind::Raw { format, text } => json!({
            "mode": "raw",
            "raw": text,
            "options": { "raw": { "language": match format {
                RawFormat::Json => "json",
                RawFormat::Xml => "xml",
                RawFormat::Text => "text",
            } } },
        }),
        BodyKind::FormUrlEncoded { fields } => json!({
            "mode": "urlencoded",
            "urlencoded": rows_json(fields),
        }),
        BodyKind::FormData { fields } => json!({
            "mode": "formdata",
            "formdata": fields.iter().map(|f| {
                let mut row = match &f.value {
                    FormValue::Text { value } => json!({ "key": f.key, "value": value, "type": "text" }),
                    FormValue::File { path, content_type } => {
                        let mut row = json!({ "key": f.key, "src": path.to_string_lossy(), "type": "file" });
                        if let Some(ct) = content_type {
                            row["contentType"] = json!(ct);
                        }
                        row
                    }
                };
                if !f.enabled {
                    row["disabled"] = json!(true);
                }
                if !f.description.is_empty() {
                    row["description"] = json!(f.description);
                }
                row
            }).collect::<Vec<_>>(),
        }),
        BodyKind::Binary { path, .. } => json!({
            "mode": "file",
            "file": { "src": path.to_string_lossy() },
        }),
        BodyKind::GraphQl {
            query,
            variables,
            operation_name,
        } => {
            let mut gql = json!({ "query": query, "variables": variables });
            if !operation_name.is_empty() {
                gql["operationName"] = json!(operation_name);
            }
            json!({
                "mode": "graphql",
                "graphql": gql,
            })
        }
    })
}

/// v2.1 的数组形式：`{type, <type>: [{key, value, type: "string"}]}`。继承不写（Postman 默认就是继承）。
fn auth_json(auth: &AuthConfig) -> Option<Value> {
    let (kind, params): (&str, Vec<(&str, String)>) = match auth {
        AuthConfig::Inherit => return None,
        AuthConfig::None => return Some(json!({ "type": "noauth" })),
        AuthConfig::Bearer { token } => ("bearer", vec![("token", token.clone())]),
        AuthConfig::Basic { username, password } => (
            "basic",
            vec![
                ("username", username.clone()),
                ("password", password.clone()),
            ],
        ),
        AuthConfig::Digest { username, password } => (
            "digest",
            vec![
                ("username", username.clone()),
                ("password", password.clone()),
            ],
        ),
        AuthConfig::ApiKey {
            key,
            value,
            location,
        } => (
            "apikey",
            vec![
                ("key", key.clone()),
                ("value", value.clone()),
                (
                    "in",
                    match location {
                        ApiKeyLocation::Header => "header",
                        ApiKeyLocation::Query => "query",
                        ApiKeyLocation::Cookie => "cookie",
                    }
                    .to_string(),
                ),
            ],
        ),
        AuthConfig::AwsSigV4 {
            access_key,
            secret_key,
            session_token,
            region,
            service,
        } => (
            "awsv4",
            vec![
                ("accessKey", access_key.clone()),
                ("secretKey", secret_key.clone()),
                ("sessionToken", session_token.clone()),
                ("region", region.clone()),
                ("service", service.clone()),
            ],
        ),
        AuthConfig::OAuth2 {
            grant,
            token_url,
            auth_url,
            client_id,
            client_secret,
            scope,
            ..
        } => (
            "oauth2",
            vec![
                (
                    "grant_type",
                    match grant {
                        OAuth2Grant::ClientCredentials => "client_credentials",
                        OAuth2Grant::AuthorizationCode => "authorization_code_with_pkce",
                        OAuth2Grant::Password => "password_credentials",
                        OAuth2Grant::DeviceCode => "device_code",
                    }
                    .to_string(),
                ),
                ("accessTokenUrl", token_url.clone()),
                ("authUrl", auth_url.clone()),
                ("clientId", client_id.clone()),
                ("clientSecret", client_secret.clone()),
                ("scope", scope.clone()),
            ],
        ),
        AuthConfig::JwtBearer {
            algorithm,
            secret,
            secret_base64,
            payload,
            header_prefix,
        } => (
            "jwt",
            vec![
                ("algorithm", algorithm.as_str().to_string()),
                ("secret", secret.clone()),
                ("isSecretBase64Encoded", secret_base64.to_string()),
                ("payload", payload.clone()),
                ("headerPrefix", header_prefix.clone()),
            ],
        ),
    };
    let rows: Vec<Value> = params
        .into_iter()
        .map(|(k, v)| json!({ "key": k, "value": v, "type": "string" }))
        .collect();
    Some(json!({ "type": kind, kind: rows }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::folders::Folder;
    use crate::import::bundle::{ImportBundle, detect};
    use crate::import::postman;
    use crate::model::{Method, PreOp, PreOpKind, RequestDraft, VarScope, Variable};

    /// 把导入结果装成「工作区里已有的数据」。
    fn workspace(b: &ImportBundle) -> (Collections, Vec<SavedRequest>, VariableSets) {
        let tree = Collections {
            folders: b.folders.clone(),
        };
        let vars = VariableSets {
            folders: b.folder_vars.clone(),
            ..Default::default()
        };
        (tree, b.requests.clone(), vars)
    }

    fn import_text(text: &str) -> ImportBundle {
        let (_, v) = detect(text).unwrap();
        postman::import(&v, None).unwrap()
    }

    /// 比较用：去掉 id / 时间 / 来源，文件夹换成路径名。
    fn shape(b: &ImportBundle) -> Vec<String> {
        let tree = Collections {
            folders: b.folders.clone(),
        };
        let mut out: Vec<String> = b
            .folders
            .iter()
            .map(|f| {
                format!(
                    "folder {} auth={:?} vars={:?}",
                    tree.path_label(f.id),
                    f.config.auth,
                    b.folder_vars.get(&f.id)
                )
            })
            .collect();
        for r in &b.requests {
            out.push(format!(
                "request {} / {} {:?}",
                tree.path_label(r.folder.unwrap()),
                r.name,
                r.draft
            ));
        }
        out.sort();
        out
    }

    #[test]
    fn graphql_body_exports_as_graphql_mode() {
        let v = body_json(&BodyKind::GraphQl {
            query: "{ me { id } }".into(),
            variables: "{\"a\":1}".into(),
            operation_name: String::new(),
        })
        .unwrap();
        assert_eq!(v["mode"], "graphql");
        assert_eq!(v["graphql"]["query"], "{ me { id } }");
        assert_eq!(v["graphql"]["variables"], "{\"a\":1}");
    }

    #[test]
    fn postman_export_round_trips_through_import() {
        let original = import_text(include_str!("../../tests/fixtures/postman_sample.json"));
        let (tree, requests, vars) = workspace(&original);
        let exported = render(&tree, original.folders[0].id, &requests, &vars).unwrap();
        assert!(exported.ops_skipped.is_empty());
        let back = import_text(&exported.json);
        assert_eq!(shape(&back), shape(&original));
        let v: Value = serde_json::from_str(&exported.json).unwrap();
        assert_eq!(v["info"]["schema"], SCHEMA_V21);
        let get_user = &v["item"][1]["item"][0];
        assert_eq!(get_user["name"], "Get user");
        assert_eq!(
            get_user["request"]["url"]["raw"],
            "{{baseUrl}}/users/:userId"
        );
        assert_eq!(
            get_user["request"]["url"]["path"],
            json!(["users", ":userId"])
        );
    }

    #[test]
    fn postman_export_inlines_base_url_and_folder_headers() {
        let mut root = Folder::new("API", None);
        root.config.base_url = "https://api.example.com/".into();
        root.config.headers = vec![
            KeyValue::new("X-Team", "core"),
            KeyValue::new("Accept", "*/*"),
        ];
        let tree = Collections {
            folders: vec![root.clone()],
        };
        let mut req = SavedRequest::new(
            "list",
            RequestDraft {
                method: Method::Get,
                url: "/items".into(),
                headers: vec![KeyValue::new("Accept", "application/json")],
                params: vec![KeyValue::new("q", "a")],
                ..Default::default()
            },
        );
        req.folder = Some(root.id);
        let out = render(&tree, root.id, &[req], &VariableSets::default()).unwrap();
        let v: Value = serde_json::from_str(&out.json).unwrap();
        let r = &v["item"][0]["request"];
        assert_eq!(r["url"]["raw"], "https://api.example.com/items?q=a");
        assert_eq!(r["url"]["protocol"], "https");
        assert_eq!(r["url"]["host"], json!(["api", "example", "com"]));
        let headers: Vec<(String, String)> = r["header"]
            .as_array()
            .unwrap()
            .iter()
            .map(|h| {
                (
                    h["key"].as_str().unwrap().into(),
                    h["value"].as_str().unwrap().into(),
                )
            })
            .collect();
        assert_eq!(
            headers,
            vec![
                ("X-Team".to_string(), "core".to_string()),
                ("Accept".to_string(), "application/json".to_string())
            ]
        );
        // 请求自己是继承：不写 auth，让 Postman 沿父级继承
        assert!(r.get("auth").is_none());
    }

    #[test]
    fn postman_export_of_subfolder_carries_ancestor_auth_and_vars() {
        let mut top = Folder::new("Top", None);
        top.config.auth = AuthConfig::Bearer {
            token: "{{t}}".into(),
        };
        let sub = Folder::new("Sub", Some(top.id));
        let tree = Collections {
            folders: vec![top.clone(), sub.clone()],
        };
        let mut vars = VariableSets::default();
        vars.folders.insert(
            top.id,
            vec![Variable::new("t", "1"), Variable::new("x", "top")],
        );
        vars.folders.insert(sub.id, vec![Variable::new("x", "sub")]);
        let out = render(&tree, sub.id, &[], &vars).unwrap();
        let v: Value = serde_json::from_str(&out.json).unwrap();
        assert_eq!(v["info"]["name"], "Sub");
        assert_eq!(v["auth"]["type"], "bearer");
        assert_eq!(v["auth"]["bearer"][0]["value"], "{{t}}");
        let names: Vec<(&str, &str)> = v["variable"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| (r["key"].as_str().unwrap(), r["value"].as_str().unwrap()))
            .collect();
        assert_eq!(names, [("t", "1"), ("x", "sub")]);
    }

    #[test]
    fn postman_export_warns_on_ops() {
        let mut root = Folder::new("API", None);
        let child = Folder::new("Child", Some(root.id));
        root.config.pre_ops = vec![PreOp {
            enabled: true,
            kind: PreOpKind::SetVariable {
                scope: VarScope::Global,
                key: "a".into(),
                value: "1".into(),
            },
        }];
        let mut req = SavedRequest::new("r", RequestDraft::default());
        req.folder = Some(child.id);
        req.draft.pre_ops = root.config.pre_ops.clone();
        let tree = Collections {
            folders: vec![root.clone(), child],
        };
        let out = render(&tree, root.id, &[req], &VariableSets::default()).unwrap();
        assert_eq!(out.ops_skipped, ["API", "API / Child / r"]);
        assert!(render(&tree, Ulid::generate(), &[], &VariableSets::default()).is_none());
    }

    #[test]
    fn postman_description_and_response_examples_round_trip() {
        let mut root = Folder::new("Store API", None);
        root.config.description = "Root collection **Markdown** docs.".into();
        let mut sub = Folder::new("Items", Some(root.id));
        sub.config.description = "Item catalog operations.".into();

        let mut req = SavedRequest::new(
            "Get Item",
            RequestDraft {
                method: Method::Get,
                url: "https://store.test/items/{id}".into(),
                path_params: vec![KeyValue::new("id", "9")],
                description: "Fetches one item by ID.".into(),
                ..Default::default()
            },
        );
        req.folder = Some(sub.id);
        req.examples = vec![
            ResponseExample {
                id: Ulid::generate(),
                name: "Item Found".into(),
                status: 200,
                status_text: "OK".into(),
                headers: vec![
                    ("Content-Type".into(), "application/json".into()),
                    ("X-Cache".into(), "HIT".into()),
                ],
                body: r#"{"id":9,"name":"Mug"}"#.into(),
                created_at: 0,
            },
            ResponseExample {
                id: Ulid::generate(),
                name: "Missing Item".into(),
                status: 404,
                status_text: "Not Found".into(),
                headers: vec![("Content-Type".into(), "application/json".into())],
                body: r#"{"error":"not_found"}"#.into(),
                created_at: 0,
            },
        ];

        let tree = Collections {
            folders: vec![root.clone(), sub.clone()],
        };
        let exported = render(&tree, root.id, &[req.clone()], &VariableSets::default()).unwrap();
        let v: Value = serde_json::from_str(&exported.json).unwrap();
        assert_eq!(
            v["info"]["description"],
            "Root collection **Markdown** docs."
        );
        assert_eq!(v["item"][0]["description"], "Item catalog operations.");
        assert_eq!(
            v["item"][0]["item"][0]["request"]["description"],
            "Fetches one item by ID."
        );
        assert_eq!(
            v["item"][0]["item"][0]["response"]
                .as_array()
                .unwrap()
                .len(),
            2
        );

        let reimported = import_text(&exported.json);
        assert_eq!(
            reimported.folders[0].config.description,
            "Root collection **Markdown** docs."
        );
        assert_eq!(
            reimported.folders[1].config.description,
            "Item catalog operations."
        );
        let back = &reimported.requests[0];
        assert_eq!(back.draft.description, "Fetches one item by ID.");
        assert_eq!(back.examples.len(), 2);
        assert_eq!(back.examples[0].name, "Item Found");
        assert_eq!(back.examples[0].status, 200);
        assert_eq!(back.examples[0].status_text, "OK");
        assert_eq!(back.examples[0].headers, req.examples[0].headers);
        assert_eq!(back.examples[0].body, req.examples[0].body);
        assert_eq!(back.examples[1].status, 404);
        assert_eq!(back.examples[1].body, req.examples[1].body);
    }
}
