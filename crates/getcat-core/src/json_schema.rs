//! Lightweight pure-Rust JSON Schema validator for post-response assertions.
//!
//! Validates a [`serde_json::Value`] against a JSON Schema [`serde_json::Value`],
//! supporting common Draft-07 / 2020-12 keywords and returning human-readable
//! path-prefixed error messages (e.g. `$.user.age: expected >= 18, got 12`).

use regex::Regex;
use serde_json::Value;
use thiserror::Error;

const MAX_DEPTH: usize = 64;

/// Errors indicating that the schema itself is malformed rather than the instance failing validation.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum SchemaError {
    #[error("invalid JSON Schema: {0}")]
    InvalidSchema(String),
}

/// Validates `instance` against `schema`.
///
/// Returns `Ok(Vec::new())` when valid, `Ok(errors)` when one or more constraints fail,
/// or `Err(SchemaError::InvalidSchema(_))` when `schema` itself is malformed.
pub fn validate(instance: &Value, schema: &Value) -> Result<Vec<String>, SchemaError> {
    let mut errors = Vec::new();
    validate_at(instance, schema, "$", 0, &mut errors)?;
    Ok(errors)
}

fn validate_at(
    instance: &Value,
    schema: &Value,
    path: &str,
    depth: usize,
    errors: &mut Vec<String>,
) -> Result<(), SchemaError> {
    if depth > MAX_DEPTH {
        return Err(SchemaError::InvalidSchema(
            "schema nesting exceeds maximum depth".into(),
        ));
    }

    match schema {
        Value::Bool(true) => return Ok(()),
        Value::Bool(false) => {
            errors.push(format!("{path}: value disallowed by false schema"));
            return Ok(());
        }
        Value::Object(_) => {}
        _ => {
            return Err(SchemaError::InvalidSchema(
                "schema must be a JSON object or boolean".into(),
            ));
        }
    }

    let Some(obj) = schema.as_object() else {
        return Ok(());
    };

    // `type`
    if let Some(type_val) = obj.get("type") {
        validate_type(instance, type_val, path, errors)?;
    }

    // `const`
    if let Some(const_val) = obj.get("const")
        && !json_equals(instance, const_val)
    {
        errors.push(format!(
            "{path}: expected constant {const_val}, got {instance}"
        ));
    }

    // `enum`
    if let Some(enum_val) = obj.get("enum") {
        let Some(allowed) = enum_val.as_array() else {
            return Err(SchemaError::InvalidSchema("`enum` must be an array".into()));
        };
        if !allowed.iter().any(|v| json_equals(instance, v)) {
            errors.push(format!(
                "{path}: value {instance} is not one of the allowed enum values"
            ));
        }
    }

    // String constraints
    if let Some(s) = instance.as_str() {
        validate_string(s, obj, path, errors)?;
    }

    // Numeric constraints
    if let Some(n) = instance.as_number() {
        validate_number(n, obj, path, errors)?;
    }

    // Object constraints
    if let Some(map) = instance.as_object() {
        validate_object(map, obj, path, depth, errors)?;
    }

    // Array constraints
    if let Some(arr) = instance.as_array() {
        validate_array(arr, obj, path, depth, errors)?;
    }

    // Combinators: `allOf`, `anyOf`, `oneOf`
    if let Some(all_of) = obj.get("allOf") {
        let Some(subschemas) = all_of.as_array() else {
            return Err(SchemaError::InvalidSchema(
                "`allOf` must be an array".into(),
            ));
        };
        for sub in subschemas {
            validate_at(instance, sub, path, depth + 1, errors)?;
        }
    }

    if let Some(any_of) = obj.get("anyOf") {
        let Some(subschemas) = any_of.as_array() else {
            return Err(SchemaError::InvalidSchema(
                "`anyOf` must be an array".into(),
            ));
        };
        let mut matched = false;
        for sub in subschemas {
            let mut branch_errors = Vec::new();
            validate_at(instance, sub, path, depth + 1, &mut branch_errors)?;
            if branch_errors.is_empty() {
                matched = true;
            }
        }
        if !matched {
            errors.push(format!("{path}: did not match any schema in anyOf"));
        }
    }

    if let Some(one_of) = obj.get("oneOf") {
        let Some(subschemas) = one_of.as_array() else {
            return Err(SchemaError::InvalidSchema(
                "`oneOf` must be an array".into(),
            ));
        };
        let mut matched = 0usize;
        for sub in subschemas {
            let mut branch_errors = Vec::new();
            validate_at(instance, sub, path, depth + 1, &mut branch_errors)?;
            if branch_errors.is_empty() {
                matched += 1;
            }
        }
        if matched == 0 {
            errors.push(format!("{path}: did not match any schema in oneOf"));
        } else if matched > 1 {
            errors.push(format!(
                "{path}: matched {matched} schemas in oneOf, expected exactly 1"
            ));
        }
    }

    Ok(())
}

