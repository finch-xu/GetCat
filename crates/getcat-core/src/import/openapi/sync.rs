//! 从规范重新同步：拿重新导入的结果和工作区里已有的请求比对，算出新增 / 变更 / 删除。
//!
//! 按 `source.operation_id` 匹配根文件夹子树里的请求。合并时**用户的东西优先**：名字、
//! 鉴权、前后置操作、参数值都保留；规范决定的是 method、URL、有哪些参数。规范里消失的
//! 参数不删——工作区不记得哪些行是规范给的、哪些是用户自己加的，删错了就是丢数据。
//! 规范里消失的整个 operation 只列出来，不自动删除。

use std::collections::HashMap;

use crate::folders::{Collections, Folder};
use crate::import::bundle::ImportBundle;
use crate::model::{BodyKind, KeyValue, RawFormat, SavedRequest, SourceKind, Ulid, now_ms};
use crate::url::extract_path_params;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncPlan {
    pub root: Ulid,
    /// 规范的 servers[0] 变了、且新地址非空、与当前 base URL 不同时，提议的新 base URL。
    pub base_url: Option<String>,
    /// 规范的 servers[0] 与上次记下的不同：应用时记到根文件夹的来源里。
    pub spec_server: Option<String>,
    /// 要新建的 tag 文件夹（父级是根文件夹）。
    pub new_folders: Vec<Folder>,
    /// 新增的请求，folder 已指向现有或 `new_folders` 里的文件夹。
    pub added: Vec<SavedRequest>,
    pub changed: Vec<SyncChange>,
    /// 规范里已经没有的请求：(id, 名字)。
    pub removed: Vec<(Ulid, String)>,
}

