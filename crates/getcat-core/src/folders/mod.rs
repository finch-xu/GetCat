//! 文件夹树（`collections.json`）：已保存请求的多级分类。
//!
//! 文件夹是实体，请求通过 `SavedRequest.folder` 指向它；磁盘上请求文件仍平铺在 `requests/`，
//! 重命名 / 移动文件夹只改这一个文件。文件可能被手改或半途写坏，所以所有遍历都对环安全，
//! 加载后先 [`Collections::repair`] 成一棵合法的树。

use std::collections::HashSet;

use serde::{Deserialize, Serialize};

use crate::model::{AuthConfig, KeyValue, PostOp, PreOp, ScriptSlot, Source, Ulid};

pub mod effective;
pub mod migrate;

/// 文件夹名的字节上限（与变量名一致）。
pub const MAX_FOLDER_NAME_LEN: usize = 128;

/// 一个文件夹；`parent = None` 表示挂在根上。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Folder {
    pub id: Ulid,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub parent: Option<Ulid>,
    /// 同级排序键，小的在前；相同时按名字（大小写不敏感）。
    #[serde(default)]
    pub order: i64,
    /// 子请求继承的配置（base URL、鉴权、请求头、前后置操作），见 [`effective`]。
    #[serde(default, skip_serializing_if = "FolderConfig::is_empty")]
    pub config: FolderConfig,
    /// 从 OpenAPI 规范导入的根文件夹记着规范来源，供「从规范重新同步」。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<Source>,
}

/// 文件夹级配置：全部可选，空着就是「不提供」。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct FolderConfig {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub base_url: String,
    /// `Inherit` 表示继续向上层找。
    #[serde(default, skip_serializing_if = "AuthConfig::is_inherit")]
    pub auth: AuthConfig,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub headers: Vec<KeyValue>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pre_ops: Vec<PreOp>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub post_ops: Vec<PostOp>,
    #[serde(default, skip_serializing_if = "ScriptSlot::is_empty")]
    pub pre_script: ScriptSlot,
    #[serde(default, skip_serializing_if = "ScriptSlot::is_empty")]
    pub post_script: ScriptSlot,
    /// Optional Markdown documentation for this folder; omitted from JSON when empty.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
}

impl FolderConfig {
    pub fn is_empty(&self) -> bool {
        *self == FolderConfig::default()
    }
}

impl Folder {
    pub fn new(name: impl Into<String>, parent: Option<Ulid>) -> Folder {
        Folder {
            id: Ulid::generate(),
            name: name.into(),
            parent,
            order: 0,
            config: FolderConfig::default(),
            source: None,
        }
    }
}

/// `collections.json` 的顶层对象。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Collections {
    #[serde(default)]
    pub folders: Vec<Folder>,
}

/// 文件夹名归一化：trim 后非空、不超过 [`MAX_FOLDER_NAME_LEN`] 字节。
pub fn normalize_folder_name(name: &str) -> Option<String> {
    let name = name.trim();
    (!name.is_empty() && name.len() <= MAX_FOLDER_NAME_LEN).then(|| name.to_string())
}

/// 手改 JSON 产生的空白名修复后用的名字（数据层不做 i18n）。
pub const UNTITLED_FOLDER: &str = "Untitled";

/// 按字符边界截到不超过 `max` 字节，并去掉截断处留下的尾部空白。
pub fn truncate_name(name: &str, max: usize) -> &str {
    if name.len() <= max {
        return name;
    }
    let mut end = max;
    while !name.is_char_boundary(end) {
        end -= 1;
    }
    name[..end].trim_end()
}

/// `name (i)`，必要时截短 `name` 使总长不超过 [`MAX_FOLDER_NAME_LEN`]。
fn with_suffix(name: &str, i: u64) -> String {
    let suffix = format!(" ({i})");
    let base = truncate_name(name, MAX_FOLDER_NAME_LEN - suffix.len());
    format!("{base}{suffix}")
}

