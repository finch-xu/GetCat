//! Human-readable Git workspace catalog (`CATALOG.md`).
//!
//! GetCat stores saved requests in per-request ULID files (`requests/<ulid>.json`) to avoid
//! rename/move merge conflicts. `CATALOG.md` provides a deterministic, sorted Markdown index
//! so GitHub/GitLab PR reviewers can immediately map ULID filenames to folders, request names,
//! methods/kinds, and endpoint URLs.

use std::fmt::Write as _;
use std::fs;
use std::io;
use std::path::Path;

use crate::folders::Collections;
use crate::folders::effective::compose;
use crate::model::SavedRequest;
use crate::store::disk::{REQUESTS_DIR, write_atomic_user};
use crate::workspace::git::detect_git_root;

/// File name written at the root of Git-backed workspace directories.
pub const CATALOG_FILE: &str = "CATALOG.md";

/// Renders a deterministic, sorted Markdown table mapping human-readable request metadata
/// to on-disk `requests/<ulid>.json` files.
pub fn render_catalog_markdown(
    workspace_name: &str,
    collections: &Collections,
    requests: &[SavedRequest],
) -> String {
    let title = if workspace_name.trim().is_empty() {
        "Workspace"
    } else {
        workspace_name.trim()
    };

    let mut rows: Vec<CatalogRow> = requests
        .iter()
        .map(|req| {
            let folder_path = req
                .folder
                .filter(|id| collections.get(*id).is_some())
                .map(|id| collections.path_label(id))
                .unwrap_or_default();
            let configs = collections.config_chain(req.folder);
            let (effective, _) = compose(req.draft.clone(), &configs);
            let kind_method = effective.badge().label().to_string();
            let url = effective.url.trim().to_string();
            let file = format!("{REQUESTS_DIR}/{}.json", req.id);
            CatalogRow {
                folder_sort: folder_path.to_lowercase(),
                folder_display: if folder_path.is_empty() {
                    "(Root)".to_string()
                } else {
                    folder_path
                },
                name_sort: req.name.to_lowercase(),
                name: req.name.clone(),
                id: req.id,
                kind_method,
                url,
                file,
            }
        })
        .collect();

    rows.sort_by(|a, b| {
        a.folder_sort
            .cmp(&b.folder_sort)
            .then_with(|| a.folder_display.cmp(&b.folder_display))
            .then_with(|| a.name_sort.cmp(&b.name_sort))
            .then_with(|| a.name.cmp(&b.name))
            .then_with(|| a.id.cmp(&b.id))
    });

    let mut out = String::new();
    let _ = writeln!(out, "# {title} — API Catalog\n");
    let _ = writeln!(
        out,
        "> Auto-generated workspace index mapping human-readable endpoints to `{REQUESTS_DIR}/<ulid>.json` files.\n"
    );

    if rows.is_empty() {
        let _ = writeln!(out, "_No saved requests._");
        return out;
    }

    let _ = writeln!(
        out,
        "| Folder | Request Name | Kind / Method | URL | File |"
    );
    let _ = writeln!(out, "| --- | --- | --- | --- | --- |");
    for row in rows {
        let url_cell = if row.url.is_empty() {
            "—".to_string()
        } else {
            format!("`{}`", escape_md_cell(&row.url))
        };
        let _ = writeln!(
            out,
            "| {} | {} | `{}` | {} | [`{}`]({}) |",
            escape_md_cell(&row.folder_display),
            escape_md_cell(&row.name),
            escape_md_cell(&row.kind_method),
            url_cell,
            row.file,
            row.file,
        );
    }

    out
}

/// Atomically writes `CATALOG.md` inside `shared_root` if `shared_root` resides in a Git
/// repository (detected via [`detect_git_root`]).
///
/// Returns `Ok(true)` when `shared_root` is inside a Git repository (skipping disk writes if
/// `CATALOG.md` already matches byte-for-byte), and `Ok(false)` when it is not a Git workspace.
pub fn write_catalog_if_git_workspace(
    shared_root: &Path,
    workspace_name: &str,
    collections: &Collections,
    requests: &[SavedRequest],
) -> io::Result<bool> {
    if detect_git_root(shared_root).is_none() {
        return Ok(false);
    }
    let content = render_catalog_markdown(workspace_name, collections, requests);
    let path = shared_root.join(CATALOG_FILE);
    if let Ok(existing) = fs::read(&path)
        && existing == content.as_bytes()
    {
        return Ok(true);
    }
    write_atomic_user(&path, content.as_bytes())?;
    Ok(true)
}

struct CatalogRow {
    folder_sort: String,
    folder_display: String,
    name_sort: String,
    name: String,
    id: crate::model::Ulid,
    kind_method: String,
    url: String,
    file: String,
}