impl SyncPlan {
    pub fn is_empty(&self) -> bool {
        self.base_url.is_none()
            && self.added.is_empty()
            && self.changed.is_empty()
            && self.removed.is_empty()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncChange {
    /// 合并后的请求（id 不变），直接替换原来的。
    pub merged: SavedRequest,
    pub diff: Vec<DiffLine>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParamPlace {
    Query,
    Header,
    Path,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiffLine {
    Method {
        from: String,
        to: String,
    },
    Url {
        from: String,
        to: String,
    },
    ParamAdded {
        place: ParamPlace,
        key: String,
    },
    Body {
        from: &'static str,
        to: &'static str,
    },
}

pub fn plan(
    root: Ulid,
    tree: &Collections,
    existing: &[SavedRequest],
    fresh: &ImportBundle,
) -> SyncPlan {
    let mut subtree = tree.descendants(root);
    subtree.push(root);
    let mut by_op: HashMap<&str, &SavedRequest> = HashMap::new();
    for r in existing
        .iter()
        .filter(|r| r.folder.is_some_and(|f| subtree.contains(&f)))
    {
        if let Some(op) = r
            .source
            .as_ref()
            .filter(|s| s.kind == SourceKind::OpenApi)
            .and_then(|s| s.operation_id.as_deref())
        {
            by_op.entry(op).or_insert(r);
        }
    }
    let fresh_root = fresh.root().map(|f| f.id);
    let current_base = tree
        .get(root)
        .map(|f| f.config.base_url.clone())
        .unwrap_or_default();
    // 上次记下的规范地址；没记过（旧数据）时退回当前 base URL
    let recorded = tree
        .get(root)
        .and_then(|f| f.source.as_ref())
        .and_then(|s| s.server.clone())
        .unwrap_or_else(|| current_base.clone());
    let fresh_server = fresh
        .root()
        .map(|f| f.config.base_url.clone())
        .unwrap_or_default();
    let spec_server = (fresh_server != recorded).then(|| fresh_server.clone());
    // 只有规范自己换了地址才提议改；规范去掉 servers（空）时不清空用户的 base URL
    let base_url = spec_server
        .clone()
        .filter(|s| !s.is_empty() && *s != current_base);

    let mut plan = SyncPlan {
        root,
        base_url,
        spec_server,
        new_folders: Vec::new(),
        added: Vec::new(),
        changed: Vec::new(),
        removed: Vec::new(),
    };
    let mut seen: Vec<&str> = Vec::new();
    for incoming in &fresh.requests {
        let Some(op) = incoming
            .source
            .as_ref()
            .and_then(|s| s.operation_id.as_deref())
        else {
            continue;
        };
        seen.push(op);
        match by_op.get(op) {
            Some(current) => {
                let (merged, diff) = merge(current, incoming);
                if !diff.is_empty() {
                    plan.changed.push(SyncChange { merged, diff });
                }
            }
            None => {
                let mut added = incoming.clone();
                added.folder = Some(match incoming.folder {
                    Some(f) if Some(f) != fresh_root => {
                        let name = fresh
                            .folders
                            .iter()
                            .find(|x| x.id == f)
                            .map(|x| x.name.clone())
                            .unwrap_or_default();
                        plan.tag_folder(tree, &name)
                    }
                    _ => root,
                });
                plan.added.push(added);
            }
        }
    }
    let mut removed: Vec<(Ulid, String)> = by_op
        .iter()
        .filter(|(op, _)| !seen.contains(op))
        .map(|(_, r)| (r.id, r.name.clone()))
        .collect();
    removed.sort_by(|a, b| a.1.cmp(&b.1));
    plan.removed = removed;
    plan
}

impl SyncPlan {
    /// 根文件夹下同名（忽略大小写）的子文件夹；没有就记一个要新建的。
    fn tag_folder(&mut self, tree: &Collections, name: &str) -> Ulid {
        let wanted = name.trim().to_lowercase();
        if let Some(f) = tree
            .children(Some(self.root))
            .into_iter()
            .find(|f| f.name.to_lowercase() == wanted)
        {
            return f.id;
        }
        if let Some(f) = self
            .new_folders
            .iter()
            .find(|f| f.name.to_lowercase() == wanted)
        {
            return f.id;
        }
        let mut folder = Folder::new(name.trim(), Some(self.root));
        folder.order = i64::MAX / 2 + self.new_folders.len() as i64;
        let id = folder.id;
        self.new_folders.push(folder);
        id
    }
}

/// 合并一条请求，返回 (合并结果, 与原请求相比规范带来的差异)。
fn merge(current: &SavedRequest, incoming: &SavedRequest) -> (SavedRequest, Vec<DiffLine>) {
    let mut diff = Vec::new();
    let mut merged = current.clone();
    let (cur, new) = (&current.draft, &incoming.draft);
    if cur.method != new.method {
        diff.push(DiffLine::Method {
            from: cur.method.as_str().into(),
            to: new.method.as_str().into(),
        });
        merged.draft.method = new.method;
    }
    if cur.url.trim() != new.url.trim() {
        diff.push(DiffLine::Url {
            from: cur.url.clone(),
            to: new.url.clone(),
        });
        merged.draft.url = new.url.clone();
    }
    merged.draft.params = union_rows(
        &cur.params,
        &new.params,
        false,
        ParamPlace::Query,
        &mut diff,
    );
    merged.draft.headers = union_rows(
        &cur.headers,
        &new.headers,
        true,
        ParamPlace::Header,
        &mut diff,
    );
    // 路径参数由 URL 决定：URL 里有的名字，旧值优先
    let mut path_params = Vec::new();
    for name in extract_path_params(&merged.draft.url) {
        let row = cur
            .path_params
            .iter()
            .find(|p| p.key == name)
            .cloned()
            .or_else(|| new.path_params.iter().find(|p| p.key == name).cloned())
            .unwrap_or_else(|| KeyValue::new(name.clone(), ""));
        if !cur.path_params.iter().any(|p| p.key == name) {
            diff.push(DiffLine::ParamAdded {
                place: ParamPlace::Path,
                key: name.clone(),
            });
        }
        path_params.push(row);
    }
    merged.draft.path_params = path_params;
    let (from, to) = (body_kind(&cur.body), body_kind(&new.body));
    if from != to {
        diff.push(DiffLine::Body { from, to });
        merged.draft.body = new.body.clone();
    }
    if !diff.is_empty() {
        merged.source = incoming.source.clone();
        merged.updated_at = now_ms();
    }
    (merged, diff)
}

/// 旧行全保留（值、启用、备注都是用户的），规范新出现的键追加在后面。
fn union_rows(
    current: &[KeyValue],
    incoming: &[KeyValue],
    case_insensitive: bool,
    place: ParamPlace,
    diff: &mut Vec<DiffLine>,
) -> Vec<KeyValue> {
    let same = |a: &str, b: &str| {
        if case_insensitive {
            a.eq_ignore_ascii_case(b)
        } else {
            a == b
        }
    };
    let mut out = current.to_vec();
    for row in incoming {
        if !current.iter().any(|c| same(&c.key, &row.key)) {
            diff.push(DiffLine::ParamAdded {
                place,
                key: row.key.clone(),
            });
            out.push(row.clone());
        }
    }
    out
}

/// 请求体种类的稳定名字（界面翻译用作 key 的一部分）。
pub fn body_kind(body: &BodyKind) -> &'static str {
    match body {
        BodyKind::None => "none",
        BodyKind::Raw {
            format: RawFormat::Json,
            ..
        } => "json",
        BodyKind::Raw {
            format: RawFormat::Xml,
            ..
        } => "xml",
        BodyKind::Raw {
            format: RawFormat::Text,
            ..
        } => "text",
        BodyKind::FormData { .. } => "form_data",
        BodyKind::FormUrlEncoded { .. } => "urlencoded",
        BodyKind::Binary { .. } => "binary",
        BodyKind::GraphQl { .. } => "graphql",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::import::bundle::detect;
    use crate::import::openapi::import;
    use crate::model::{AuthConfig, Method};
    use serde_json::{Value, json};

    fn spec(paths: Value) -> ImportBundle {
        let doc = json!({
            "openapi": "3.0.0",
            "info": {"title": "API", "version": "1"},
            "servers": [{"url": "https://api.example.com"}],
            "paths": paths,
        });
        import(&doc, Some("/s.json")).unwrap()
    }

    /// 把首次导入的结果当成工作区现状；请求排成 [list, create, old] 便于按下标取。
    fn workspace(b: &ImportBundle) -> (Collections, Vec<SavedRequest>) {
        let mut requests = b.requests.clone();
        requests.sort_by_key(|r| ["list", "create", "old"].iter().position(|n| *n == r.name));
        (
            Collections {
                folders: b.folders.clone(),
            },
            requests,
        )
    }

    fn v1() -> ImportBundle {
        spec(json!({
            "/pets": {
                "get": {"operationId": "list", "tags": ["pets"], "parameters": [
                    {"name": "limit", "in": "query", "example": "10"}]},
                "post": {"operationId": "create", "tags": ["pets"], "requestBody": {"content": {
                    "application/json": {"example": {"name": "a"}}}}}
            },
            "/old": {"get": {"operationId": "old"}}
        }))
    }

    #[test]
    fn sync_unchanged_is_empty() {
        let first = v1();
        let (tree, existing) = workspace(&first);
        let again = v1();
        let p = plan(first.folders[0].id, &tree, &existing, &again);
        assert!(p.is_empty(), "{p:?}");
    }

    #[test]
    fn sync_detects_added_changed_removed() {
        let first = v1();
        let (tree, existing) = workspace(&first);
        let mut next = spec(json!({
            "/pets": {
                "get": {"operationId": "list", "tags": ["pets"], "parameters": [
                    {"name": "limit", "in": "query", "example": "10"},
                    {"name": "offset", "in": "query"},
                    {"name": "X-Req", "in": "header"}]},
                "put": {"operationId": "create", "tags": ["pets"], "requestBody": {"content": {
                    "application/x-www-form-urlencoded": {"schema": {"properties": {"name": {"type": "string"}}}}}}}
            },
            "/pets/{id}": {"get": {"operationId": "show", "tags": ["pets"]}}
        }));
        next.folders[0].config.base_url = "https://v2.example.com".into();
        next.folders[0].source.as_mut().unwrap().server = Some("https://v2.example.com".into());
        let p = plan(first.folders[0].id, &tree, &existing, &next);
        assert_eq!(p.base_url.as_deref(), Some("https://v2.example.com"));
        assert_eq!(p.added.len(), 1);
        assert_eq!(p.added[0].name, "show");
        // 落进已有的 pets 文件夹，不新建
        assert!(p.new_folders.is_empty());
        assert_eq!(p.added[0].folder, existing[0].folder);
        assert_eq!(p.removed, vec![(existing[2].id, "old".to_string())]);
        let list = p.changed.iter().find(|c| c.merged.name == "list").unwrap();
        assert_eq!(
            list.diff,
            vec![
                DiffLine::ParamAdded {
                    place: ParamPlace::Query,
                    key: "offset".into()
                },
                DiffLine::ParamAdded {
                    place: ParamPlace::Header,
                    key: "X-Req".into()
                }
            ]
        );
        let create = p
            .changed
            .iter()
            .find(|c| c.merged.name == "create")
            .unwrap();
        assert_eq!(
            create.diff,
            vec![
                DiffLine::Method {
                    from: "POST".into(),
                    to: "PUT".into()
                },
                DiffLine::Body {
                    from: "json",
                    to: "urlencoded"
                }
            ]
        );
        assert_eq!(create.merged.draft.method, Method::Put);
        assert_eq!(create.merged.id, existing[1].id);
    }

    #[test]
    fn sync_merge_keeps_user_values() {
        let first = v1();
        let (tree, mut existing) = workspace(&first);
        // 用户改过的东西
        let list = &mut existing[0];
        list.name = "My list".into();
        list.draft.params[0].value = "50".into();
        list.draft.params[0].enabled = true;
        list.draft.params.push(KeyValue::new("mine", "1"));
        list.draft.auth = AuthConfig::Bearer { token: "t".into() };
        let create = &mut existing[1];
        create.draft.body = BodyKind::Raw {
            format: RawFormat::Json,
            text: "{\"name\": \"rex\"}".into(),
        };
        let next = spec(json!({
            "/v2/pets": {
                "get": {"operationId": "list", "tags": ["pets"], "parameters": [
                    {"name": "limit", "in": "query", "example": "10"}]},
                "post": {"operationId": "create", "tags": ["pets"], "requestBody": {"content": {
                    "application/json": {"example": {"name": "changed"}}}}}
            },
            "/old": {"get": {"operationId": "old"}}
        }));
        let p = plan(first.folders[0].id, &tree, &existing, &next);
        let list = p
            .changed
            .iter()
            .find(|c| c.merged.id == existing[0].id)
            .unwrap();
        assert_eq!(
            list.diff,
            vec![DiffLine::Url {
                from: "/pets".into(),
                to: "/v2/pets".into()
            }]
        );
        let m = &list.merged;
        assert_eq!(m.name, "My list");
        assert_eq!(m.draft.url, "/v2/pets");
        assert_eq!(m.draft.params[0].value, "50");
        assert!(m.draft.params[0].enabled);
        assert_eq!(m.draft.params[1].key, "mine");
        assert_eq!(m.draft.auth, AuthConfig::Bearer { token: "t".into() });
        // 同种请求体保留用户写的
        let create = p
            .changed
            .iter()
            .find(|c| c.merged.id == existing[1].id)
            .unwrap();
        assert!(
            matches!(&create.merged.draft.body, BodyKind::Raw { text, .. } if text.contains("rex"))
        );
    }

    #[test]
    fn sync_adds_into_new_tag_folder_and_path_params_follow_url() {
        let first = v1();
        let (tree, existing) = workspace(&first);
        let next = spec(json!({
            "/pets": {
                "get": {"operationId": "list", "tags": ["pets"], "parameters": [
                    {"name": "limit", "in": "query", "example": "10"}]},
                "post": {"operationId": "create", "tags": ["pets"], "requestBody": {"content": {
                    "application/json": {"example": {"name": "a"}}}}}
            },
            "/old/{id}": {"get": {"operationId": "old"}},
            "/orders": {"get": {"operationId": "orders", "tags": ["store"]},
                        "post": {"operationId": "order", "tags": ["store"]}}
        }));
        let p = plan(first.folders[0].id, &tree, &existing, &next);
        assert_eq!(p.new_folders.len(), 1);
        assert_eq!(p.new_folders[0].name, "store");
        assert_eq!(p.new_folders[0].parent, Some(first.folders[0].id));
        assert!(
            p.added
                .iter()
                .all(|r| r.folder == Some(p.new_folders[0].id))
        );
        let old = &p.changed[0];
        assert_eq!(old.merged.draft.path_params, vec![KeyValue::new("id", "")]);
        assert!(old.diff.contains(&DiffLine::ParamAdded {
            place: ParamPlace::Path,
            key: "id".into()
        }));
    }

    #[test]
    fn sync_keeps_path_param_values_the_user_filled() {
        let first = spec(json!({"/a/{id}": {"get": {"operationId": "a"}}}));
        let (tree, mut existing) = workspace(&first);
        existing[0].draft.path_params[0].value = "7".into();
        let next = spec(
            json!({"/a/{id}": {"get": {"operationId": "a", "parameters": [
            {"name": "q", "in": "query"}]}}}),
        );
        let p = plan(first.folders[0].id, &tree, &existing, &next);
        assert_eq!(
            p.changed[0].merged.draft.path_params,
            vec![KeyValue::new("id", "7")]
        );
    }

    #[test]
    fn sync_base_url_follows_spec_changes_not_user_edits() {
        let first = v1();
        let (mut tree, existing) = workspace(&first);
        let root = first.folders[0].id;
        // 用户把 base URL 改成了变量：规范没变就不提议改回去
        tree.get_mut(root).unwrap().config.base_url = "{{host}}".into();
        assert!(plan(root, &tree, &existing, &v1()).base_url.is_none());
        // 规范自己换了地址：提议，并记下新的规范地址
        let mut moved = v1();
        moved.folders[0].config.base_url = "https://v2.example.com".into();
        moved.folders[0].source.as_mut().unwrap().server = Some("https://v2.example.com".into());
        let p = plan(root, &tree, &existing, &moved);
        assert_eq!(p.base_url.as_deref(), Some("https://v2.example.com"));
        assert_eq!(p.spec_server.as_deref(), Some("https://v2.example.com"));
        // 规范去掉了 servers：不提议清空用户的 base URL
        let mut gone = v1();
        gone.folders[0].config.base_url = String::new();
        gone.folders[0].source.as_mut().unwrap().server = Some(String::new());
        let p = plan(root, &tree, &existing, &gone);
        assert!(p.base_url.is_none());
    }

    #[test]
    fn sync_ignores_requests_outside_the_root() {
        let first = v1();
        let (mut tree, mut existing) = workspace(&first);
        let other = Folder::new("Other", None);
        tree.folders.push(other.clone());
        // 用户把一条导入的请求挪出了根文件夹：不再归这个规范管
        existing[2].folder = Some(other.id);
        let (_, v) = detect(&serde_json::to_string(&json!({
            "openapi": "3.0.0", "info": {"title": "API"}, "servers": [{"url": "https://api.example.com"}],
            "paths": {"/pets": {
                "get": {"operationId": "list", "tags": ["pets"], "parameters": [
                    {"name": "limit", "in": "query", "example": "10"}]},
                "post": {"operationId": "create", "tags": ["pets"], "requestBody": {"content": {
                    "application/json": {"example": {"name": "a"}}}}}
            }}
        })).unwrap()).unwrap();
        let next = import(&v, None).unwrap();
        let p = plan(first.folders[0].id, &tree, &existing, &next);
        assert!(p.is_empty(), "{p:?}");
    }
}