/// Zero-allocation case-insensitive string comparison matching `a.to_lowercase().cmp(&b.to_lowercase())`.
pub(crate) fn cmp_ignore_case(a: &str, b: &str) -> std::cmp::Ordering {
    if a.is_ascii() && b.is_ascii() {
        return a
            .bytes()
            .map(|c| c.to_ascii_lowercase())
            .cmp(b.bytes().map(|c| c.to_ascii_lowercase()));
    }
    a.chars()
        .flat_map(char::to_lowercase)
        .cmp(b.chars().flat_map(char::to_lowercase))
}

impl Collections {
    pub fn get(&self, id: Ulid) -> Option<&Folder> {
        self.folders.iter().find(|f| f.id == id)
    }

    pub fn get_mut(&mut self, id: Ulid) -> Option<&mut Folder> {
        self.folders.iter_mut().find(|f| f.id == id)
    }

    /// 某个父级下的直接子文件夹，按 `order`、再按名字（大小写不敏感）排序。
    pub fn children(&self, parent: Option<Ulid>) -> Vec<&Folder> {
        let mut out: Vec<&Folder> = self.folders.iter().filter(|f| f.parent == parent).collect();
        out.sort_by(|a, b| {
            a.order
                .cmp(&b.order)
                .then_with(|| cmp_ignore_case(&a.name, &b.name))
        });
        out
    }

    /// 从根到 `id` 的祖先链（含自身）；`None` 或不存在的 id 返回空。遇环截断。
    pub fn chain(&self, id: Option<Ulid>) -> Vec<Ulid> {
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        let mut cursor = id;
        while let Some(id) = cursor {
            let Some(folder) = self.get(id) else { break };
            if !seen.insert(id) {
                break;
            }
            out.push(id);
            cursor = folder.parent;
        }
        out.reverse();
        out
    }

    /// 界面上显示的路径：`A / B / C`。
    pub fn path_label(&self, id: Ulid) -> String {
        self.chain(Some(id))
            .into_iter()
            .filter_map(|id| self.get(id).map(|f| f.name.as_str()))
            .collect::<Vec<_>>()
            .join(" / ")
    }

    /// 全部子孙（不含自身），先序。
    pub fn descendants(&self, id: Ulid) -> Vec<Ulid> {
        let mut out = Vec::new();
        let mut seen = HashSet::from([id]);
        let mut stack: Vec<Ulid> = self.children(Some(id)).iter().rev().map(|f| f.id).collect();
        while let Some(next) = stack.pop() {
            if !seen.insert(next) {
                continue;
            }
            out.push(next);
            stack.extend(self.children(Some(next)).iter().rev().map(|f| f.id));
        }
        out
    }

    /// 把 `id` 挂到 `new_parent` 下是否会成环（含挂到自己下面）。
    pub fn would_cycle(&self, id: Ulid, new_parent: Option<Ulid>) -> bool {
        new_parent.is_some_and(|p| self.chain(Some(p)).contains(&id))
    }

    /// 祖先链上每层的配置（根 → 叶），供 [`effective::compose`] 用。
    pub fn config_chain(&self, folder: Option<Ulid>) -> Vec<(Ulid, &FolderConfig)> {
        self.chain(folder)
            .into_iter()
            .filter_map(|id| self.get(id).map(|f| (id, &f.config)))
            .collect()
    }

    /// 能否把 `id` 移到 `new_parent` 下：两端都存在、不成环、目标层没有同名（原地不动也算可以）。
    /// 侧栏拖放的高亮与实际移动用同一套判断，免得「亮了却放不进去」。
    pub fn can_move(&self, id: Ulid, new_parent: Option<Ulid>) -> bool {
        let Some(folder) = self.get(id) else {
            return false;
        };
        if folder.parent == new_parent {
            return true;
        }
        new_parent.is_none_or(|p| self.get(p).is_some())
            && !self.would_cycle(id, new_parent)
            && !self.sibling_name_taken(new_parent, &folder.name, Some(id))
    }

    /// 同一父级下是否已有同名文件夹（大小写不敏感），`except` 排除自身（重命名时）。
    pub fn sibling_name_taken(
        &self,
        parent: Option<Ulid>,
        name: &str,
        except: Option<Ulid>,
    ) -> bool {
        let name = name.trim().to_lowercase();
        self.folders.iter().any(|f| {
            f.parent == parent && Some(f.id) != except && f.name.trim().to_lowercase() == name
        })
    }

