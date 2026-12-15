//! GraphQL 辅助：introspection 结果解析成精简 schema，以及按光标位置计算字段补全。
//!
//! 补全只做「当前选择集里能写哪些字段」这一件事：从文本开头扫到光标，跟踪花括号栈推出
//! 所在类型。参数括号、字符串、块字符串、注释里的内容都跳过；遇到不认识的类型就不给建议。
//! 对不完整 / 非法的查询要稳：任何输入都不 panic、不越界。

pub mod subscription;

use std::collections::BTreeMap;

use serde_json::Value;

/// Kind of top-level GraphQL operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GraphQlOpKind {
    Query,
    Mutation,
    Subscription,
}

/// Top-level operation extracted from a GraphQL document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GraphQlOperation {
    pub kind: GraphQlOpKind,
    pub name: Option<String>,
}

/// Extracts top-level operations (`query`, `mutation`, `subscription`) and anonymous `{ ... }`
/// shorthand queries from a GraphQL document while skipping comments, strings, and nested braces.
pub fn extract_operations(query: &str) -> Vec<GraphQlOperation> {
    let bytes = query.as_bytes();
    let mut ops = Vec::new();
    let mut i = 0usize;
    let mut depth = 0usize;
    let mut parens = 0usize;
    let mut pending_kind: Option<GraphQlOpKind> = None;
    let mut pending_name: Option<String> = None;
    let mut skip_fragment_header = false;

    while i < bytes.len() {
        match bytes[i] {
            b'#' => {
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
            }
            b'"' => {
                let block = bytes[i..].starts_with(b"\"\"\"");
                i += if block { 3 } else { 1 };
                while i < bytes.len() {
                    if block && bytes[i..].starts_with(b"\"\"\"") {
                        i += 3;
                        break;
                    }
                    if !block && bytes[i] == b'\\' {
                        i += 2;
                        continue;
                    }
                    if !block && (bytes[i] == b'"' || bytes[i] == b'\n') {
                        i += 1;
                        break;
                    }
                    i += 1;
                }
                continue;
            }
            b'(' => {
                parens += 1;
                i += 1;
                continue;
            }
            b')' => {
                parens = parens.saturating_sub(1);
                i += 1;
                continue;
            }
            _ if parens > 0 => {
                i += 1;
                continue;
            }
            b'{' => {
                if depth == 0 {
                    if skip_fragment_header {
                        skip_fragment_header = false;
                    } else {
                        ops.push(GraphQlOperation {
                            kind: pending_kind.unwrap_or(GraphQlOpKind::Query),
                            name: pending_name.take(),
                        });
                    }
                    pending_kind = None;
                    pending_name = None;
                }
                depth += 1;
                i += 1;
                continue;
            }
            b'}' => {
                depth = depth.saturating_sub(1);
                i += 1;
                continue;
            }
            c if depth == 0 && (c.is_ascii_alphabetic() || c == b'_') => {
                let start = i;
                while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                    i += 1;
                }
                let word = &query[start..i];
                if !skip_fragment_header {
                    match word {
                        "query" if pending_kind.is_none() => {
                            pending_kind = Some(GraphQlOpKind::Query);
                        }
                        "mutation" if pending_kind.is_none() => {
                            pending_kind = Some(GraphQlOpKind::Mutation);
                        }
                        "subscription" if pending_kind.is_none() => {
                            pending_kind = Some(GraphQlOpKind::Subscription);
                        }
                        "fragment" if pending_kind.is_none() => {
                            skip_fragment_header = true;
                        }
                        _ if pending_kind.is_some() && pending_name.is_none() => {
                            pending_name = Some(word.to_string());
                        }
                        _ => {}
                    }
                }
                continue;
            }
            _ => {}
        }
        i += 1;
    }
    ops
}

/// Resolves which operation kind (`query` / `mutation` / `subscription`) will execute for a
/// GraphQL document and optional `operation_name`.
pub fn active_operation_kind(query: &str, operation_name: &str) -> GraphQlOpKind {
    let ops = extract_operations(query);
    let target = operation_name.trim();
    if !target.is_empty()
        && let Some(found) = ops.iter().find(|o| o.name.as_deref() == Some(target))
    {
        return found.kind;
    }
    ops.first().map(|o| o.kind).unwrap_or(GraphQlOpKind::Query)
}

/// 标准 introspection 查询（只取补全与浏览需要的部分：类型、字段、参数、描述）。
pub const INTROSPECTION_QUERY: &str = "query IntrospectionQuery { __schema { queryType { name } mutationType { name } subscriptionType { name } types { kind name description fields(includeDeprecated: true) { name description args { name type { ...TypeRef } } type { ...TypeRef } } } } }
fragment TypeRef on __Type { kind name ofType { kind name ofType { kind name ofType { kind name ofType { kind name ofType { kind name ofType { kind name } } } } } } }";

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum SchemaError {
    #[error("the response has no __schema (is introspection disabled?)")]
    Missing,
    #[error("the GraphQL server returned errors: {0}")]
    Errors(String),
    #[error("the response is not JSON: {0}")]
    NotJson(String),
}

