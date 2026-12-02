//! 由 JSON Schema（OpenAPI 3.0 / 3.1 子集）生成示例值，作为导入请求的默认请求体与参数值。
//!
//! 优先用规范里写好的 example / default / enum；没有时按类型造一个看得出形状的值。
//! `$ref` 只解析文档内（`#/...`）的；同一个 ref 在递归栈上再次出现即视为环，
//! 数组给空、属性省略，保证有限输出。

use serde_json::{Map, Value, json};

/// 递归深度上限：再深的结构不展开，避免病态规范生成巨大的示例。
const MAX_DEPTH: usize = 8;

pub fn sample(schema: &Value, root: &Value) -> Value {
    let mut stack = Vec::new();
    generate(schema, root, &mut stack, 0).unwrap_or(Value::Null)
}

/// 规范里直接写好的示例：example、examples（3.1 是数组）、default、const、enum 首项。
pub fn literal_example(schema: &Value) -> Option<Value> {
    if let Some(v) = schema.get("example") {
        return Some(v.clone());
    }
    if let Some(v) = schema
        .get("examples")
        .and_then(Value::as_array)
        .and_then(|a| a.first())
    {
        return Some(v.clone());
    }
    for key in ["default", "const"] {
        if let Some(v) = schema.get(key) {
            return Some(v.clone());
        }
    }
    schema
        .get("enum")
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .cloned()
}

/// 解析文档内引用 `#/a/b`；外部引用返回 None。
pub fn resolve<'a>(reference: &str, root: &'a Value) -> Option<&'a Value> {
    let pointer = reference.strip_prefix('#')?;
    root.pointer(pointer)
}

/// None = 环或超深，调用方决定省略还是给空。
fn generate(schema: &Value, root: &Value, stack: &mut Vec<String>, depth: usize) -> Option<Value> {
    if depth > MAX_DEPTH {
        return None;
    }
    if let Some(reference) = schema.get("$ref").and_then(Value::as_str) {
        if stack.iter().any(|r| r == reference) {
            return None;
        }
        let target = resolve(reference, root)?;
        stack.push(reference.to_string());
        let out = generate(target, root, stack, depth + 1);
        stack.pop();
        return out;
    }
    if let Some(v) = literal_example(schema) {
        return Some(v);
    }
    if let Some(parts) = schema.get("allOf").and_then(Value::as_array) {
        let mut merged = Map::new();
        let mut other = None;
        for part in parts {
            match generate(part, root, stack, depth + 1) {
                Some(Value::Object(map)) => merged.extend(map),
                Some(v) => other = Some(v),
                None => {}
            }
        }
        return Some(if merged.is_empty() {
            other.unwrap_or(Value::Null)
        } else {
            Value::Object(merged)
        });
    }
    for key in ["oneOf", "anyOf"] {
        if let Some(first) = schema
            .get(key)
            .and_then(Value::as_array)
            .and_then(|a| a.first())
        {
            return generate(first, root, stack, depth + 1);
        }
    }
    let kind = schema_type(schema);
    Some(match kind.as_deref() {
        Some("object") => {
            let mut map = Map::new();
            if let Some(props) = schema.get("properties").and_then(Value::as_object) {
                for (name, prop) in props {
                    if let Some(v) = generate(prop, root, stack, depth + 1) {
                        map.insert(name.clone(), v);
                    }
                }
            }
            Value::Object(map)
        }
        Some("array") => {
            let item = schema
                .get("items")
                .and_then(|items| generate(items, root, stack, depth + 1));
            Value::Array(item.into_iter().collect())
        }
        Some("string") => json!(string_sample(
            schema.get("format").and_then(Value::as_str).unwrap_or("")
        )),
        Some("integer") => schema.get("minimum").cloned().unwrap_or(json!(0)),
        Some("number") => schema.get("minimum").cloned().unwrap_or(json!(0.0)),
        Some("boolean") => json!(true),
        _ => Value::Null,
    })
}

/// 类型：显式 `type`（3.1 可以是数组，取第一个非 null），否则由 properties / items 推断。
pub fn schema_type(schema: &Value) -> Option<String> {
    match schema.get("type") {
        Some(Value::String(s)) => return Some(s.clone()),
        Some(Value::Array(types)) => {
            if let Some(t) = types
                .iter()
                .filter_map(Value::as_str)
                .find(|t| *t != "null")
            {
                return Some(t.to_string());
            }
        }
        _ => {}
    }
    if schema.get("properties").is_some() {
        Some("object".into())
    } else if schema.get("items").is_some() {
        Some("array".into())
    } else {
        None
    }
}