    /// 修成合法的树：重复 id 只留第一个；父级不存在或处在环上的节点挂到根。返回是否有改动。
    pub fn repair(&mut self) -> bool {
        let mut changed = false;
        let mut ids = HashSet::new();
        let before = self.folders.len();
        self.folders.retain(|f| ids.insert(f.id));
        changed |= self.folders.len() != before;
        for ix in 0..self.folders.len() {
            let Some(parent) = self.folders[ix].parent else {
                continue;
            };
            // 父级不存在，或沿父链走回自己（在环上）→ 挂到根；逐个处理，环被第一个节点打断
            let id = self.folders[ix].id;
            let dangling = !ids.contains(&parent);
            if dangling || self.chain(Some(parent)).contains(&id) {
                self.folders[ix].parent = None;
                changed = true;
            }
        }
        // 名字：空白 → Untitled，超长截断，同级重名（忽略大小写）加 " (n)" 后缀；保留先出现的那个
        let mut used: HashSet<(Option<Ulid>, String)> = HashSet::new();
        for f in &mut self.folders {
            let trimmed = truncate_name(f.name.trim(), MAX_FOLDER_NAME_LEN);
            let base = if trimmed.is_empty() {
                UNTITLED_FOLDER
            } else {
                trimmed
            };
            let free = |n: &str| !used.contains(&(f.parent, n.to_lowercase()));
            let name = if free(base) {
                base.to_string()
            } else {
                (2u64..)
                    .map(|i| with_suffix(base, i))
                    .find(|n| free(n))
                    .expect("计数器无上限，总能找到空位")
            };
            used.insert((f.parent, name.to_lowercase()));
            if f.name != name {
                f.name = name;
                changed = true;
            }
        }
        changed
    }

