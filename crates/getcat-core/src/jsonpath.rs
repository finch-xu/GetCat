//! 响应过滤用的 JSONPath（RFC 9535，基于 `serde_json_path`）。
//!
//! 与后置操作的 [`crate::ops::json_path`] 子集不同：这里支持通配、递归下降、切片与过滤，
//! 只读、只用于查看。能落进后置操作子集的表达式由 [`to_simple_path`] 识别，供「提取为变量」。

pub use serde_json::Value;
use serde_json_path::JsonPath;

/// 解析待过滤的响应正文；不是合法 JSON 时 None。
pub fn parse_document(text: &str) -> Option<Value> {
    serde_json::from_str(text).ok()
}

/// 对 JSON 值求表达式，返回全部命中的节点（按文档顺序）。
pub fn query(value: &Value, expr: &str) -> Result<Vec<Value>, String> {
    let path = JsonPath::parse(expr.trim()).map_err(|e| e.to_string())?;
    Ok(path.query(value).all().into_iter().cloned().collect())
}

/// 过滤结果的展示文本：只命中一个节点时直接显示它，否则显示数组。
pub fn render(matches: &[Value]) -> String {
    let shown = match matches {
        [one] => one.clone(),
        many => Value::Array(many.to_vec()),
    };
    serde_json::to_string_pretty(&shown).unwrap_or_default()
}

/// 表达式只由名字 / 下标段组成（`$.a.b[0]['k']`）时原样返回，能直接用作后置操作的取值路径；
/// 含通配、过滤、切片、递归下降、负下标、转义的返回 None。只有 `$` 也返回 None（取整个响应
/// 没必要存成变量）。
pub fn to_simple_path(expr: &str) -> Option<String> {
    let e = expr.trim();
    JsonPath::parse(e).ok()?;
    let mut rest = e.strip_prefix('$')?;
    if rest.is_empty() {
        return None;
    }
    while !rest.is_empty() {
        if let Some(after) = rest.strip_prefix('.') {
            let end = after.find(['.', '[']).unwrap_or(after.len());
            let name = &after[..end];
            if name.is_empty()
                || name.chars().any(|c| {
                    matches!(
                        c,
                        '*' | '$' | '@' | '(' | ')' | '?' | ',' | ':' | ' ' | '\'' | '"' | '\\'
                    )
                })
            {
                return None;
            }
            rest = &after[end..];
        } else {
            let after = rest.strip_prefix('[')?;
            let quote = after.chars().next()?;
            if quote == '\'' || quote == '"' {
                let body = &after[1..];
                let close = body.find(quote)?;
                if body[..close].contains('\\') || !body[close + 1..].starts_with(']') {
                    return None;
                }
                rest = &body[close + 2..];
            } else {
                let close = after.find(']')?;
                let digits = &after[..close];
                if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
                    return None;
                }
                rest = &after[close + 1..];
            }
        }
    }
    Some(e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn doc() -> Value {
        json!({"store": {"book": [
            {"title": "A", "price": 8, "tags": ["x"]},
            {"title": "B", "price": 22},
            {"title": "C", "price": 13}
        ], "owner": {"name": "cat"}}})
    }

    #[test]
    fn query_basic_paths() {
        let d = doc();
        assert_eq!(query(&d, "$.store.owner.name").unwrap(), vec![json!("cat")]);
        assert_eq!(
            query(&d, "$.store.book[1].title").unwrap(),
            vec![json!("B")]
        );
        assert_eq!(
            query(&d, "$['store']['owner']").unwrap(),
            vec![json!({"name": "cat"})]
        );
        assert!(query(&d, "$.missing").unwrap().is_empty());
    }

    #[test]
    fn query_wildcards_and_filters() {
        let d = doc();
        assert_eq!(
            query(&d, "$.store.book[*].title").unwrap(),
            vec![json!("A"), json!("B"), json!("C")]
        );
        assert_eq!(
            query(&d, "$.store.book[?@.price > 10].title").unwrap(),
            vec![json!("B"), json!("C")]
        );
        assert_eq!(query(&d, "$..name").unwrap(), vec![json!("cat")]);
        assert_eq!(
            query(&d, "$.store.book[-1].title").unwrap(),
            vec![json!("C")]
        );
        assert_eq!(
            query(&d, "$.store.book[0:2].price").unwrap(),
            vec![json!(8), json!(22)]
        );
    }

    #[test]
    fn invalid_expression_reports_error() {
        assert!(query(&doc(), "store.book").is_err());
        assert!(query(&doc(), "$.store[").is_err());
    }

    #[test]
    fn render_single_or_array() {
        assert_eq!(render(&[json!(1)]), "1");
        assert_eq!(render(&[json!(1), json!(2)]), "[\n  1,\n  2\n]");
        assert_eq!(render(&[]), "[]");
    }

    #[test]
    fn simple_path_conversion() {
        assert_eq!(
            to_simple_path(" $.a.b[0].c ").as_deref(),
            Some("$.a.b[0].c")
        );
        assert_eq!(
            to_simple_path("$['k.v'][2]").as_deref(),
            Some("$['k.v'][2]")
        );
        for complex in [
            "$",
            "$.a[*]",
            "$..a",
            "$.a[-1]",
            "$.a[0:2]",
            "$.a[?@.x]",
            "a.b",
            "$.*",
        ] {
            assert_eq!(to_simple_path(complex), None, "{complex}");
        }
        // 转换出来的路径确实能被后置操作取值
        let d = doc();
        let p = to_simple_path("$.store.book[2]['title']").unwrap();
        assert_eq!(crate::ops::json_path::get(&d, &p), Some(&json!("C")));
    }
}
