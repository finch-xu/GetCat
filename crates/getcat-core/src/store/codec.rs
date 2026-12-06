//! 版本化 JSON 文档：每个文件顶层带 `"version": N`；读取时按版本迁移，未知版本视为损坏。

use std::{fmt, io, path::PathBuf};

use serde::{
    Deserialize, Deserializer, Serialize, Serializer,
    de::{DeserializeOwned, IgnoredAny, MapAccess, SeqAccess, Visitor},
    ser::{SerializeMap, SerializeSeq},
};
use serde_json::Value;
use thiserror::Error;

/// 当前文件格式版本。字段增删靠 serde 默认值；结构性改动递增此值并在 `migrate` 中写迁移分支。
pub const FORMAT_VERSION: u64 = 1;

#[derive(Debug, Error)]
pub enum StoreError {
    #[error("Couldn't locate the data directory (no home directory)")]
    NoDataDir,
    #[error("Data directory is not writable: {path} ({source})")]
    Unwritable {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("I/O error: {0}")]
    Io(#[from] io::Error),
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("Missing version field")]
    MissingVersion,
    #[error("Unsupported file version {0} (current {FORMAT_VERSION})")]
    UnsupportedVersion(u64),
}

/// 序列化为美化 JSON（键按字母序，末尾换行），顶层注入 `"version"`。文档必须是 JSON 对象。
pub fn encode<T: Serialize>(value: &T) -> Result<Vec<u8>, StoreError> {
    let mut doc = serde_json::to_value(value)?;
    match &mut doc {
        Value::Object(map) => {
            map.insert("version".into(), Value::from(FORMAT_VERSION));
        }
        _ => {
            return Err(StoreError::Json(
                <serde_json::Error as serde::ser::Error>::custom("document must be a JSON object"),
            ));
        }
    }
    let mut bytes = serde_json::to_vec_pretty(&SortedValue(&doc))?;
    bytes.push(b'\n');
    Ok(bytes)
}

/// 递归按键的字典序序列化每个对象，使输出与 `serde_json` 是否启用 `preserve_order`
/// feature（例如通过 gpui → schemars 的 feature unification）无关，始终按字母序落盘。
struct SortedValue<'a>(&'a Value);

impl Serialize for SortedValue<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self.0 {
            Value::Object(map) => {
                let mut entries: Vec<(&str, &Value)> =
                    map.iter().map(|(k, v)| (k.as_str(), v)).collect();
                entries.sort_unstable_by_key(|(k, _)| *k);
                let mut state = serializer.serialize_map(Some(entries.len()))?;
                for (k, v) in entries {
                    state.serialize_entry(k, &SortedValue(v))?;
                }
                state.end()
            }
            Value::Array(items) => {
                let mut state = serializer.serialize_seq(Some(items.len()))?;
                for item in items {
                    state.serialize_element(&SortedValue(item))?;
                }
                state.end()
            }
            other => other.serialize(serializer),
        }
    }
}

/// Zero-allocation scanner for the top-level `"version"` u64 field.
struct TopLevelVersion(Option<u64>);

enum VersionKey {
    Version,
    Other,
}

impl<'de> Deserialize<'de> for VersionKey {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct KeyVisitor;
        impl Visitor<'_> for KeyVisitor {
            type Value = VersionKey;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a JSON object key")
            }

            fn visit_str<E>(self, v: &str) -> Result<Self::Value, E> {
                Ok(if v == "version" {
                    VersionKey::Version
                } else {
                    VersionKey::Other
                })
            }
        }
        deserializer.deserialize_str(KeyVisitor)
    }
}

struct OptU64(Option<u64>);

impl<'de> Deserialize<'de> for OptU64 {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct ValVisitor;
        impl<'de> Visitor<'de> for ValVisitor {
            type Value = OptU64;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("any JSON value")
            }

            fn visit_u64<E>(self, v: u64) -> Result<Self::Value, E> {
                Ok(OptU64(Some(v)))
            }

            fn visit_i64<E>(self, v: i64) -> Result<Self::Value, E> {
                Ok(OptU64(u64::try_from(v).ok()))
            }

            fn visit_f64<E>(self, _: f64) -> Result<Self::Value, E> {
                Ok(OptU64(None))
            }

            fn visit_bool<E>(self, _: bool) -> Result<Self::Value, E> {
                Ok(OptU64(None))
            }

            fn visit_str<E>(self, _: &str) -> Result<Self::Value, E> {
                Ok(OptU64(None))
            }

            fn visit_unit<E>(self) -> Result<Self::Value, E> {
                Ok(OptU64(None))
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                while seq.next_element::<IgnoredAny>()?.is_some() {}
                Ok(OptU64(None))
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
                Ok(OptU64(None))
            }
        }
        deserializer.deserialize_any(ValVisitor)
    }
}

impl<'de> Deserialize<'de> for TopLevelVersion {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct RootVisitor;
        impl<'de> Visitor<'de> for RootVisitor {
            type Value = TopLevelVersion;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("any JSON value")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut version = None;
                while let Some(key) = map.next_key::<VersionKey>()? {
                    match key {
                        VersionKey::Version => version = map.next_value::<OptU64>()?.0,
                        VersionKey::Other => {
                            map.next_value::<IgnoredAny>()?;
                        }
                    }
                }
                Ok(TopLevelVersion(version))
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                while seq.next_element::<IgnoredAny>()?.is_some() {}
                Ok(TopLevelVersion(None))
            }

            fn visit_bool<E>(self, _: bool) -> Result<Self::Value, E> {
                Ok(TopLevelVersion(None))
            }

            fn visit_i64<E>(self, _: i64) -> Result<Self::Value, E> {
                Ok(TopLevelVersion(None))
            }