    /// `parent` 下与其他文件夹（排除 `except`）不冲突的名字：冲突时加 " (2)"、" (3)"…，
    /// 并截短前半部分使总长不超过 [`MAX_FOLDER_NAME_LEN`]。
    pub fn unique_name(&self, parent: Option<Ulid>, name: &str, except: Ulid) -> String {
        if !self.sibling_name_taken(parent, name, Some(except)) {
            return name.to_string();
        }
        (2u64..)
            .map(|i| with_suffix(name, i))
            .find(|n| !self.sibling_name_taken(parent, n, Some(except)))
            .expect("计数器无上限，总能找到空位")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{RequestDraft, SavedRequest};
    use crate::store::codec;

    #[test]
    fn folder_source_round_trips_and_is_omitted_when_none() {
        let plain = Folder::new("A", None);
        let json = serde_json::to_string(&plain).unwrap();
        assert!(!json.contains("source"), "{json}");
        let mut imported = Folder::new("Petstore", None);
        imported.source = Some(Source {
            kind: crate::model::SourceKind::OpenApi,
            spec: "/specs/petstore.yaml".into(),
            operation_id: None,
            server: None,
        });
        let json = serde_json::to_string(&imported).unwrap();
        let back: Folder = serde_json::from_str(&json).unwrap();
        assert_eq!(back, imported);
    }

    /// A ⊃ B ⊃ C
    fn abc() -> (Collections, Ulid, Ulid, Ulid) {
        let a = Folder::new("A", None);
        let b = Folder::new("B", Some(a.id));
        let c = Folder::new("C", Some(b.id));
        let ids = (a.id, b.id, c.id);
        (
            Collections {
                folders: vec![c, a, b],
            },
            ids.0,
            ids.1,
            ids.2,
        )
    }

    #[test]
    fn chain_is_root_to_leaf() {
        let (c, a, b, leaf) = abc();
        assert_eq!(c.chain(Some(leaf)), vec![a, b, leaf]);
        assert_eq!(c.chain(Some(a)), vec![a]);
        assert!(c.chain(None).is_empty());
        assert!(c.chain(Some(Ulid::generate())).is_empty());
        assert_eq!(c.path_label(leaf), "A / B / C");
    }

    #[test]
    fn can_move_rejects_cycles_and_name_clashes() {
        let (mut c, a, b, leaf) = abc();
        assert!(c.can_move(leaf, None));
        assert!(c.can_move(leaf, Some(a)));
        assert!(!c.can_move(a, Some(leaf)), "不能放进子孙");
        assert!(!c.can_move(Ulid::generate(), None), "文件夹不存在");
        assert!(!c.can_move(leaf, Some(Ulid::generate())), "目标不存在");
        assert!(c.can_move(leaf, Some(b)), "原地不动不算冲突");
        c.folders.push(Folder::new("c", None));
        assert!(!c.can_move(leaf, None), "根上已有同名（忽略大小写）");
    }

    #[test]
    fn unique_name_adds_suffix_within_length_limit() {
        let long = "x".repeat(MAX_FOLDER_NAME_LEN);
        let taken = Folder::new(long.clone(), None);
        let c = Collections {
            folders: vec![taken, Folder::new("Z", None)],
        };
        let other = Ulid::generate();
        assert_eq!(c.unique_name(None, "new", other), "new");
        assert_eq!(c.unique_name(None, "z", other), "z (2)");
        let renamed = c.unique_name(None, &long, other);
        assert!(renamed.len() <= MAX_FOLDER_NAME_LEN, "{}", renamed.len());
        assert!(renamed.ends_with(" (2)"));
        // 多字节字符按字符边界截
        let wide = "订".repeat(42); // 126 字节
        let c = Collections {
            folders: vec![Folder::new(wide.clone(), None)],
        };
        let renamed = c.unique_name(None, &wide, other);
        assert!(renamed.len() <= MAX_FOLDER_NAME_LEN && renamed.ends_with(" (2)"));
    }

    #[test]
    fn repair_fixes_blank_overlong_and_clashing_names() {
        let a = Folder::new("  ", None);
        let b = Folder::new("x".repeat(300), None);
        let c1 = Folder::new("Dup", None);
        let c2 = Folder::new("dup ", None);
        let (aid, bid, c2id) = (a.id, b.id, c2.id);
        let mut c = Collections {
            folders: vec![a, b, c1, c2],
        };
        assert!(c.repair());
        assert_eq!(c.get(aid).unwrap().name, UNTITLED_FOLDER);
        assert_eq!(c.get(bid).unwrap().name.len(), MAX_FOLDER_NAME_LEN);
        assert_eq!(c.get(c2id).unwrap().name, "dup (2)");
        assert!(!c.repair(), "修过之后幂等");
    }

    #[test]
    fn would_cycle_rejects_self_and_descendants() {
        let (c, a, b, leaf) = abc();
        assert!(c.would_cycle(a, Some(a)));
        assert!(c.would_cycle(a, Some(leaf)));
        assert!(c.would_cycle(b, Some(leaf)));
        assert!(!c.would_cycle(leaf, None));
        assert!(!c.would_cycle(leaf, Some(a)));
        assert_eq!(c.descendants(a), vec![b, leaf]);
    }

    #[test]
    fn children_sort_by_order_then_name() {
        let mut z = Folder::new("z", None);
        z.order = -1;
        let b = Folder::new("b", None);
        let a = Folder::new("A", None);
        let c = Collections {
            folders: vec![b.clone(), a.clone(), z.clone()],
        };
        let names: Vec<_> = c.children(None).iter().map(|f| f.name.clone()).collect();
        assert_eq!(names, ["z", "A", "b"]);
    }

    #[test]
    fn repair_breaks_cycles_and_dangling_parents() {
        let mut x = Folder::new("X", None);
        let mut y = Folder::new("Y", None);
        x.parent = Some(y.id);
        y.parent = Some(x.id);
        let z = Folder::new("Z", Some(Ulid::generate()));
        let (xid, yid, zid) = (x.id, y.id, z.id);
        let mut c = Collections {
            folders: vec![x, y, z],
        };
        assert!(c.repair());
        assert!(c.get(zid).unwrap().parent.is_none());
        assert!(c.get(xid).unwrap().parent.is_none() || c.get(yid).unwrap().parent.is_none());
        for id in [xid, yid, zid] {
            let chain = c.chain(Some(id));
            assert!(!chain.is_empty() && chain.len() <= 2);
            assert_eq!(*chain.last().unwrap(), id);
        }
        assert!(!c.repair(), "修好后再修不应有改动");
    }

    #[test]
    fn repair_dedupes_ids_keeping_first() {
        let a = Folder::new("first", None);
        let mut dup = a.clone();
        dup.name = "second".into();
        let mut c = Collections {
            folders: vec![a.clone(), dup],
        };
        assert!(c.repair());
        assert_eq!(c.folders.len(), 1);
        assert_eq!(c.folders[0].name, "first");
    }

    #[test]
    fn sibling_names_are_case_insensitive() {
        let orders = Folder::new("Orders", None);
        let sub = Folder::new("x", Some(orders.id));
        let oid = orders.id;
        let c = Collections {
            folders: vec![orders, sub.clone()],
        };
        assert!(c.sibling_name_taken(None, "orders", None));
        assert!(!c.sibling_name_taken(None, "orders", Some(oid)));
        assert!(!c.sibling_name_taken(Some(sub.id), "orders", None));
        assert!(c.sibling_name_taken(Some(oid), "X", None));
    }

    #[test]
    fn normalize_folder_name_trims_and_limits() {
        assert_eq!(normalize_folder_name("  a ").as_deref(), Some("a"));
        assert_eq!(normalize_folder_name("   "), None);
        assert_eq!(normalize_folder_name(&"x".repeat(129)), None);
        assert!(normalize_folder_name(&"x".repeat(128)).is_some());
    }

    #[test]
    fn auth_missing_reads_as_inherit_and_is_not_written() {
        let r: RequestDraft = serde_json::from_str(r#"{"method":"GET","url":"u"}"#).unwrap();
        assert_eq!(r.auth, crate::model::AuthConfig::Inherit);
        let json = serde_json::to_string(&r).unwrap();
        assert!(!json.contains("auth"), "{json}");
    }

    #[test]
    fn explicit_none_auth_is_written() {
        let r = RequestDraft {
            auth: crate::model::AuthConfig::None,
            ..RequestDraft::default()
        };
        let json = serde_json::to_string(&r).unwrap();
        assert!(json.contains(r#""auth":{"kind":"none"}"#), "{json}");
        let back: RequestDraft = serde_json::from_str(&json).unwrap();
        assert_eq!(back.auth, crate::model::AuthConfig::None);
    }

    #[test]
    fn folder_config_default_is_omitted() {
        let f = Folder::new("A", None);
        let json = serde_json::to_string(&f).unwrap();
        assert!(!json.contains("config"), "{json}");
        let back: Folder = serde_json::from_str(&json).unwrap();
        assert!(back.config.is_empty());
    }

    #[test]
    fn folder_config_roundtrip() {
        use crate::model::{AuthConfig, KeyValue};
        let mut f = Folder::new("A", None);
        f.config = FolderConfig {
            base_url: "https://api.test".into(),
            auth: AuthConfig::Bearer { token: "t".into() },
            headers: vec![KeyValue::new("X-A", "1")],
            ..FolderConfig::default()
        };
        assert!(!f.config.is_empty());
        let json = serde_json::to_string(&f).unwrap();
        let back: Folder = serde_json::from_str(&json).unwrap();
        assert_eq!(back, f);
    }

    #[test]
    fn saved_request_without_folder_omits_field() {
        let r = SavedRequest::new("r", RequestDraft::default());
        let json = String::from_utf8(codec::encode(&r).unwrap()).unwrap();
        assert!(!json.contains("\"folder\""), "{json}");
        assert!(!json.contains("\"group\""), "{json}");
    }

    #[test]
    fn folder_description_is_omitted_when_empty_and_round_trips() {
        let plain = Folder::new("Plain", None);
        let json = serde_json::to_string(&plain).unwrap();
        assert!(!json.contains("description"), "{json}");

        let legacy: Folder =
            serde_json::from_str(&format!(r#"{{"id":"{}","name":"Old"}}"#, plain.id)).unwrap();
        assert!(legacy.config.description.is_empty());

        let mut documented = Folder::new("Orders", None);
        documented.config.description = "# Orders\nHandles order placement.".into();
        assert!(!documented.config.is_empty());
        let json = serde_json::to_string(&documented).unwrap();
        let back: Folder = serde_json::from_str(&json).unwrap();
        assert_eq!(back, documented);
    }
}
