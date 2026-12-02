//! Swagger 2.0 → OpenAPI 3 形状的转换，转完走同一套 OpenAPI 导入。
//!
//! 只转导入用得到的部分：服务器地址、definitions、参数（含 body / formData → requestBody）、
//! securityDefinitions。文档内引用改写到 OpenAPI 3 的位置。

use serde_json::{Map, Value, json};

pub fn to_openapi3(doc: &Value) -> Value {
    let mut out = Map::new();
    out.insert("openapi".into(), json!("3.0.3"));
    for key in ["info", "tags", "security"] {
        if let Some(v) = doc.get(key) {
            out.insert(key.into(), v.clone());
        }
    }
    let base_path = doc.get("basePath").and_then(Value::as_str).unwrap_or("");
    let server = match doc.get("host").and_then(Value::as_str) {
        Some(host) if !host.is_empty() => {
            let scheme = doc
                .get("schemes")
                .and_then(Value::as_array)
                .and_then(|s| s.first())
                .and_then(Value::as_str)
                .unwrap_or("https");
            format!("{scheme}://{host}{base_path}")
        }
        _ => base_path.to_string(),
    };
    if !server.is_empty() {
        out.insert("servers".into(), json!([{ "url": server }]));
    }
    let global_consumes = doc.get("consumes");
    let mut paths = Map::new();
    for (path, item) in doc
        .get("paths")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
    {
        let mut new_item = Map::new();
        let shared = item.get("parameters");
        if let Some(params) = shared {
            let (plain, _) = split_params(doc, params);
            new_item.insert("parameters".into(), Value::Array(plain));
        }
        for (key, op) in item.as_object().into_iter().flatten() {
            if key == "parameters" || !op.is_object() {
                continue;
            }
            let mut new_op = op.as_object().cloned().unwrap_or_default();
            let consumes = op.get("consumes").or(global_consumes);
            // path 级的 body / formData 参数也算进来
            let mut all = Vec::new();
            for list in [shared, op.get("parameters")].into_iter().flatten() {
                all.extend(list.as_array().cloned().unwrap_or_default());
            }
            let (_, body_params) = split_params(doc, &Value::Array(all));
            let (plain, _) = split_params(doc, op.get("parameters").unwrap_or(&json!([])));
            new_op.insert("parameters".into(), Value::Array(plain));
            if let Some(body) = request_body(&body_params, consumes) {
                new_op.insert("requestBody".into(), body);
            }
            new_op.remove("consumes");
            new_op.remove("produces");
            new_item.insert(key.clone(), Value::Object(new_op));
        }
        paths.insert(path.clone(), Value::Object(new_item));
    }
    out.insert("paths".into(), Value::Object(paths));
    let mut components = Map::new();
    if let Some(defs) = doc.get("definitions") {
        components.insert("schemas".into(), defs.clone());
    }
    if let Some(params) = doc.get("parameters").and_then(Value::as_object) {
        let converted: Map<String, Value> = params
            .iter()
            .filter(|(_, p)| !matches!(location(p), "body" | "formData"))
            .map(|(k, p)| (k.clone(), convert_param(p)))
            .collect();
        components.insert("parameters".into(), Value::Object(converted));
    }
    if let Some(defs) = doc.get("securityDefinitions").and_then(Value::as_object) {
        let schemes: Map<String, Value> = defs
            .iter()
            .map(|(k, d)| (k.clone(), convert_scheme(d)))
            .collect();
        components.insert("securitySchemes".into(), Value::Object(schemes));
    }
    out.insert("components".into(), Value::Object(components));
    let mut out = Value::Object(out);
    rewrite_refs(&mut out);
    out
}

fn location(p: &Value) -> &str {
    p.get("in").and_then(Value::as_str).unwrap_or("")
}

/// 解开对全局 `#/parameters/X` 的引用（body / formData 参数要看到原样才能转成 requestBody）。
fn deref_param<'a>(doc: &'a Value, p: &'a Value) -> &'a Value {
    match p.get("$ref").and_then(Value::as_str) {
        Some(r) => r
            .strip_prefix('#')
            .and_then(|ptr| doc.pointer(ptr))
            .unwrap_or(p),
        None => p,
    }
}

