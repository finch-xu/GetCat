//! 运行计划：一个文件夹（含子文件夹）里要跑的请求，顺序与侧栏一致——
//! 每层先子文件夹（按 `Collections::children` 的顺序递归），再本层请求（按名字，不区分大小写）。

use std::collections::{HashMap, HashSet};

use crate::folders::Collections;
use crate::model::{RequestDraft, SavedRequest, Ulid};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunItem {
    pub id: Ulid,
    pub name: String,
    pub draft: RequestDraft,
    /// 请求所在的文件夹（合成与变量链按它算）。
    pub folder: Option<Ulid>,
}

/// The HTTP requests to run, in sidebar order. WebSocket and MCP requests are interactive
/// sessions the runner cannot execute, so they are left out (see [`skipped_non_http`]).
pub fn plan_folder(c: &Collections, requests: &[SavedRequest], root: Ulid) -> Vec<RunItem> {
    plan_refs(c, requests, root)
        .into_iter()
        .filter(|(_, r)| r.draft.resolved_kind().is_http())
        .map(|(folder, r)| RunItem {
            id: r.id,
            name: r.name.clone(),
            draft: r.draft.clone(),
            folder: Some(folder),
        })
        .collect()
}

/// How many requests under `root` [`plan_folder`] leaves out because they are not HTTP.
pub fn skipped_non_http(c: &Collections, requests: &[SavedRequest], root: Ulid) -> usize {
    plan_refs(c, requests, root)
        .into_iter()
        .filter(|(_, r)| !r.draft.resolved_kind().is_http())
        .count()
}

fn plan_refs<'a>(
    c: &Collections,
    requests: &'a [SavedRequest],
    root: Ulid,
) -> Vec<(Ulid, &'a SavedRequest)> {
    let mut by_folder: HashMap<Ulid, Vec<&'a SavedRequest>> = HashMap::new();
    for r in requests {
        if let Some(f) = r.folder.filter(|f| c.get(*f).is_some()) {
            by_folder.entry(f).or_default().push(r);
        }
    }
    for list in by_folder.values_mut() {
        list.sort_by(|a, b| {
            crate::folders::cmp_ignore_case(&a.name, &b.name).then(a.id.cmp(&b.id))
        });
    }
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    if c.get(root).is_some() {
        walk(c, root, &by_folder, &mut seen, &mut out);
    }
    out
}

fn walk<'a>(
    c: &Collections,
    folder: Ulid,
    by_folder: &HashMap<Ulid, Vec<&'a SavedRequest>>,
    seen: &mut HashSet<Ulid>,
    out: &mut Vec<(Ulid, &'a SavedRequest)>,
) {
    if !seen.insert(folder) {
        return;
    }
    for child in c.children(Some(folder)) {
        walk(c, child.id, by_folder, seen, out);
    }
    if let Some(list) = by_folder.get(&folder) {
        out.extend(list.iter().map(|r| (folder, *r)));
    }
}

/// 按「名字/名字」逐级找文件夹（不区分大小写，首尾的 `/` 与空段忽略）。
pub fn find_folder_by_path(c: &Collections, path: &str) -> Option<Ulid> {
    let mut parent: Option<Ulid> = None;
    let mut found = None;
    for segment in path.split('/').map(str::trim).filter(|s| !s.is_empty()) {
        let lower = segment.to_lowercase();
        let next = c
            .children(parent)
            .into_iter()
            .find(|f| f.name.to_lowercase() == lower)?;
        parent = Some(next.id);
        found = Some(next.id);
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::folders::Folder;

    fn folder(c: &mut Collections, name: &str, parent: Option<Ulid>, order: i64) -> Ulid {
        let f = Folder {
            order,
            ..Folder::new(name.to_string(), parent)
        };
        let id = f.id;
        c.folders.push(f);
        id
    }

    fn req(name: &str, folder: Option<Ulid>) -> SavedRequest {
        let mut r = SavedRequest::new(name, RequestDraft::default());
        r.folder = folder;
        r
    }

    #[test]
    fn plan_follows_sidebar_order() {
        let mut c = Collections::default();
        let root = folder(&mut c, "API", None, 0);
        let b = folder(&mut c, "b-sub", Some(root), 1);
        let a = folder(&mut c, "a-sub", Some(root), 0);
        let reqs = vec![
            req("zeta", Some(root)),
            req("Alpha", Some(root)),
            req("in-b", Some(b)),
            req("in-a", Some(a)),
            req("outside", None),
        ];
        let names: Vec<_> = plan_folder(&c, &reqs, root)
            .into_iter()
            .map(|i| i.name)
            .collect();
        assert_eq!(names, ["in-a", "in-b", "Alpha", "zeta"]);
        let sub = plan_folder(&c, &reqs, b);
        assert_eq!(sub.len(), 1);
        assert_eq!(sub[0].folder, Some(b));
        assert!(plan_folder(&c, &reqs, Ulid::generate()).is_empty());
    }

    #[test]
    fn find_folder_by_path_matches_names() {
        let mut c = Collections::default();
        let root = folder(&mut c, "Orders API", None, 0);
        let child = folder(&mut c, "Refunds", Some(root), 0);
        assert_eq!(find_folder_by_path(&c, "orders api"), Some(root));
        assert_eq!(find_folder_by_path(&c, "/Orders API/refunds/"), Some(child));
        assert_eq!(find_folder_by_path(&c, "Orders API/missing"), None);
        assert_eq!(find_folder_by_path(&c, ""), None);
    }

    #[test]
    fn plan_folder_skips_websocket_and_mcp_requests() {
        use crate::model::RequestKind;
        let mut c = Collections::default();
        let root = folder(&mut c, "API", None, 0);
        let mut legacy_ws = req("b-ws", Some(root));
        legacy_ws.draft.url = "wss://h/feed".into();
        let mut mcp = req("c-mcp", Some(root));
        mcp.draft.kind = RequestKind::Mcp;
        let mut diag = req("d-diag", Some(root));
        diag.draft.kind = RequestKind::Diagnostics;
        let reqs = vec![req("a-get", Some(root)), legacy_ws, mcp, diag];
        let names: Vec<_> = plan_folder(&c, &reqs, root)
            .into_iter()
            .map(|i| i.name)
            .collect();
        assert_eq!(names, ["a-get"]);
        assert_eq!(skipped_non_http(&c, &reqs, root), 3);
    }
}
