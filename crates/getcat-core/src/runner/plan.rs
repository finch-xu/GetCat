//! 运行计划：一个文件夹（含子文件夹）里要跑的请求，顺序与侧栏一致——
//! 每层先子文件夹（按 `Collections::children` 的顺序递归），再本层请求（按名字，不区分大小写）。

use std::collections::{HashMap, HashSet};

use crate::folders::Collections;
use crate::grpc::{GrpcMethodKind, GrpcSchema};
use crate::model::{RequestDraft, RequestKind, SavedRequest, Ulid};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunItem {
    pub id: Ulid,
    pub name: String,
    pub draft: RequestDraft,
    /// 请求所在的文件夹（合成与变量链按它算）。
    pub folder: Option<Ulid>,
}

/// Returns the streaming [`GrpcMethodKind`] when `draft` is a gRPC request whose static `.proto`
/// schema resolves the configured service/method to a streaming RPC. Returns `None` for HTTP
/// requests, unary gRPC methods, or gRPC requests whose schema/method can only be resolved at run
/// time (e.g. Server Reflection or `{{var}}` placeholders).
pub fn is_grpc_streaming(draft: &RequestDraft) -> Option<GrpcMethodKind> {
    if draft.resolved_kind() != RequestKind::Grpc {
        return None;
    }
    let service = draft.grpc.service.trim();
    let method = draft.grpc.method.trim();
    if draft.grpc.proto_files.is_empty()
        || service.is_empty()
        || method.is_empty()
        || service.contains("{{")
        || method.contains("{{")
    {
        return None;
    }
    let schema =
        GrpcSchema::from_proto_files(&draft.grpc.proto_files, &draft.grpc.import_paths).ok()?;
    let desc = schema.method(service, method).ok()?;
    match (desc.is_client_streaming(), desc.is_server_streaming()) {
        (false, false) => None,
        (false, true) => Some(GrpcMethodKind::ServerStreaming),
        (true, false) => Some(GrpcMethodKind::ClientStreaming),
        (true, true) => Some(GrpcMethodKind::BidiStreaming),
    }
}

fn is_runnable(draft: &RequestDraft) -> bool {
    let kind = draft.resolved_kind();
    if !kind.supports_collection_runner() {
        return false;
    }
    match kind {
        RequestKind::Grpc => is_grpc_streaming(draft).is_none(),
        _ => true,
    }
}

/// The HTTP and unary gRPC requests to run, in sidebar order. Interactive protocols (WebSocket,
/// MCP, etc.) and streaming gRPC methods are left out (see [`skipped_non_http`] and
/// [`skipped_grpc_streaming`]).
pub fn plan_folder(c: &Collections, requests: &[SavedRequest], root: Ulid) -> Vec<RunItem> {
    plan_refs(c, requests, root)
        .into_iter()
        .filter(|(_, r)| is_runnable(&r.draft))
        .map(|(folder, r)| RunItem {
            id: r.id,
            name: r.name.clone(),
            draft: r.draft.clone(),
            folder: Some(folder),
        })
        .collect()
}

/// How many requests under `root` [`plan_folder`] leaves out because they are unsupported
/// (non-HTTP/gRPC protocols or streaming gRPC methods).
pub fn skipped_non_http(c: &Collections, requests: &[SavedRequest], root: Ulid) -> usize {
    plan_refs(c, requests, root)
        .into_iter()
        .filter(|(_, r)| !is_runnable(&r.draft))
        .count()
}

/// How many gRPC requests under `root` [`plan_folder`] leaves out because they are streaming RPCs.
pub fn skipped_grpc_streaming(c: &Collections, requests: &[SavedRequest], root: Ulid) -> usize {
    plan_refs(c, requests, root)
        .into_iter()
        .filter(|(_, r)| is_grpc_streaming(&r.draft).is_some())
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

    #[test]
    fn plan_folder_includes_unary_grpc_and_skips_streaming_grpc() {
        use crate::model::GrpcSettings;

        let dir = tempfile::tempdir().unwrap();
        let proto = dir.path().join("echo.proto");
        std::fs::write(
            &proto,
            r#"
            syntax = "proto3";
            package echo.v1;
            message Req { string msg = 1; }
            message Rep { string msg = 1; }
            service Echo {
              rpc Say (Req) returns (Rep);
              rpc Ticks (Req) returns (stream Rep);
              rpc Upload (stream Req) returns (Rep);
              rpc Chat (stream Req) returns (stream Rep);
            }
            "#,
        )
        .unwrap();

        let mut c = Collections::default();
        let root = folder(&mut c, "API", None, 0);

        let make_grpc = |name: &str, method: &str| {
            let mut r = req(name, Some(root));
            r.draft.kind = RequestKind::Grpc;
            r.draft.url = "grpc://127.0.0.1:50051".into();
            r.draft.grpc = GrpcSettings {
                proto_files: vec![proto.clone()],
                service: "echo.v1.Echo".into(),
                method: method.into(),
                ..Default::default()
            };
            r
        };

        let mut reflection_grpc = req("e-reflection", Some(root));
        reflection_grpc.draft.kind = RequestKind::Grpc;
        reflection_grpc.draft.url = "grpc://127.0.0.1:50051".into();
        reflection_grpc.draft.grpc.use_reflection = true;

        let reqs = vec![
            req("a-http", Some(root)),
            make_grpc("b-unary", "Say"),
            make_grpc("c-server-stream", "Ticks"),
            make_grpc("d-bidi-stream", "Chat"),
            reflection_grpc,
        ];

        let names: Vec<_> = plan_folder(&c, &reqs, root)
            .into_iter()
            .map(|i| i.name)
            .collect();
        assert_eq!(names, ["a-http", "b-unary", "e-reflection"]);
        assert_eq!(skipped_grpc_streaming(&c, &reqs, root), 2);
        assert_eq!(skipped_non_http(&c, &reqs, root), 2);
    }
}
