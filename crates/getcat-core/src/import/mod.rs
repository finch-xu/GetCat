//! 把别处的请求描述读进 [`RequestDraft`]，与 [`crate::codegen`]（出）方向相反。
//!
//! 两边共用一条判据：**只搬「这条请求是什么」，不搬「怎么发」**。TLS 校验、
//! 重定向、超时这些是 GetCat 的运行时设置，`codegen` 刻意不生成它们，
//! 这里也刻意不读它们——读进来只会和用户在设置里的选择打架。

pub mod bruno;
pub mod bundle;
pub mod curl;
pub mod har;
pub mod insomnia;
pub mod openapi;
pub mod postman;

use bundle::{ImportBundle, ImportError, ImportFormat};

/// 识别格式并导入一个集合 / 规范文件。`spec_path` 记进请求与根文件夹的来源（OpenAPI 重新同步要用）。
pub fn import_collection(
    text: &str,
    spec_path: Option<&str>,
) -> Result<(ImportFormat, ImportBundle), ImportError> {
    let (format, value) = bundle::detect(text)?;
    let bundle = match format {
        ImportFormat::Postman => postman::import(&value, spec_path)?,
        ImportFormat::OpenApi3 => openapi::import(&value, spec_path)?,
        ImportFormat::Swagger2 => {
            openapi::import(&openapi::swagger2::to_openapi3(&value), spec_path)?
        }
        ImportFormat::Insomnia => insomnia::import(&value, spec_path)?,
        ImportFormat::Har => har::import(&value, spec_path)?,
        ImportFormat::Bruno => bruno::import(&value, spec_path)?,
    };
    Ok((format, bundle))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn import_collection_dispatches_by_format() {
        let cases = [
            (
                include_str!("../../tests/fixtures/postman_sample.json"),
                ImportFormat::Postman,
                6,
            ),
            (
                include_str!("../../tests/fixtures/petstore.yaml"),
                ImportFormat::OpenApi3,
                7,
            ),
            (
                include_str!("../../tests/fixtures/petstore_swagger2.yaml"),
                ImportFormat::Swagger2,
                4,
            ),
            (
                r#"{"_type":"export","__export_format":4,"resources":[{"_id":"w","name":"W","_type":"workspace"},{"_id":"r","parentId":"w","name":"Ping","_type":"request","method":"GET","url":"https://example.com/ping"}]}"#,
                ImportFormat::Insomnia,
                1,
            ),
            (
                r#"{"log":{"version":"1.2","entries":[{"request":{"method":"GET","url":"https://example.com/ping","headers":[]}}]}}"#,
                ImportFormat::Har,
                1,
            ),
            (
                "meta {\n  name: Ping\n}\n\nget {\n  url: https://example.com/ping\n}\n",
                ImportFormat::Bruno,
                1,
            ),
        ];
        for (text, format, count) in cases {
            let (got, bundle) = import_collection(text, None).unwrap();
            assert_eq!(got, format);
            assert_eq!(bundle.requests.len(), count);
        }
        assert_eq!(
            import_collection(r#"{"a":1}"#, None).unwrap_err(),
            ImportError::UnknownFormat
        );
    }
}
