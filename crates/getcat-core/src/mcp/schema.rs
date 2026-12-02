//! 工具入参 JSON Schema → 表单字段，以及表单值 → 调用参数。
//!
//! 只认顶层 `properties` 的常见类型；嵌套对象、数组、组合（anyOf 等）一律退回 JSON 文本框，
//! 由用户直接写 JSON——表单是便利，不是完整的 schema 编辑器。

use serde_json::{Map, Value};

#[derive(Debug, Clone, PartialEq)]
pub enum FieldKind {
    String,
    Number,
    Integer,
    Boolean,
    /// 候选值（原样的 JSON 值，字符串以外的也保留类型）
    Enum(Vec<Value>),
    /// 兜底：用户输入 JSON 文本
    Json,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FormFieldSpec {
    pub name: String,
    pub kind: FieldKind,
    pub required: bool,
    pub description: String,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{field}: {message}")]
pub struct ArgError {
    pub field: String,
    pub message: String,
}

/// 枚举候选在表单里的显示文字（字符串去引号，其余用 JSON 文本）
pub fn enum_label(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// 取 `type`：可能是字符串或数组（`["string", "null"]`），数组时取第一个非 null 的
fn primary_type(prop: &Value) -> Option<&str> {
    match &prop["type"] {
        Value::String(s) => Some(s.as_str()),
        Value::Array(items) => items
            .iter()
            .filter_map(Value::as_str)
            .find(|t| *t != "null"),
        _ => None,
    }
}

/// 按 schema 生成表单字段：必填在前，同组内按名字排序（`properties` 在 serde_json 里本就按键排序）。
pub fn form_fields(schema: &Value) -> Vec<FormFieldSpec> {
    let Some(props) = schema["properties"].as_object() else {
        return Vec::new();
    };
    let required: Vec<&str> = schema["required"]
        .as_array()
        .map(|r| r.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let mut fields: Vec<FormFieldSpec> = props
        .iter()
        .map(|(name, prop)| {
            let kind = if let Some(values) = prop["enum"].as_array() {
                FieldKind::Enum(values.clone())
            } else {
                match primary_type(prop) {
                    Some("string") => FieldKind::String,
                    Some("number") => FieldKind::Number,
                    Some("integer") => FieldKind::Integer,
                    Some("boolean") => FieldKind::Boolean,
                    _ => FieldKind::Json,
                }
            };
            FormFieldSpec {
                name: name.clone(),
                kind,
                required: required.contains(&name.as_str()),
                description: prop["description"].as_str().unwrap_or("").to_string(),
            }
        })
        .collect();
    fields.sort_by(|a, b| b.required.cmp(&a.required).then(a.name.cmp(&b.name)));
    fields
}

/// 把表单值（字段名 → 输入文本）转成调用参数对象。空的可选字段不传；必填为空或类型不符报错。
pub fn build_arguments(
    fields: &[FormFieldSpec],
    values: &[(String, String)],
) -> Result<Value, ArgError> {
    let mut out = Map::new();
    for field in fields {
        let raw = values
            .iter()
            .find(|(k, _)| *k == field.name)
            .map(|(_, v)| v.as_str())
            .unwrap_or("");
        let err = |message: &str| ArgError {
            field: field.name.clone(),
            message: message.to_string(),
        };
        // 字符串的空白有意义；其余类型按去空白后判断是否为空
        let text = match field.kind {
            FieldKind::String => raw,
            _ => raw.trim(),
        };
        if text.is_empty() {
            if field.required {
                return Err(err("required"));
            }
            continue;
        }
        let value = match &field.kind {
            FieldKind::String => Value::String(text.to_string()),
            FieldKind::Integer => text
                .parse::<i64>()
                .map(Value::from)
                .map_err(|_| err("expected an integer"))?,
            FieldKind::Number => text
                .parse::<f64>()
                .ok()
                .and_then(serde_json::Number::from_f64)
                .map(Value::Number)
                .ok_or_else(|| err("expected a number"))?,
            FieldKind::Boolean => match text {
                "true" => Value::Bool(true),
                "false" => Value::Bool(false),
                _ => return Err(err("expected true or false")),
            },
            FieldKind::Enum(options) => options
                .iter()
                .find(|v| enum_label(v) == text)
                .cloned()
                .ok_or_else(|| err("not one of the allowed values"))?,
            FieldKind::Json => {
                serde_json::from_str(text).map_err(|e| err(&format!("invalid JSON: {e}")))?
            }
        };
        out.insert(field.name.clone(), value);
    }
    Ok(Value::Object(out))
}