            fn visit_u64<E>(self, _: u64) -> Result<Self::Value, E> {
                Ok(TopLevelVersion(None))
            }

            fn visit_f64<E>(self, _: f64) -> Result<Self::Value, E> {
                Ok(TopLevelVersion(None))
            }

            fn visit_str<E>(self, _: &str) -> Result<Self::Value, E> {
                Ok(TopLevelVersion(None))
            }

            fn visit_unit<E>(self) -> Result<Self::Value, E> {
                Ok(TopLevelVersion(None))
            }
        }
        deserializer.deserialize_any(RootVisitor)
    }
}

/// 读取：先取 `version`，交给 `migrate` 改写到当前结构，再反序列化。未知字段忽略、缺失字段取默认值。
pub fn decode<T: DeserializeOwned>(bytes: &[u8]) -> Result<T, StoreError> {
    let version = serde_json::from_slice::<TopLevelVersion>(bytes)?
        .0
        .ok_or(StoreError::MissingVersion)?;
    if version == FORMAT_VERSION {
        return Ok(serde_json::from_slice(bytes)?);
    }
    let value: Value = serde_json::from_slice(bytes)?;
    let value = migrate(version, value)?;
    Ok(serde_json::from_value(value)?)
}

/// 显式迁移函数：新增版本时在此添加 `v => { 改写 value }` 分支。未知版本视为损坏（调用方会隔离文件）。
fn migrate(version: u64, value: Value) -> Result<Value, StoreError> {
    match version {
        FORMAT_VERSION => Ok(value),
        other => Err(StoreError::UnsupportedVersion(other)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{KeyValue, Method, RequestDraft, SavedRequest, WorkspaceState};

    #[test]
    fn encode_stamps_version_and_decode_roundtrips() {
        let req = SavedRequest::new(
            "x",
            RequestDraft {
                method: Method::Post,
                ..Default::default()
            },
        );
        let bytes = encode(&req).unwrap();
        let text = std::str::from_utf8(&bytes).unwrap();
        assert!(text.contains("\"version\": 1"), "{text}");
        assert!(text.ends_with('\n'));
        let back: SavedRequest = decode(&bytes).unwrap();
        assert_eq!(back, req);
    }

    #[test]
    fn decode_rejects_missing_version() {
        let err = decode::<WorkspaceState>(b"{}").unwrap_err();
        assert!(matches!(err, StoreError::MissingVersion), "{err:?}");
    }

    #[test]
    fn decode_rejects_unknown_version() {
        let err = decode::<WorkspaceState>(br#"{"version": 2}"#).unwrap_err();
        assert!(matches!(err, StoreError::UnsupportedVersion(2)), "{err:?}");
    }

    #[test]
    fn decode_ignores_unknown_fields_and_fills_defaults() {
        let ws: WorkspaceState =
            decode(br#"{"version": 1, "sidebar_collapsed": false, "future_field": [1, 2]}"#)
                .unwrap();
        assert!(!ws.sidebar_collapsed);
        assert!(ws.tab_order.is_empty());
    }

    #[test]
    fn decode_reports_invalid_json() {
        let err = decode::<WorkspaceState>(b"{not json").unwrap_err();
        assert!(matches!(err, StoreError::Json(_)), "{err:?}");
    }

    #[test]
    fn encode_rejects_non_object_documents() {
        assert!(matches!(encode(&5u32), Err(StoreError::Json(_))));
    }

    /// 键必须按字母序落盘，与 `serde_json` 是否启用 `preserve_order` feature 无关
    /// （真实 app 构建中 gpui → schemars 的 feature unification 会打开它）。
    #[test]
    fn encode_sorts_keys_deterministically_regardless_of_serde_json_features() {
        let bytes = encode(&WorkspaceState::default()).unwrap();
        let text = std::str::from_utf8(&bytes).unwrap();
        let expected = "{\n  \"active\": null,\n  \"sidebar_collapsed\": true,\n  \"sidebar_width\": null,\n  \"split\": \"horizontal\",\n  \"tab_order\": [],\n  \"tab_rows\": 1,\n  \"theme\": \"system\",\n  \"version\": 1\n}\n";
        assert_eq!(text, expected);
    }

    #[test]
    fn encode_sorts_nested_object_keys() {
        let req = SavedRequest::new(
            "x",
            RequestDraft {
                headers: vec![KeyValue::new("X-Test", "1")],
                ..Default::default()
            },
        );
        let bytes = encode(&req).unwrap();
        let text = std::str::from_utf8(&bytes).unwrap();
        let enabled_pos = text.find("\"enabled\"").expect("enabled key present");
        let key_pos = text.find("\"key\"").expect("key key present");
        let value_pos = text.find("\"value\"").expect("value key present");
        assert!(enabled_pos < key_pos, "{text}");
        assert!(key_pos < value_pos, "{text}");
    }

    #[test]
    fn decode_rejects_non_object_and_non_u64_version() {
        for raw in [
            b"5".as_slice(),
            b"[]",
            b"null",
            b"true",
            br#""hello""#,
            br#"{"version":"1"}"#,
            br#"{"version":-1}"#,
            br#"{"version":1.5}"#,
            br#"{"version":null}"#,
            br#"{"version":{"nested":1}}"#,
            br#"{"version":[1]}"#,
        ] {
            let err = decode::<WorkspaceState>(raw).unwrap_err();
            assert!(
                matches!(err, StoreError::MissingVersion),
                "expected MissingVersion for {:?}, got {err:?}",
                String::from_utf8_lossy(raw)
            );
        }
        // Version field at the end of the object after nested values still decodes on fast path.
        let ws: WorkspaceState =
            decode(br#"{"sidebar_collapsed":false,"extra":{"a":[1,2,3]},"version":1}"#).unwrap();
        assert!(!ws.sidebar_collapsed);
    }
}