/// 直接从响应体字节解析（app 不依赖 serde_json）。
pub fn schema_from_response(bytes: &[u8]) -> Result<Schema, SchemaError> {
    let doc: Value =
        serde_json::from_slice(bytes).map_err(|e| SchemaError::NotJson(e.to_string()))?;
    Schema::from_introspection(&doc)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldDef {
    pub name: String,
    /// 去掉列表 / 非空包装后的类型名（进入子选择集时用）。
    pub type_name: String,
    /// 原样的类型写法，如 `[User!]!`。
    pub display: String,
    /// 参数名与类型写法。
    pub args: Vec<(String, String)>,
    pub description: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TypeDef {
    pub kind: String,
    pub fields: Vec<FieldDef>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Schema {
    pub query: Option<String>,
    pub mutation: Option<String>,
    pub subscription: Option<String>,
    pub types: BTreeMap<String, TypeDef>,
}

impl Schema {
    /// 接受完整响应（`{"data": {"__schema": …}}`）或直接的 `{"__schema": …}`。
    pub fn from_introspection(doc: &Value) -> Result<Schema, SchemaError> {
        let schema = doc
            .pointer("/data/__schema")
            .or_else(|| doc.get("__schema"))
            .filter(|v| v.is_object());
        let Some(schema) = schema else {
            if let Some(errors) = doc.get("errors").filter(|e| !e.is_null()) {
                let message = errors
                    .as_array()
                    .and_then(|a| a.first())
                    .and_then(|e| e.get("message"))
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .unwrap_or_else(|| errors.to_string());
                return Err(SchemaError::Errors(message));
            }
            return Err(SchemaError::Missing);
        };
        let root = |key: &str| {
            schema
                .pointer(&format!("/{key}/name"))
                .and_then(Value::as_str)
                .map(str::to_string)
        };
        let mut types = BTreeMap::new();
        for t in schema
            .get("types")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let Some(name) = t.get("name").and_then(Value::as_str) else {
                continue;
            };
            let fields = t
                .get("fields")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(parse_field)
                .collect();
            types.insert(
                name.to_string(),
                TypeDef {
                    kind: t
                        .get("kind")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                    fields,
                },
            );
        }
        Ok(Schema {
            query: root("queryType"),
            mutation: root("mutationType"),
            subscription: root("subscriptionType"),
            types,
        })
    }

    /// 不含 introspection 自带的 `__` 开头类型。
    pub fn type_count(&self) -> usize {
        self.types.keys().filter(|k| !k.starts_with("__")).count()
    }

    fn field(&self, type_name: &str, field: &str) -> Option<&FieldDef> {
        self.types
            .get(type_name)?
            .fields
            .iter()
            .find(|f| f.name == field)
    }
}

fn parse_field(f: &Value) -> Option<FieldDef> {
    let name = f.get("name")?.as_str()?.to_string();
    let ty = f.get("type")?;
    let args = f
        .get("args")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|a| {
            Some((
                a.get("name")?.as_str()?.to_string(),
                type_display(a.get("type")?),
            ))
        })
        .collect();
    Some(FieldDef {
        name,
        type_name: base_type(ty).unwrap_or_default(),
        display: type_display(ty),
        args,
        description: f
            .get("description")
            .and_then(Value::as_str)
            .filter(|d| !d.is_empty())
            .map(str::to_string),
    })
}

/// 类型引用的写法（`[User!]!`）；嵌套深度有限，坏数据给空串。
fn type_display(ty: &Value) -> String {
    match ty.get("kind").and_then(Value::as_str) {
        Some("NON_NULL") => format!(
            "{}!",
            ty.get("ofType").map(type_display).unwrap_or_default()
        ),
        Some("LIST") => format!(
            "[{}]",
            ty.get("ofType").map(type_display).unwrap_or_default()
        ),
        _ => ty
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
    }
}

fn base_type(ty: &Value) -> Option<String> {
    let mut cur = ty;
    for _ in 0..16 {
        if let Some(name) = cur.get("name").and_then(Value::as_str) {
            return Some(name.to_string());
        }
        cur = cur.get("ofType")?;
    }
    None
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompletionItem {
    pub name: String,
    /// 类型写法，带参数时在前面列出参数，如 `(id: ID!) User`。
    pub detail: String,
    pub description: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Completion {
    /// 当前正在输入的字段名从哪个字节开始（选中补全项时替换 `prefix_start..cursor`）。
    pub prefix_start: usize,
    pub items: Vec<CompletionItem>,
}

/// 扫描时遇到的操作关键字，决定顶层 `{` 进入哪个根类型。
#[derive(Clone, Copy, PartialEq, Eq)]
enum Op {
    Query,
    Mutation,
    Subscription,
}

/// 光标处可写的字段。`cursor` 是字节偏移，越界或落在多字节字符中间时向前对齐。
pub fn complete(schema: &Schema, text: &str, cursor: usize) -> Completion {
    let mut cursor = cursor.min(text.len());
    while !text.is_char_boundary(cursor) {
        cursor -= 1;
    }
    let before = &text[..cursor];
    let prefix_start = before
        .char_indices()
        .rev()
        .take_while(|(_, c)| is_name_char(*c))
        .last()
        .map(|(i, _)| i)
        .unwrap_or(cursor);
    let mut out = Completion {
        prefix_start,
        items: Vec::new(),
    };
    let Some(current) = scan(schema, &before[..prefix_start]) else {
        return out;
    };
    let Some(current) = current else {
        return out;
    };
    let prefix = before[prefix_start..].to_ascii_lowercase();
    let Some(ty) = schema.types.get(&current) else {
        return out;
    };
    for f in &ty.fields {
        if f.name.to_ascii_lowercase().starts_with(&prefix) {
            let args: Vec<String> = f.args.iter().map(|(n, t)| format!("{n}: {t}")).collect();
            let detail = if args.is_empty() {
                f.display.clone()
            } else {
                format!("({}) {}", args.join(", "), f.display)
            };
            out.items.push(CompletionItem {
                name: f.name.clone(),
                detail,
                description: f.description.clone(),
            });
        }
    }
    if "__typename".starts_with(&prefix) {
        out.items.push(CompletionItem {
            name: "__typename".into(),
            detail: "String!".into(),
            description: None,
        });
    }
    out
}

fn is_name_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// 扫到 `text` 末尾时所在的选择集类型。
/// 返回 None：末尾在字符串 / 注释 / 参数括号里（不该补全）；Some(None)：在选择集外或类型未知。
fn scan(schema: &Schema, text: &str) -> Option<Option<String>> {
    let bytes = text.as_bytes();
    let mut i = 0;
    // 每层选择集的类型（未知为 None）
    let mut stack: Vec<Option<String>> = Vec::new();
    let mut op = Op::Query;
    // 当前层最后一个名字（字段名或关键字），`{` 时据此进入子类型
    let mut last_name: Option<String> = None;
    // 刚读到 `on`：下一个名字是类型条件
    let mut expect_type = false;
    let mut type_condition: Option<String> = None;
    let mut parens = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        match b {
            b'#' => {
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
                if i >= bytes.len() {
                    return None;
                }
            }
            b'"' => {
                let block = bytes[i..].starts_with(b"\"\"\"");
                i += if block { 3 } else { 1 };
                loop {
                    if i >= bytes.len() {
                        return None;
                    }
                    if block && bytes[i..].starts_with(b"\"\"\"") {
                        i += 2;
                        break;
                    }
                    if !block && bytes[i] == b'\\' {
                        i += 1;
                    } else if !block && (bytes[i] == b'"' || bytes[i] == b'\n') {
                        break;
                    }
                    i += 1;
                }
            }
            b'(' => parens += 1,
            b')' => parens = parens.saturating_sub(1),
            _ if parens > 0 => {}
            b'{' => {
                let ty = if let Some(cond) = type_condition.take() {
                    Some(cond)
                } else if stack.is_empty() {
                    match op {
                        Op::Query => schema.query.clone(),
                        Op::Mutation => schema.mutation.clone(),
                        Op::Subscription => schema.subscription.clone(),
                    }
                } else {
                    match (stack.last().cloned().flatten(), last_name.as_deref()) {
                        (Some(parent), Some(field)) => {
                            schema.field(&parent, field).map(|f| f.type_name.clone())
                        }
                        _ => None,
                    }
                };
                stack.push(ty);
                last_name = None;
                expect_type = false;
            }
            b'}' => {
                stack.pop();
                last_name = None;
                if stack.is_empty() {
                    op = Op::Query;
                }
            }
            c if c.is_ascii_alphabetic() || c == b'_' => {
                let start = i;
                while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                    i += 1;
                }
                let word = &text[start..i];
                if expect_type {
                    type_condition = Some(word.to_string());
                    expect_type = false;
                } else if word == "on" {
                    expect_type = true;
                } else if stack.is_empty() {
                    match word {
                        "query" => op = Op::Query,
                        "mutation" => op = Op::Mutation,
                        "subscription" => op = Op::Subscription,
                        _ => {}
                    }
                } else {
                    last_name = Some(word.to_string());
                }
                continue;
            }
            _ => {}
        }
        i += 1;
    }
    if parens > 0 {
        return None;
    }
    Some(stack.last().cloned().flatten())
}

#[cfg(test)]
mod tests;
