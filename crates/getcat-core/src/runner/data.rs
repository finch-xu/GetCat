//! 数据驱动的输入：CSV（首行是变量名）或 JSON（对象数组），每行一组变量。

use crate::model::Variable;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DataError {
    #[error("CSV: {0}")]
    Csv(String),
    #[error("JSON: {0}")]
    Json(String),
    #[error("JSON data must be an array of objects")]
    JsonShape,
    #[error("the data file has no rows")]
    Empty,
}

/// `is_json` 由调用方按扩展名（`.json`）决定；其它一律按 CSV 读。
pub fn parse(text: &str, is_json: bool) -> Result<Vec<Vec<Variable>>, DataError> {
    let rows = if is_json {
        parse_json(text)?
    } else {
        parse_csv(text)?
    };
    if rows.is_empty() {
        return Err(DataError::Empty);
    }
    Ok(rows)
}

fn parse_csv(text: &str) -> Result<Vec<Vec<Variable>>, DataError> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut reader = csv::ReaderBuilder::new()
        .flexible(false)
        .trim(csv::Trim::Headers)
        .from_reader(text.as_bytes());
    let headers: Vec<String> = reader
        .headers()
        .map_err(|e| DataError::Csv(e.to_string()))?
        .iter()
        .map(str::to_string)
        .collect();
    let mut rows = Vec::new();
    for record in reader.records() {
        let record = record.map_err(|e| DataError::Csv(e.to_string()))?;
        rows.push(
            headers
                .iter()
                .zip(record.iter())
                .filter(|(k, _)| !k.is_empty())
                .map(|(k, v)| Variable::new(k.clone(), v))
                .collect(),
        );
    }
    Ok(rows)
}

fn parse_json(text: &str) -> Result<Vec<Vec<Variable>>, DataError> {
    let value: serde_json::Value =
        serde_json::from_str(text).map_err(|e| DataError::Json(e.to_string()))?;
    let serde_json::Value::Array(items) = value else {
        return Err(DataError::JsonShape);
    };
    items
        .into_iter()
        .map(|item| match item {
            serde_json::Value::Object(map) => Ok(map
                .into_iter()
                .map(|(k, v)| {
                    let value = match v {
                        serde_json::Value::String(s) => s,
                        other => other.to_string(),
                    };
                    Variable::new(k, value)
                })
                .collect()),
            _ => Err(DataError::JsonShape),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pairs(row: &[Variable]) -> Vec<(&str, &str)> {
        let mut v: Vec<_> = row
            .iter()
            .map(|v| (v.key.as_str(), v.value.as_str()))
            .collect();
        v.sort();
        v
    }

    #[test]
    fn csv_rows_become_variables() {
        let rows = parse("\u{feff}user, id\nalice,1\n\"bob, jr\",2\n", false).unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(pairs(&rows[0]), [("id", "1"), ("user", "alice")]);
        assert_eq!(pairs(&rows[1]), [("id", "2"), ("user", "bob, jr")]);
    }

    #[test]
    fn json_rows_become_variables() {
        let rows = parse(
            r#"[{"user":"a","n":3,"ok":true},{"user":"b","obj":{"x":1}}]"#,
            true,
        )
        .unwrap();
        assert_eq!(pairs(&rows[0]), [("n", "3"), ("ok", "true"), ("user", "a")]);
        assert_eq!(pairs(&rows[1]), [("obj", r#"{"x":1}"#), ("user", "b")]);
    }

    #[test]
    fn bad_data_reports_error() {
        assert!(matches!(
            parse("a,b\n1,2,3\n", false),
            Err(DataError::Csv(_))
        ));
        assert_eq!(parse("a,b\n", false), Err(DataError::Empty));
        assert_eq!(parse(r#"{"a":1}"#, true), Err(DataError::JsonShape));
        assert_eq!(parse("[1]", true), Err(DataError::JsonShape));
        assert!(matches!(parse("[", true), Err(DataError::Json(_))));
        assert_eq!(parse("[]", true), Err(DataError::Empty));
    }
}