/// (普通参数 → OpenAPI 3 形状, body / formData 参数原样)。
fn split_params(doc: &Value, params: &Value) -> (Vec<Value>, Vec<Value>) {
    let mut plain = Vec::new();
    let mut body = Vec::new();
    for p in params.as_array().into_iter().flatten() {
        let resolved = deref_param(doc, p);
        match location(resolved) {
            "body" | "formData" => body.push(resolved.clone()),
            // 引用保留为引用（改写后指向 components.parameters），内联的就地转换
            _ if p.get("$ref").is_some() => plain.push(p.clone()),
            _ => plain.push(convert_param(p)),
        }
    }
    (plain, body)
}

/// Swagger 2 的参数把 type / format / items / enum / default 写在顶层，OpenAPI 3 挪进 schema。
fn convert_param(p: &Value) -> Value {
    let mut out = Map::new();
    let mut schema = Map::new();
    for (k, v) in p.as_object().into_iter().flatten() {
        match k.as_str() {
            "type" | "format" | "items" | "enum" | "default" | "minimum" | "maximum" => {
                schema.insert(k.clone(), v.clone());
            }
            "x-example" => {
                out.insert("example".into(), v.clone());
            }
            "collectionFormat" | "allowEmptyValue" => {}
            _ => {
                out.insert(k.clone(), v.clone());
            }
        }
    }
    if !schema.is_empty() {
        out.insert("schema".into(), Value::Object(schema));
    }
    Value::Object(out)
}

fn request_body(params: &[Value], consumes: Option<&Value>) -> Option<Value> {
    let consumes: Vec<&str> = consumes
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    if let Some(body) = params.iter().find(|p| location(p) == "body") {
        let media = consumes.first().copied().unwrap_or("application/json");
        let mut content = json!({ "schema": body.get("schema").cloned().unwrap_or(json!({})) });
        if let Some(example) = body
            .get("x-examples")
            .and_then(Value::as_object)
            .and_then(|m| m.values().next())
        {
            content["example"] = example.clone();
        }
        return Some(json!({ "content": { media: content } }));
    }
    let form: Vec<&Value> = params
        .iter()
        .filter(|p| location(p) == "formData")
        .collect();
    if form.is_empty() {
        return None;
    }
    let has_file = form
        .iter()
        .any(|p| p.get("type").and_then(Value::as_str) == Some("file"));
    let media = if has_file || consumes.contains(&"multipart/form-data") {
        "multipart/form-data"
    } else {
        "application/x-www-form-urlencoded"
    };
    let mut properties = Map::new();
    let mut required = Vec::new();
    for p in form {
        let name = p.get("name").and_then(Value::as_str).unwrap_or_default();
        if name.is_empty() {
            continue;
        }
        let mut schema = convert_param(p)
            .get("schema")
            .cloned()
            .unwrap_or(json!({ "type": "string" }));
        if schema.get("type").and_then(Value::as_str) == Some("file") {
            schema = json!({ "type": "string", "format": "binary" });
        }
        if let Some(example) = p.get("x-example") {
            schema["example"] = example.clone();
        }
        properties.insert(name.to_string(), schema);
        if p.get("required").and_then(Value::as_bool) == Some(true) {
            required.push(json!(name));
        }
    }
    Some(json!({ "content": { media: { "schema": {
        "type": "object",
        "properties": properties,
        "required": required,
    } } } }))
}

fn convert_scheme(d: &Value) -> Value {
    let kind = d.get("type").and_then(Value::as_str).unwrap_or("");
    match kind {
        "basic" => json!({ "type": "http", "scheme": "basic" }),
        "oauth2" => {
            let scopes = d.get("scopes").cloned().unwrap_or(json!({}));
            let token = d.get("tokenUrl").cloned().unwrap_or(json!(""));
            let auth = d.get("authorizationUrl").cloned().unwrap_or(json!(""));
            let flows = match d.get("flow").and_then(Value::as_str).unwrap_or("") {
                "application" => {
                    json!({ "clientCredentials": { "tokenUrl": token, "scopes": scopes } })
                }
                "accessCode" => json!({ "authorizationCode": {
                    "authorizationUrl": auth, "tokenUrl": token, "scopes": scopes } }),
                "password" => json!({ "password": { "tokenUrl": token, "scopes": scopes } }),
                _ => json!({ "implicit": { "authorizationUrl": auth, "scopes": scopes } }),
            };
            json!({ "type": "oauth2", "flows": flows })
        }
        _ => d.clone(),
    }
}