fn escape_md_cell(s: &str) -> String {
    s.replace('|', "\\|")
        .replace("\r\n", " ")
        .replace('\n', " ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::folders::Folder;
    use crate::model::{Method, RequestDraft, RequestKind};

    #[test]
    fn catalog_markdown_is_deterministic_and_sorted() {
        let mut api = Folder::new("API", None);
        api.config.base_url = "https://api.example.com/v1".into();
        let users = Folder::new("Users", Some(api.id));
        let tree = Collections {
            folders: vec![api.clone(), users.clone()],
        };

        let mut req_b = SavedRequest::new(
            "List Users",
            RequestDraft {
                method: Method::Get,
                url: "/users".into(),
                ..Default::default()
            },
        );
        req_b.folder = Some(users.id);

        let mut req_a = SavedRequest::new(
            "Create User",
            RequestDraft {
                method: Method::Post,
                url: "/users".into(),
                ..Default::default()
            },
        );
        req_a.folder = Some(users.id);

        let req_root = SavedRequest::new(
            "Health | Ping",
            RequestDraft {
                method: Method::Get,
                url: "https://api.example.com/health".into(),
                ..Default::default()
            },
        );

        let mut req_ws = SavedRequest::new(
            "Events",
            RequestDraft {
                kind: RequestKind::WebSocket,
                url: "wss://api.example.com/ws".into(),
                ..Default::default()
            },
        );
        req_ws.folder = Some(api.id);

        let order_1 = vec![
            req_b.clone(),
            req_ws.clone(),
            req_a.clone(),
            req_root.clone(),
        ];
        let order_2 = vec![
            req_root.clone(),
            req_a.clone(),
            req_b.clone(),
            req_ws.clone(),
        ];

        let md1 = render_catalog_markdown("Team API", &tree, &order_1);
        let md2 = render_catalog_markdown("Team API", &tree, &order_2);
        assert_eq!(md1, md2, "catalog output must be completely deterministic");

        assert!(md1.contains("# Team API — API Catalog"));
        assert!(md1.contains("| Folder | Request Name | Kind / Method | URL | File |"));
        // Root comes first, then API, then API / Users (Create before List)
        let pos_root = md1.find("Health \\| Ping").unwrap();
        let pos_ws = md1.find("| API | Events | `WS` |").unwrap();
        let pos_create = md1
            .find("| API / Users | Create User | `POST` | `https://api.example.com/v1/users` |")
            .unwrap();
        let pos_list = md1
            .find("| API / Users | List Users | `GET` | `https://api.example.com/v1/users` |")
            .unwrap();
        assert!(pos_root < pos_ws && pos_ws < pos_create && pos_create < pos_list);
        assert!(md1.contains(&format!("requests/{}.json", req_a.id)));
        assert!(md1.contains(&format!("requests/{}.json", req_b.id)));
    }

    #[test]
    fn write_catalog_only_writes_inside_git_workspace() {
        let dir = tempfile::tempdir().unwrap();
        let non_git = dir.path().join("plain-ws");
        fs::create_dir_all(&non_git).unwrap();

        let tree = Collections::default();
        let req = SavedRequest::new(
            "Ping",
            RequestDraft {
                method: Method::Get,
                url: "https://example.test/ping".into(),
                ..Default::default()
            },
        );

        // Non-Git directory: returns false and does not create CATALOG.md
        let wrote =
            write_catalog_if_git_workspace(&non_git, "Plain", &tree, std::slice::from_ref(&req))
                .unwrap();
        assert!(!wrote);
        assert!(!non_git.join(CATALOG_FILE).exists());

        // Git repository subdirectory: writes CATALOG.md atomically
        let repo = dir.path().join("repo");
        let shared = repo.join(".getcat");
        fs::create_dir_all(repo.join(".git")).unwrap();
        fs::create_dir_all(&shared).unwrap();

        let wrote =
            write_catalog_if_git_workspace(&shared, "Repo WS", &tree, std::slice::from_ref(&req))
                .unwrap();
        assert!(wrote);
        let written = fs::read_to_string(shared.join(CATALOG_FILE)).unwrap();
        assert!(written.contains("# Repo WS — API Catalog"));
        assert!(written.contains(&format!("requests/{}.json", req.id)));

        // Idempotent second call succeeds without altering content
        let wrote_again =
            write_catalog_if_git_workspace(&shared, "Repo WS", &tree, &[req]).unwrap();
        assert!(wrote_again);
        assert_eq!(
            fs::read_to_string(shared.join(CATALOG_FILE)).unwrap(),
            written
        );
    }
}