fn validate_type(
    instance: &Value,
    type_val: &Value,
    path: &str,
    errors: &mut Vec<String>,
) -> Result<(), SchemaError> {
    match type_val {
        Value::String(t) => {
            check_known_type(t)?;
            if !matches_type(instance, t) {
                errors.push(format!(
                    "{path}: expected type {t}, got {}",
                    value_type_name(instance)
                ));
            }
        }
        Value::Array(types) => {
            let mut names = Vec::with_capacity(types.len());
            for item in types {
                let Some(t) = item.as_str() else {
                    return Err(SchemaError::InvalidSchema(
                        "`type` array elements must be strings".into(),
                    ));
                };
                check_known_type(t)?;
                names.push(t);
            }
            if !names.iter().any(|t| matches_type(instance, t)) {
                errors.push(format!(
                    "{path}: expected type {}, got {}",
                    names.join(" | "),
                    value_type_name(instance)
                ));
            }
        }
        _ => {
            return Err(SchemaError::InvalidSchema(
                "`type` must be a string or array of strings".into(),
            ));
        }
    }
    Ok(())
}

fn check_known_type(t: &str) -> Result<(), SchemaError> {
    match t {
        "object" | "array" | "string" | "number" | "integer" | "boolean" | "null" => Ok(()),
        other => Err(SchemaError::InvalidSchema(format!(
            "unknown JSON Schema type {other:?}"
        ))),
    }
}

fn matches_type(instance: &Value, expected: &str) -> bool {
    match expected {
        "null" => instance.is_null(),
        "boolean" => instance.is_boolean(),
        "string" => instance.is_string(),
        "array" => instance.is_array(),
        "object" => instance.is_object(),
        "number" => instance.is_number(),
        "integer" => match instance {
            Value::Number(n) => {
                n.is_i64()
                    || n.is_u64()
                    || n.as_f64()
                        .is_some_and(|f| f.is_finite() && f.fract() == 0.0)
            }
            _ => false,
        },
        _ => false,
    }
}

