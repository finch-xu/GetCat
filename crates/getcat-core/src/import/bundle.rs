//! 集合导入（Postman / OpenAPI / Swagger）的公共结果与格式识别。
//!
//! 各格式的解析器都产出同一个 [`ImportBundle`]：一棵新文件夹子树 + 其中的请求 + 文件夹变量，
//! 外加没能原样搬过来的东西（[`ImportWarning`]）。落地（去重根文件夹名、写盘）由 app 层做。

use std::collections::BTreeMap;

use crate::folders::Folder;
use crate::model::{SavedRequest, Ulid, Variable};

/// 一次导入的全部结果。`folders[0]` 是根文件夹，其余都在它的子树里。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ImportBundle {
    pub folders: Vec<Folder>,
    pub requests: Vec<SavedRequest>,
    pub folder_vars: BTreeMap<Ulid, Vec<Variable>>,
    pub warnings: Vec<ImportWarning>,
}

impl ImportBundle {
    pub fn root(&self) -> Option<&Folder> {
        self.folders.first()
    }
}

/// 没能原样搬过来的一处。`location` 是「文件夹 / 请求」路径，便于用户回原文件里找。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportWarning {
    pub location: String,
    pub kind: WarningKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WarningKind {
    /// Postman 的 pre-request / test 脚本：GetCat 不执行脚本，没有导入。
    ScriptSkipped,
    /// 认不出的鉴权类型（参数是类型名），已按「继承」处理。
    UnsupportedAuth(String),
    /// 表达不了的请求体（参数是 mode / 媒体类型）。
    UnsupportedBody(String),
    /// 其它表达不了的东西（cookie 参数、openIdConnect、外部 $ref 等）。
    Unsupported(String),
}

/// 识别出的文件格式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImportFormat {
    Postman,
    OpenApi3,
    Swagger2,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ImportError {
    #[error("JSON: {0}")]
    Json(String),
    #[error("YAML: {0}")]
    Yaml(String),
    /// 解析得出来，但既不是 Postman 集合也不是 OpenAPI / Swagger。
    #[error("unrecognized format")]
    UnknownFormat,
    /// 格式认出来了，但内容不对（缺必需字段等）。
    #[error("{0}")]
    Invalid(String),
}

/// 读成 JSON 值并识别格式。先按 JSON 解析，失败再按 YAML（OpenAPI 常用 YAML）。
pub fn detect(text: &str) -> Result<(ImportFormat, serde_json::Value), ImportError> {
    let value = match serde_json::from_str::<serde_json::Value>(text) {
        Ok(v) => v,
        Err(json_err) => match serde_yaml_ng::from_str::<serde_json::Value>(text) {
            Ok(v) => v,
            Err(yaml_err) => {
                // 看起来像 JSON 就报 JSON 的错，行列号对得上
                return Err(if text.trim_start().starts_with('{') {
                    ImportError::Json(json_err.to_string())
                } else {
                    ImportError::Yaml(yaml_err.to_string())
                });
            }
        },
    };
    let format = format_of(&value).ok_or(ImportError::UnknownFormat)?;
    Ok((format, value))
}

fn format_of(value: &serde_json::Value) -> Option<ImportFormat> {
    let obj = value.as_object()?;
    if let Some(v) = obj.get("openapi").and_then(|v| v.as_str()) {
        return v.trim().starts_with('3').then_some(ImportFormat::OpenApi3);
    }
    if obj.get("swagger").and_then(|v| v.as_str()).map(str::trim) == Some("2.0") {
        return Some(ImportFormat::Swagger2);
    }
    let info = obj.get("info")?.as_object()?;
    let schema = info.get("schema").and_then(|v| v.as_str()).unwrap_or("");
    let postman = schema.contains("getpostman.com") || info.contains_key("_postman_id");
    (postman && obj.get("item").is_some_and(|v| v.is_array())).then_some(ImportFormat::Postman)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_postman_collection() {
        let text = r#"{"info":{"name":"A","schema":"https://schema.getpostman.com/json/collection/v2.1.0/collection.json"},"item":[]}"#;
        assert_eq!(detect(text).unwrap().0, ImportFormat::Postman);
        // 没有 schema 但有 _postman_id 的老导出也认
        let text = r#"{"info":{"name":"A","_postman_id":"x"},"item":[]}"#;
        assert_eq!(detect(text).unwrap().0, ImportFormat::Postman);
    }

    #[test]
    fn detects_openapi3_json_and_yaml() {
        let json = r#"{"openapi":"3.1.0","info":{"title":"T","version":"1"},"paths":{}}"#;
        assert_eq!(detect(json).unwrap().0, ImportFormat::OpenApi3);
        let yaml = "openapi: 3.0.3\ninfo:\n  title: T\n  version: '1'\npaths: {}\n";
        let (format, value) = detect(yaml).unwrap();
        assert_eq!(format, ImportFormat::OpenApi3);
        assert_eq!(value["info"]["title"], "T");
    }

    #[test]
    fn detects_swagger2() {
        let yaml = "swagger: '2.0'\ninfo:\n  title: T\npaths: {}\n";
        assert_eq!(detect(yaml).unwrap().0, ImportFormat::Swagger2);
    }

    #[test]
    fn rejects_unknown_and_broken_input() {
        assert_eq!(
            detect(r#"{"hello":"world"}"#).unwrap_err(),
            ImportError::UnknownFormat
        );
        assert!(matches!(
            detect("{ broken").unwrap_err(),
            ImportError::Json(_)
        ));
        assert!(matches!(
            detect("a: [unclosed\n").unwrap_err(),
            ImportError::Yaml(_)
        ));
        // OpenAPI 2.x 这种写法不存在，openapi 字段不是 3 开头的不认
        assert_eq!(
            detect(r#"{"openapi":"4.0"}"#).unwrap_err(),
            ImportError::UnknownFormat
        );
    }
}