fn rewrite_refs(v: &mut Value) {
    match v {
        Value::Object(map) => {
            for (k, child) in map.iter_mut() {
                if k == "$ref"
                    && let Value::String(s) = child
                {
                    if let Some(rest) = s.strip_prefix("#/definitions/") {
                        *s = format!("#/components/schemas/{rest}");
                    } else if let Some(rest) = s.strip_prefix("#/parameters/") {
                        *s = format!("#/components/parameters/{rest}");
                    }
                } else {
                    rewrite_refs(child);
                }
            }
        }
        Value::Array(items) => items.iter_mut().for_each(rewrite_refs),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::import::bundle::{ImportBundle, detect};
    use crate::import::openapi::import;
    use crate::model::{ApiKeyLocation, AuthConfig, BodyKind, FormField, KeyValue, OAuth2Grant};

    fn swagger() -> ImportBundle {
        let (_, v) = detect(include_str!(
            "../../../tests/fixtures/petstore_swagger2.yaml"
        ))
        .unwrap();
        import(&to_openapi3(&v), Some("/s.yaml")).unwrap()
    }

    fn by_op<'a>(b: &'a ImportBundle, id: &str) -> &'a crate::model::SavedRequest {
        b.requests
            .iter()
            .find(|r| r.source.as_ref().and_then(|s| s.operation_id.as_deref()) == Some(id))
            .unwrap()
    }

    #[test]
    fn swagger2_petstore_fixture() {
        let b = swagger();
        assert_eq!(b.folders[0].name, "Swagger Petstore");
        assert_eq!(
            b.folders[0].config.base_url,
            "https://petstore.example.com/v2"
        );
        assert_eq!(b.requests.len(), 4);
        let find = by_op(&b, "findPets");
        assert_eq!(
            find.draft.params,
            vec![KeyValue {
                enabled: false,
                ..KeyValue::new("status", "pending")
            }]
        );
        // 全局参数引用
        assert_eq!(find.draft.headers[0].key, "X-Trace");
    }

    #[test]
    fn swagger2_body_and_form_params() {
        let b = swagger();
        let BodyKind::Raw { text, .. } = &by_op(&b, "addPet").draft.body else {
            panic!()
        };
        let v: Value = serde_json::from_str(text).unwrap();
        assert_eq!(v["name"], "doggie");
        assert_eq!(v["category"], json!({"id": 0}));
        assert_eq!(
            by_op(&b, "updatePetWithForm").draft.body,
            BodyKind::FormUrlEncoded {
                fields: vec![KeyValue::new("name", "rex"), KeyValue::new("status", "")]
            }
        );
        assert_eq!(
            by_op(&b, "uploadFile").draft.body,
            BodyKind::FormData {
                fields: vec![
                    FormField::text("additionalMetadata", ""),
                    FormField::file("file", Default::default())
                ]
            }
        );
        assert_eq!(by_op(&b, "uploadFile").draft.path_params[0].key, "petId");
    }

    #[test]
    fn swagger2_security() {
        let b = swagger();
        assert_eq!(
            b.folders[0].config.auth,
            AuthConfig::ApiKey {
                key: "api_key".into(),
                value: "{{api_key}}".into(),
                location: ApiKeyLocation::Header
            }
        );
        assert!(matches!(
            &by_op(&b, "addPet").draft.auth,
            AuthConfig::OAuth2 { grant: OAuth2Grant::ClientCredentials, token_url, scope, .. }
                if token_url == "https://petstore.example.com/oauth/token" && scope == "write:pets"
        ));
        assert_eq!(
            by_op(&b, "uploadFile").draft.auth,
            AuthConfig::Basic {
                username: String::new(),
                password: String::new()
            }
        );
    }
}