fn value_type_name(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

fn validate_string(
    s: &str,
    obj: &serde_json::Map<String, Value>,
    path: &str,
    errors: &mut Vec<String>,
) -> Result<(), SchemaError> {
    if let Some(min_val) = obj.get("minLength") {
        let min = parse_non_negative_usize(min_val, "minLength")?;
        let len = s.chars().count();
        if len < min {
            errors.push(format!(
                "{path}: string length {len} is less than minLength {min}"
            ));
        }
    }
    if let Some(max_val) = obj.get("maxLength") {
        let max = parse_non_negative_usize(max_val, "maxLength")?;
        let len = s.chars().count();
        if len > max {
            errors.push(format!(
                "{path}: string length {len} exceeds maxLength {max}"
            ));
        }
    }
    if let Some(pat_val) = obj.get("pattern") {
        let Some(pat) = pat_val.as_str() else {
            return Err(SchemaError::InvalidSchema(
                "`pattern` must be a string".into(),
            ));
        };
        let re = Regex::new(pat)
            .map_err(|e| SchemaError::InvalidSchema(format!("invalid pattern {pat:?}: {e}")))?;
        if !re.is_match(s) {
            errors.push(format!(
                "{path}: string {s:?} does not match pattern {pat:?}"
            ));
        }
    }
    Ok(())
}

fn validate_number(
    n: &serde_json::Number,
    obj: &serde_json::Map<String, Value>,
    path: &str,
    errors: &mut Vec<String>,
) -> Result<(), SchemaError> {
    let Some(actual) = n.as_f64() else {
        return Ok(());
    };

    let draft4_excl_min = obj
        .get("exclusiveMinimum")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let draft4_excl_max = obj
        .get("exclusiveMaximum")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    if let Some(min_val) = obj.get("minimum") {
        let min = parse_f64(min_val, "minimum")?;
        if draft4_excl_min {
            if actual <= min {
                errors.push(format!("{path}: expected > {min_val}, got {n}"));
            }
        } else if actual < min {
            errors.push(format!("{path}: expected >= {min_val}, got {n}"));
        }
    }

    if let Some(max_val) = obj.get("maximum") {
        let max = parse_f64(max_val, "maximum")?;
        if draft4_excl_max {
            if actual >= max {
                errors.push(format!("{path}: expected < {max_val}, got {n}"));
            }
        } else if actual > max {
            errors.push(format!("{path}: expected <= {max_val}, got {n}"));
        }
    }

    if let Some(excl_min) = obj.get("exclusiveMinimum")
        && !excl_min.is_boolean()
    {
        let min = parse_f64(excl_min, "exclusiveMinimum")?;
        if actual <= min {
            errors.push(format!("{path}: expected > {excl_min}, got {n}"));
        }
    }

    if let Some(excl_max) = obj.get("exclusiveMaximum")
        && !excl_max.is_boolean()
    {
        let max = parse_f64(excl_max, "exclusiveMaximum")?;
        if actual >= max {
            errors.push(format!("{path}: expected < {excl_max}, got {n}"));
        }
    }

    Ok(())
}

fn validate_object(
    map: &serde_json::Map<String, Value>,
    obj: &serde_json::Map<String, Value>,
    path: &str,
    depth: usize,
    errors: &mut Vec<String>,
) -> Result<(), SchemaError> {
    if let Some(req_val) = obj.get("required") {
        let Some(required) = req_val.as_array() else {
            return Err(SchemaError::InvalidSchema(
                "`required` must be an array of strings".into(),
            ));
        };
        for item in required {
            let Some(key) = item.as_str() else {
                return Err(SchemaError::InvalidSchema(
                    "`required` elements must be strings".into(),
                ));
            };
            if !map.contains_key(key) {
                errors.push(format!("{path}: missing required property {key:?}"));
            }
        }
    }

    let properties = match obj.get("properties") {
        Some(Value::Object(props)) => Some(props),
        Some(_) => {
            return Err(SchemaError::InvalidSchema(
                "`properties` must be an object".into(),
            ));
        }
        None => None,
    };

    if let Some(props) = properties {
        for (key, prop_schema) in props {
            if let Some(val) = map.get(key) {
                let sub_path = child_path(path, key);
                validate_at(val, prop_schema, &sub_path, depth + 1, errors)?;
            }
        }
    }

    if let Some(add_props) = obj.get("additionalProperties") {
        match add_props {
            Value::Bool(true) => {}
            Value::Bool(false) => {
                for key in map.keys() {
                    if !properties.is_some_and(|p| p.contains_key(key)) {
                        let sub_path = child_path(path, key);
                        errors.push(format!(
                            "{sub_path}: additional property {key:?} is not allowed"
                        ));
                    }
                }
            }
            Value::Object(_) => {
                for (key, val) in map {
                    if !properties.is_some_and(|p| p.contains_key(key)) {
                        let sub_path = child_path(path, key);
                        validate_at(val, add_props, &sub_path, depth + 1, errors)?;
                    }
                }
            }
            _ => {
                return Err(SchemaError::InvalidSchema(
                    "`additionalProperties` must be a boolean or schema object".into(),
                ));
            }
        }
    }

    Ok(())
}

fn validate_array(
    arr: &[Value],
    obj: &serde_json::Map<String, Value>,
    path: &str,
    depth: usize,
    errors: &mut Vec<String>,
) -> Result<(), SchemaError> {
    if let Some(min_val) = obj.get("minItems") {
        let min = parse_non_negative_usize(min_val, "minItems")?;
        if arr.len() < min {
            errors.push(format!(
                "{path}: expected at least {min} items, got {}",
                arr.len()
            ));
        }
    }
    if let Some(max_val) = obj.get("maxItems") {
        let max = parse_non_negative_usize(max_val, "maxItems")?;
        if arr.len() > max {
            errors.push(format!(
                "{path}: expected at most {max} items, got {}",
                arr.len()
            ));
        }
    }
    if let Some(items_val) = obj.get("items") {
        match items_val {
            Value::Object(_) | Value::Bool(_) => {
                for (i, item) in arr.iter().enumerate() {
                    let item_path = format!("{path}[{i}]");
                    validate_at(item, items_val, &item_path, depth + 1, errors)?;
                }
            }
            Value::Array(tuple_schemas) => {
                for (i, (item, sub_schema)) in arr.iter().zip(tuple_schemas.iter()).enumerate() {
                    let item_path = format!("{path}[{i}]");
                    validate_at(item, sub_schema, &item_path, depth + 1, errors)?;
                }
            }
            _ => {
                return Err(SchemaError::InvalidSchema(
                    "`items` must be a schema object, boolean, or array of schemas".into(),
                ));
            }
        }
    }
    Ok(())
}

fn parse_non_negative_usize(val: &Value, keyword: &str) -> Result<usize, SchemaError> {
    val.as_u64()
        .and_then(|n| usize::try_from(n).ok())
        .ok_or_else(|| {
            SchemaError::InvalidSchema(format!("`{keyword}` must be a non-negative integer"))
        })
}

fn parse_f64(val: &Value, keyword: &str) -> Result<f64, SchemaError> {
    val.as_f64()
        .filter(|f| f.is_finite())
        .ok_or_else(|| SchemaError::InvalidSchema(format!("`{keyword}` must be a number")))
}

fn child_path(parent: &str, key: &str) -> String {
    let simple = !key.is_empty()
        && key.bytes().enumerate().all(|(i, b)| match i {
            0 => b.is_ascii_alphabetic() || b == b'_',
            _ => b.is_ascii_alphanumeric() || b == b'_',
        });
    if simple {
        format!("{parent}.{key}")
    } else {
        format!("{parent}[{key:?}]")
    }
}

/// JSON Schema equality: treats mathematically equal numbers (e.g. `1` and `1.0`) as equal.
fn json_equals(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Null, Value::Null) => true,
        (Value::Bool(x), Value::Bool(y)) => x == y,
        (Value::String(x), Value::String(y)) => x == y,
        (Value::Number(x), Value::Number(y)) => {
            if x == y {
                return true;
            }
            match (x.as_f64(), y.as_f64()) {
                (Some(xf), Some(yf)) => xf == yf,
                _ => false,
            }
        }
        (Value::Array(xs), Value::Array(ys)) => {
            xs.len() == ys.len() && xs.iter().zip(ys.iter()).all(|(x, y)| json_equals(x, y))
        }
        (Value::Object(xm), Value::Object(ym)) => {
            xm.len() == ym.len()
                && xm
                    .iter()
                    .all(|(k, xv)| ym.get(k).is_some_and(|yv| json_equals(xv, yv)))
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn validates_types_single_and_union() {
        assert!(
            validate(&json!("hi"), &json!({"type": "string"}))
                .unwrap()
                .is_empty()
        );
        assert!(
            validate(&json!(42), &json!({"type": "integer"}))
                .unwrap()
                .is_empty()
        );
        assert!(
            validate(&json!(42.0), &json!({"type": "integer"}))
                .unwrap()
                .is_empty()
        );
        assert!(
            !validate(&json!(42.5), &json!({"type": "integer"}))
                .unwrap()
                .is_empty()
        );
        assert!(
            validate(&json!(42.5), &json!({"type": "number"}))
                .unwrap()
                .is_empty()
        );
        assert!(
            validate(&json!(true), &json!({"type": "boolean"}))
                .unwrap()
                .is_empty()
        );
        assert!(
            validate(&json!(null), &json!({"type": "null"}))
                .unwrap()
                .is_empty()
        );
        assert!(
            validate(&json!([1]), &json!({"type": "array"}))
                .unwrap()
                .is_empty()
        );
        assert!(
            validate(&json!({}), &json!({"type": "object"}))
                .unwrap()
                .is_empty()
        );

        let union = json!({"type": ["string", "null"]});
        assert!(validate(&json!("ok"), &union).unwrap().is_empty());
        assert!(validate(&json!(null), &union).unwrap().is_empty());
        let errs = validate(&json!(123), &union).unwrap();
        assert_eq!(errs, vec!["$: expected type string | null, got number"]);
    }

    #[test]
    fn validates_object_properties_required_and_additional_properties() {
        let schema = json!({
            "type": "object",
            "required": ["user"],
            "additionalProperties": false,
            "properties": {
                "user": {
                    "type": "object",
                    "required": ["name", "age"],
                    "properties": {
                        "name": { "type": "string", "minLength": 2, "maxLength": 10 },
                        "age": { "type": "integer", "minimum": 18, "maximum": 120 }
                    }
                }
            }
        });

        let valid = json!({"user": {"name": "Alice", "age": 30}});
        assert!(validate(&valid, &schema).unwrap().is_empty());

        let bad_age = json!({"user": {"name": "Alice", "age": 12}});
        let errs = validate(&bad_age, &schema).unwrap();
        assert_eq!(errs, vec!["$.user.age: expected >= 18, got 12"]);

        let extra_and_missing = json!({"user": {"name": "A"}, "extra": true});
        let errs = validate(&extra_and_missing, &schema).unwrap();
        assert!(
            errs.iter()
                .any(|e| e.contains("$.user: missing required property \"age\""))
        );
        assert!(
            errs.iter()
                .any(|e| e.contains("$.user.name: string length 1 is less than minLength 2"))
        );
        assert!(
            errs.iter()
                .any(|e| e.contains("$.extra: additional property \"extra\" is not allowed"))
        );

        // additionalProperties as a subschema
        let map_schema = json!({
            "type": "object",
            "properties": { "id": { "type": "integer" } },
            "additionalProperties": { "type": "string" }
        });
        assert!(
            validate(&json!({"id": 1, "tag": "v1"}), &map_schema)
                .unwrap()
                .is_empty()
        );
        let errs = validate(&json!({"id": 1, "bad": 99}), &map_schema).unwrap();
        assert_eq!(errs, vec!["$.bad: expected type string, got number"]);
    }

    #[test]
    fn validates_arrays_items_and_bounds() {
        let schema = json!({
            "type": "array",
            "minItems": 1,
            "maxItems": 2,
            "items": { "type": "integer", "exclusiveMinimum": 0, "exclusiveMaximum": 10 }
        });

        assert!(validate(&json!([1, 9]), &schema).unwrap().is_empty());
        assert_eq!(
            validate(&json!([]), &schema).unwrap(),
            vec!["$: expected at least 1 items, got 0"]
        );
        let errs = validate(&json!([0, 10, 5]), &schema).unwrap();
        assert!(errs.contains(&"$: expected at most 2 items, got 3".to_string()));
        assert!(errs.contains(&"$[0]: expected > 0, got 0".to_string()));
        assert!(errs.contains(&"$[1]: expected < 10, got 10".to_string()));
    }

    #[test]
    fn validates_enum_const_and_string_pattern_unicode() {
        let schema = json!({
            "type": "object",
            "properties": {
                "role": { "enum": ["admin", "user"] },
                "ver": { "const": 1 },
                "code": { "type": "string", "pattern": "^[A-Z]{2}-\\d+$" },
                "nick": { "type": "string", "minLength": 2, "maxLength": 3 }
            }
        });

        assert!(
            validate(
                &json!({"role": "admin", "ver": 1.0, "code": "AB-42", "nick": "你好"}),
                &schema
            )
            .unwrap()
            .is_empty()
        );

        let errs = validate(
            &json!({"role": "guest", "ver": 2, "code": "bad", "nick": "你好世界"}),
            &schema,
        )
        .unwrap();
        assert!(errs.iter().any(|e| e.starts_with("$.role:")));
        assert!(errs.iter().any(|e| e.starts_with("$.ver:")));
        assert!(errs.iter().any(|e| e.starts_with("$.code:")));
        assert!(
            errs.iter()
                .any(|e| e.contains("$.nick: string length 4 exceeds maxLength 3"))
        );
    }

    #[test]
    fn validates_combinators_all_of_any_of_one_of() {
        let all_of = json!({
            "allOf": [
                { "type": "number", "minimum": 10 },
                { "maximum": 20 }
            ]
        });
        assert!(validate(&json!(15), &all_of).unwrap().is_empty());
        assert_eq!(
            validate(&json!(25), &all_of).unwrap(),
            vec!["$: expected <= 20, got 25"]
        );

        let any_of = json!({
            "anyOf": [
                { "type": "string", "minLength": 3 },
                { "type": "integer", "minimum": 100 }
            ]
        });
        assert!(validate(&json!("abc"), &any_of).unwrap().is_empty());
        assert!(validate(&json!(100), &any_of).unwrap().is_empty());
        assert_eq!(
            validate(&json!("a"), &any_of).unwrap(),
            vec!["$: did not match any schema in anyOf"]
        );

        let one_of = json!({
            "oneOf": [
                { "type": "integer", "minimum": 0 },
                { "type": "integer", "maximum": 10 }
            ]
        });
        assert!(validate(&json!(-5), &one_of).unwrap().is_empty());
        assert!(validate(&json!(20), &one_of).unwrap().is_empty());
        assert_eq!(
            validate(&json!(5), &one_of).unwrap(),
            vec!["$: matched 2 schemas in oneOf, expected exactly 1"]
        );
        assert_eq!(
            validate(&json!("nope"), &one_of).unwrap(),
            vec!["$: did not match any schema in oneOf"]
        );
    }

    #[test]
    fn rejects_invalid_schemas() {
        assert!(validate(&json!(1), &json!("not-a-schema")).is_err());
        assert!(validate(&json!(1), &json!({"type": "bogus"})).is_err());
        assert!(validate(&json!("a"), &json!({"pattern": "[unclosed"})).is_err());
        assert!(validate(&json!(1), &json!({"enum": "not-array"})).is_err());
        assert!(validate(&json!({}), &json!({"required": "not-array"})).is_err());
    }

    #[test]
    fn boolean_schemas_and_non_identifier_paths() {
        assert!(validate(&json!(123), &json!(true)).unwrap().is_empty());
        assert!(!validate(&json!(123), &json!(false)).unwrap().is_empty());

        let schema = json!({
            "type": "object",
            "properties": {
                "x-rate": { "type": "integer" }
            }
        });
        let errs = validate(&json!({"x-rate": "fast"}), &schema).unwrap();
        assert_eq!(
            errs,
            vec![r#"$["x-rate"]: expected type integer, got string"#]
        );
    }
}