fn string_sample(format: &str) -> &'static str {
    match format {
        "date-time" => "2024-01-01T00:00:00Z",
        "date" => "2024-01-01",
        "time" => "00:00:00",
        "email" => "user@example.com",
        "uuid" => "00000000-0000-0000-0000-000000000000",
        "uri" | "url" => "https://example.com",
        "hostname" => "example.com",
        "ipv4" => "127.0.0.1",
        "ipv6" => "::1",
        "binary" | "byte" => "",
        _ => "string",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sample_prefers_example() {
        let root = json!({});
        assert_eq!(
            sample(&json!({"type": "string", "example": "rex"}), &root),
            "rex"
        );
        assert_eq!(sample(&json!({"type": "integer", "default": 7}), &root), 7);
        assert_eq!(
            sample(
                &json!({"type": "string", "enum": ["available", "sold"]}),
                &root
            ),
            "available"
        );
        assert_eq!(sample(&json!({"examples": [3, 4]}), &root), 3);
        // 对象级 example 整体优先，不再逐个属性生成
        assert_eq!(
            sample(
                &json!({"type": "object", "example": {"a": 1}, "properties": {"b": {"type": "string"}}}),
                &root
            ),
            json!({"a": 1})
        );
    }

    #[test]
    fn sample_resolves_refs_and_breaks_cycles() {
        let root = json!({"components": {"schemas": {
            "Pet": {"type": "object", "properties": {
                "id": {"type": "integer", "format": "int64"},
                "name": {"type": "string", "example": "doggie"},
                "tags": {"type": "array", "items": {"$ref": "#/components/schemas/Tag"}},
                "parent": {"$ref": "#/components/schemas/Pet"},
                "children": {"type": "array", "items": {"$ref": "#/components/schemas/Pet"}}
            }},
            "Tag": {"type": "object", "properties": {"name": {"type": "string"}}}
        }}});
        let v = sample(&json!({"$ref": "#/components/schemas/Pet"}), &root);
        assert_eq!(
            v,
            json!({"id": 0, "name": "doggie", "tags": [{"name": "string"}], "children": []})
        );
        // 外部引用不解析
        assert_eq!(
            sample(&json!({"$ref": "other.yaml#/X"}), &root),
            Value::Null
        );
    }

    #[test]
    fn sample_all_of_merges_and_one_of_takes_first() {
        let root = json!({"definitions": {"Base": {"properties": {"id": {"type": "integer"}}}}});
        let v = sample(
            &json!({"allOf": [
                {"$ref": "#/definitions/Base"},
                {"type": "object", "properties": {"extra": {"type": "boolean"}}}
            ]}),
            &root,
        );
        assert_eq!(v, json!({"id": 0, "extra": true}));
        let v = sample(
            &json!({"oneOf": [{"type": "string"}, {"type": "integer"}]}),
            &root,
        );
        assert_eq!(v, "string");
    }

    #[test]
    fn sample_formats() {
        let root = json!({});
        let s = |f: &str| sample(&json!({"type": "string", "format": f}), &root);
        assert_eq!(s("date-time"), "2024-01-01T00:00:00Z");
        assert_eq!(s("email"), "user@example.com");
        assert_eq!(s("uuid"), "00000000-0000-0000-0000-000000000000");
        assert_eq!(sample(&json!({"type": "integer", "minimum": 5}), &root), 5);
        assert_eq!(sample(&json!({"type": "number"}), &root), 0.0);
    }

    #[test]
    fn sample_31_type_arrays_and_inference() {
        let root = json!({});
        assert_eq!(
            sample(&json!({"type": ["null", "string"]}), &root),
            "string"
        );
        assert_eq!(
            sample(&json!({"properties": {"a": {"type": "boolean"}}}), &root),
            json!({"a": true})
        );
        assert_eq!(
            sample(&json!({"items": {"type": "integer"}}), &root),
            json!([0])
        );
    }

    #[test]
    fn sample_depth_is_bounded() {
        // 不经 ref 的深层嵌套：超过上限的层省略
        let mut schema = json!({"type": "string"});
        for _ in 0..20 {
            schema = json!({"type": "object", "properties": {"n": schema}});
        }
        let text = sample(&schema, &json!({})).to_string();
        assert!(text.matches("\"n\"").count() <= MAX_DEPTH + 1, "{text}");
    }
}
