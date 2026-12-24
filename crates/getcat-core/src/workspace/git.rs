//! Git helpers for external folder-backed workspaces.
//!
//! Includes both pure filesystem helpers (detecting `.git` roots including worktrees, reading
//! the active branch from `.git/HEAD`, maintaining `.gitignore`, and detecting merge conflict
//! markers) and `git`-CLI-backed workspace operations (scoped human-readable status, scoped
//! commit with `CATALOG.md` refresh, pull `--rebase --autostash`, and push).

use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Output};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::folders::Collections;
use crate::folders::effective::compose;
use crate::model::{Environment, SavedRequest, Ulid, VariableSets};
use crate::store::codec::decode;
use crate::store::disk::{
    COLLECTIONS_FILE, ENVIRONMENTS_DIR, FOLDERS_DIR, FolderFile, GLOBALS_FILE, REQUESTS_DIR,
    SECRETS_SHARED_FILE, VARIABLES_FILE, WORKSPACE_META_FILE,
};
use crate::workspace::catalog::{CATALOG_FILE, write_catalog_if_git_workspace};

const GITIGNORE_HEADER: &str = "# GetCat local-only files (never commit private runtime state)";
const GITIGNORE_ENTRIES: &[&str] = &[
    ".getcat-local/",
    ".tmp*",
    "*.corrupt-*",
    "secrets.enc",
    "local-overrides.json",
    "workspace-overrides.json",
    "cookies.json",
    "oauth_tokens.json",
    "sync-state.json",
    "ui-state.json",
    "drafts/",
    "history.json",
    "history/",
];

/// Walks up from `dir` looking for a `.git` directory or worktree pointer file.
pub fn detect_git_root(dir: &Path) -> Option<PathBuf> {
    let mut cursor = Some(dir);
    while let Some(path) = cursor {
        let dot_git = path.join(".git");
        if dot_git.is_dir() || dot_git.is_file() {
            return Some(path.to_path_buf());
        }
        cursor = path.parent();
    }
    None
}

/// Resolves the actual `.git` metadata directory (following `gitdir: ...` for worktrees).
fn resolve_git_dir(repo_root: &Path) -> Option<PathBuf> {
    let dot_git = repo_root.join(".git");
    if dot_git.is_dir() {
        return Some(dot_git);
    }
    if dot_git.is_file() {
        let text = fs::read_to_string(&dot_git).ok()?;
        let line = text.lines().next()?.trim();
        let target = line.strip_prefix("gitdir:")?.trim();
        let p = PathBuf::from(target);
        return Some(if p.is_absolute() {
            p
        } else {
            repo_root.join(p)
        });
    }
    None
}

/// Reads the current Git branch name (or detached short commit hash) without spawning `git`.
pub fn current_git_branch(dir: &Path) -> Option<String> {
    let repo_root = detect_git_root(dir)?;
    let git_dir = resolve_git_dir(&repo_root)?;
    let head = fs::read_to_string(git_dir.join("HEAD")).ok()?;
    let line = head.lines().next()?.trim();
    if let Some(ref_path) = line.strip_prefix("ref:") {
        let ref_path = ref_path.trim();
        return Some(
            ref_path
                .strip_prefix("refs/heads/")
                .unwrap_or(ref_path)
                .to_string(),
        );
    }
    // Detached HEAD: show short 7-char hash.
    if line.len() >= 7 && line.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Some(line[..7].to_string());
    }
    None
}

/// Ensures `dir/.gitignore` includes GetCat's local-only ignore rules without duplicating lines.
pub fn ensure_gitignore(dir: &Path) -> io::Result<()> {
    let path = dir.join(".gitignore");
    let existing = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e),
    };
    let existing_lines: Vec<String> = existing.lines().map(|l| l.trim().to_string()).collect();
    let missing: Vec<&str> = GITIGNORE_ENTRIES
        .iter()
        .copied()
        .filter(|entry| !existing_lines.iter().any(|l| l == entry))
        .collect();
    if missing.is_empty() {
        return Ok(());
    }
    let has_header = existing_lines.iter().any(|l| l == GITIGNORE_HEADER);
    let mut out = existing;
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
    if !out.is_empty() {
        out.push('\n');
    }
    if !has_header {
        out.push_str(GITIGNORE_HEADER);
        out.push('\n');
    }
    for entry in missing {
        out.push_str(entry);
        out.push('\n');
    }
    crate::store::disk::write_atomic_user(&path, out.as_bytes())
}

/// Renders the default GetCat `.gitignore` rules as UTF-8 bytes.
pub(crate) fn default_gitignore_bytes() -> Vec<u8> {
    let mut out = String::from(GITIGNORE_HEADER);
    out.push('\n');
    for entry in GITIGNORE_ENTRIES {
        out.push_str(entry);
        out.push('\n');
    }
    out.into_bytes()
}

/// Detects standard Git merge conflict markers in file contents.
pub fn has_git_conflict_markers(bytes: &[u8]) -> bool {
    let Ok(text) = std::str::from_utf8(bytes) else {
        return false;
    };
    let mut has_start = false;
    let mut has_sep = false;
    let mut has_end = false;
    for line in text.lines() {
        if line.starts_with("<<<<<<<") {
            has_start = true;
        } else if line.starts_with("=======") && has_start {
            has_sep = true;
        } else if line.starts_with(">>>>>>>") && has_sep {
            has_end = true;
            break;
        }
    }
    has_start && has_sep && has_end
}

/// Errors produced by `git`-backed workspace operations.
#[derive(Debug, Error)]
pub enum GitOpError {
    #[error("git executable was not found in PATH")]
    GitNotFound,
    #[error("workspace directory is not inside a Git repository")]
    NotAGitRepo,
    #[error("commit message cannot be empty")]
    EmptyCommitMessage,
    #[error("no workspace changes to commit")]
    NothingToCommit,
    #[error("Git merge conflicts detected in: {}", .0.join(", "))]
    MergeConflict(Vec<String>),
    #[error("git command `{cmd}` failed: {stderr}")]
    CommandFailed { cmd: String, stderr: String },
    #[error(transparent)]
    Io(#[from] io::Error),
}

/// Classification of a changed workspace file reported by `git status`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GitChangeKind {
    Added,
    Modified,
    Deleted,
    Renamed,
    Untracked,
    Conflicted,
}

/// One changed file inside a Git-backed workspace, enriched with a human-readable label.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitChangedEntry {
    /// Path relative to the workspace directory (POSIX forward slashes).
    pub rel_path: String,
    pub kind: GitChangeKind,
    /// Human-readable label (e.g. `POST API/Users/Create User` or `Environment: Staging`).
    pub display_label: String,
    /// Logical entity kind (`request`, `folder`, `environment`, `globals`, `workspace_meta`, `catalog`, ...).
    pub entity_kind: String,
}

/// Detailed Git status scoped strictly to a workspace directory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitWorkspaceStatus {
    pub repo_root: PathBuf,
    pub branch: String,
    pub ahead: u32,
    pub behind: u32,
    pub has_upstream: bool,
    pub has_conflicts: bool,
    pub entries: Vec<GitChangedEntry>,
}

struct RepoScope {
    repo_root: PathBuf,
    /// Pathspec passed after `--` to `git` (`"."` when `workspace_dir == repo_root`).
    pathspec: String,
    /// Workspace prefix with trailing `'/'` (e.g. `".getcat/"`), or `None` when at repo root.
    prefix_with_slash: Option<String>,
}

fn resolve_repo_and_scope(workspace_dir: &Path) -> Result<RepoScope, GitOpError> {
    let (effective_ws, repo_root) = if let Some(root) = detect_git_root(workspace_dir) {
        (workspace_dir.to_path_buf(), root)
    } else if workspace_dir.is_relative() {
        let abs = std::env::current_dir()?.join(workspace_dir);
        let root = detect_git_root(&abs).ok_or(GitOpError::NotAGitRepo)?;
        (abs, root)
    } else {
        return Err(GitOpError::NotAGitRepo);
    };

    let rel = match effective_ws.strip_prefix(&repo_root) {
        Ok(rel) => rel.to_path_buf(),
        Err(_) => {
            let canon_ws = fs::canonicalize(&effective_ws).map_err(|_| GitOpError::NotAGitRepo)?;
            let canon_root = fs::canonicalize(&repo_root).map_err(|_| GitOpError::NotAGitRepo)?;
            canon_ws
                .strip_prefix(&canon_root)
                .map_err(|_| GitOpError::NotAGitRepo)?
                .to_path_buf()
        }
    };

    let mut parts = Vec::new();
    for comp in rel.components() {
        if let Component::Normal(seg) = comp {
            parts.push(seg.to_string_lossy().into_owned());
        }
    }

    if parts.is_empty() {
        Ok(RepoScope {
            repo_root,
            pathspec: ".".to_string(),
            prefix_with_slash: None,
        })
    } else {
        let joined = parts.join("/");
        Ok(RepoScope {
            repo_root,
            pathspec: joined.clone(),
            prefix_with_slash: Some(format!("{joined}/")),
        })
    }
}

fn run_git_raw(repo_root: &Path, args: &[&str]) -> Result<Output, GitOpError> {
    Command::new("git")
        .current_dir(repo_root)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("LC_MESSAGES", "C")
        .env("LANGUAGE", "C")
        .args(args)
        .output()
        .map_err(|e| {
            if e.kind() == io::ErrorKind::NotFound {
                GitOpError::GitNotFound
            } else {
                GitOpError::Io(e)
            }
        })
}

fn format_git_cmd(args: &[&str]) -> String {
    format!("git {}", args.join(" "))
}

fn combined_error_text(output: &Output) -> String {
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
    if !stderr.is_empty() {
        return stderr;
    }
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if !stdout.is_empty() {
        return stdout;
    }
    format!(
        "exited with status {}",
        output
            .status
            .code()
            .map(|c| c.to_string())
            .unwrap_or_else(|| "signal".to_string())
    )
}

fn concise_success_output(output: &Output, fallback: &str) -> String {
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
    match (stdout.is_empty(), stderr.is_empty()) {
        (false, true) => stdout,
        (true, false) => stderr,
        (false, false) => format!("{stdout}\n{stderr}"),
        (true, true) => fallback.to_string(),
    }
}

fn run_git_checked(repo_root: &Path, args: &[&str]) -> Result<Output, GitOpError> {
    let output = run_git_raw(repo_root, args)?;
    if !output.status.success() {
        return Err(GitOpError::CommandFailed {
            cmd: format_git_cmd(args),
            stderr: combined_error_text(&output),
        });
    }
    Ok(output)
}

fn list_unmerged_files(repo_root: &Path) -> Vec<String> {
    let Ok(output) = run_git_raw(
        repo_root,
        &[
            "-c",
            "core.quotePath=false",
            "diff",
            "--name-only",
            "--diff-filter=U",
        ],
    ) else {
        return Vec::new();
    };
    if !output.status.success() {
        return Vec::new();
    }
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(unquote_git_path)
        .collect()
}

/// Parses a `git status --porcelain=v1 -b` branch header line (`## ...`).
fn parse_branch_header(header: &str, fallback_branch: Option<String>) -> (String, bool, u32, u32) {
    let rest = header.strip_prefix("## ").unwrap_or(header).trim();

    if let Some(branch) = rest
        .strip_prefix("No commits yet on ")
        .or_else(|| rest.strip_prefix("Initial commit on "))
    {
        return (branch.trim().to_string(), false, 0, 0);
    }

    if rest.starts_with("HEAD (no branch)") {
        return (
            fallback_branch.unwrap_or_else(|| "HEAD".to_string()),
            false,
            0,
            0,
        );
    }

    if let Some((local, tracking)) = rest.split_once("...") {
        let branch = local.trim().to_string();
        let mut ahead = 0u32;
        let mut behind = 0u32;
        let mut gone = false;

        if let Some(open) = tracking.rfind('[')
            && let Some(close) = tracking[open + 1..].find(']')
        {
            let bracket = &tracking[open + 1..open + 1 + close];
            for part in bracket.split(',').map(str::trim) {
                if part == "gone" {
                    gone = true;
                } else if let Some(n) = part.strip_prefix("ahead ") {
                    if let Ok(parsed) = n.trim().parse::<u32>() {
                        ahead = parsed;
                    }
                } else if let Some(n) = part.strip_prefix("behind ")
                    && let Ok(parsed) = n.trim().parse::<u32>()
                {
                    behind = parsed;
                }
            }
        }

        return (branch, !gone, ahead, behind);
    }

    (rest.to_string(), false, 0, 0)
}

/// Unquotes a C-style quoted Git porcelain path if surrounded by double quotes.
fn unquote_git_path(raw: &str) -> String {
    let bytes = raw.as_bytes();
    if bytes.len() < 2 || bytes[0] != b'"' || bytes[bytes.len() - 1] != b'"' {
        return raw.to_string();
    }
    let inner = &bytes[1..bytes.len() - 1];
    let mut out = Vec::with_capacity(inner.len());
    let mut i = 0;
    while i < inner.len() {
        if inner[i] == b'\\' && i + 1 < inner.len() {
            i += 1;
            match inner[i] {
                b'\\' => out.push(b'\\'),
                b'"' => out.push(b'"'),
                b't' => out.push(b'\t'),
                b'n' => out.push(b'\n'),
                b'r' => out.push(b'\r'),
                b'a' => out.push(0x07),
                b'b' => out.push(0x08),
                b'f' => out.push(0x0c),
                b'v' => out.push(0x0b),
                b0 @ b'0'..=b'7'
                    if i + 2 < inner.len()
                        && (b'0'..=b'7').contains(&inner[i + 1])
                        && (b'0'..=b'7').contains(&inner[i + 2]) =>
                {
                    let val =
                        ((b0 - b'0') << 6) | ((inner[i + 1] - b'0') << 3) | (inner[i + 2] - b'0');
                    out.push(val);
                    i += 2;
                }
                other => out.push(other),
            }
        } else {
            out.push(inner[i]);
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Extracts the destination path from a porcelain v1 rename/copy (`ORIG -> DEST`) payload.
fn extract_rename_destination(raw: &str) -> &str {
    if raw.starts_with('"') {
        let bytes = raw.as_bytes();
        let mut i = 1;
        while i < bytes.len() {
            if bytes[i] == b'\\' {
                i += 2;
                continue;
            }
            if bytes[i] == b'"' {
                if let Some(rest) = raw[i + 1..].strip_prefix(" -> ") {
                    return rest;
                }
                break;
            }
            i += 1;
        }
    }
    raw.split_once(" -> ").map(|(_, dst)| dst).unwrap_or(raw)
}

fn classify_porcelain_xy(x: char, y: char) -> Option<GitChangeKind> {
    if x == '!' && y == '!' {
        return None;
    }
    if x == 'U' || y == 'U' || (x == 'A' && y == 'A') || (x == 'D' && y == 'D') {
        return Some(GitChangeKind::Conflicted);
    }
    if x == '?' && y == '?' {
        return Some(GitChangeKind::Untracked);
    }
    if x == 'D' || y == 'D' {
        return Some(GitChangeKind::Deleted);
    }
    if x == 'R' || y == 'R' || x == 'C' || y == 'C' {
        return Some(GitChangeKind::Renamed);
    }
    if x == 'A' || y == 'A' {
        return Some(GitChangeKind::Added);
    }
    Some(GitChangeKind::Modified)
}

fn folder_slash_path(collections: &Collections, id: Ulid) -> String {
    collections
        .chain(Some(id))
        .into_iter()
        .filter_map(|fid| collections.get(fid).map(|f| f.name.trim()))
        .filter(|name| !name.is_empty())
        .collect::<Vec<_>>()
        .join("/")
}

fn format_request_label(req: &SavedRequest, collections: &Collections) -> String {
    let configs = collections.config_chain(req.folder);
    let (effective, _) = compose(req.draft.clone(), &configs);
    let badge = effective.badge().label();
    let name = req.name.trim();
    let name_display = if name.is_empty() {
        req.id.to_string()
    } else {
        name.to_string()
    };
    let folder_path = req
        .folder
        .filter(|id| collections.get(*id).is_some())
        .map(|id| folder_slash_path(collections, id))
        .unwrap_or_default();
    if folder_path.is_empty() {
        format!("{badge} {name_display}")
    } else {
        format!("{badge} {folder_path}/{name_display}")
    }
}

fn map_entry_label(
    workspace_dir: &Path,
    rel_path: &str,
    kind: GitChangeKind,
    collections: &Collections,
    requests: &[SavedRequest],
    sets: &VariableSets,
) -> (String, String) {
    let requests_prefix = format!("{REQUESTS_DIR}/");
    if let Some(file_name) = rel_path.strip_prefix(&requests_prefix)
        && !file_name.contains('/')
        && let Some(stem) = file_name.strip_suffix(".json")
    {
        if let Ok(ulid) = Ulid::from_string(stem) {
            if let Some(req) = requests.iter().find(|r| r.id == ulid) {
                return (
                    format_request_label(req, collections),
                    "request".to_string(),
                );
            }
            if kind != GitChangeKind::Deleted
                && let Ok(bytes) = fs::read(workspace_dir.join(REQUESTS_DIR).join(file_name))
                && let Ok(req) = decode::<SavedRequest>(&bytes)
            {
                return (
                    format_request_label(&req, collections),
                    "request".to_string(),
                );
            }
        }
        let fallback = if kind == GitChangeKind::Deleted {
            format!("Deleted request {stem}")
        } else {
            format!("Request {stem}")
        };
        return (fallback, "request".to_string());
    }

    let folders_prefix = format!("{FOLDERS_DIR}/");
    if let Some(file_name) = rel_path.strip_prefix(&folders_prefix)
        && !file_name.contains('/')
        && let Some(stem) = file_name.strip_suffix(".json")
    {
        if let Ok(ulid) = Ulid::from_string(stem) {
            if collections.get(ulid).is_some() {
                let path = folder_slash_path(collections, ulid);
                let label = if path.is_empty() {
                    format!("Folder: {stem}")
                } else {
                    format!("Folder: {path}")
                };
                return (label, "folder".to_string());
            }
            if kind != GitChangeKind::Deleted
                && let Ok(bytes) = fs::read(workspace_dir.join(FOLDERS_DIR).join(file_name))
                && let Ok(folder_file) = decode::<FolderFile>(&bytes)
            {
                let name = folder_file.folder.name.trim();
                if !name.is_empty() {
                    return (format!("Folder: {name}"), "folder".to_string());
                }
            }
        }
        let fallback = if kind == GitChangeKind::Deleted {
            format!("Deleted folder {stem}")
        } else {
            format!("Folder: {stem}")
        };
        return (fallback, "folder".to_string());
    }

    let envs_prefix = format!("{ENVIRONMENTS_DIR}/");
    if let Some(file_name) = rel_path.strip_prefix(&envs_prefix)
        && !file_name.contains('/')
        && let Some(stem) = file_name.strip_suffix(".json")
    {
        if let Ok(ulid) = Ulid::from_string(stem) {
            if let Some(env) = sets.env(Some(ulid)) {
                let name = env.name.trim();
                let label = if name.is_empty() {
                    format!("Environment: {stem}")
                } else {
                    format!("Environment: {name}")
                };
                return (label, "environment".to_string());
            }
            if kind != GitChangeKind::Deleted
                && let Ok(bytes) = fs::read(workspace_dir.join(ENVIRONMENTS_DIR).join(file_name))
                && let Ok(env) = decode::<Environment>(&bytes)
            {
                let name = env.name.trim();
                if !name.is_empty() {
                    return (format!("Environment: {name}"), "environment".to_string());
                }
            }
        }
        let fallback = if kind == GitChangeKind::Deleted {
            format!("Deleted environment {stem}")
        } else {
            format!("Environment: {stem}")
        };
        return (fallback, "environment".to_string());
    }

    match rel_path {
        GLOBALS_FILE => ("Global Variables".to_string(), "globals".to_string()),
        WORKSPACE_META_FILE => (
            "Workspace Settings".to_string(),
            "workspace_meta".to_string(),
        ),
        CATALOG_FILE => ("API Catalog Index".to_string(), "catalog".to_string()),
        COLLECTIONS_FILE => ("Collections".to_string(), "collections".to_string()),
        VARIABLES_FILE => ("Variables".to_string(), "variables".to_string()),
        SECRETS_SHARED_FILE => ("Shared Secrets".to_string(), "secrets".to_string()),
        ".gitignore" => ("Git Ignore Rules".to_string(), "gitignore".to_string()),
        other => (other.to_string(), "file".to_string()),
    }
}

/// Runs `git status --porcelain=v1 -b` scoped strictly to `workspace_dir` and maps each
/// changed workspace entity path into a human-readable display label.
pub fn git_status_detailed(
    workspace_dir: &Path,
    collections: &Collections,
    requests: &[SavedRequest],
    sets: &VariableSets,
) -> Result<GitWorkspaceStatus, GitOpError> {
    let scope = resolve_repo_and_scope(workspace_dir)?;
    let args = [
        "-c",
        "core.quotePath=false",
        "status",
        "--porcelain=v1",
        "-b",
        "-uall",
        "--",
        scope.pathspec.as_str(),
    ];
    let output = run_git_checked(&scope.repo_root, &args)?;
    let stdout = String::from_utf8_lossy(&output.stdout);

    let mut branch = current_git_branch(workspace_dir).unwrap_or_else(|| "HEAD".to_string());
    let mut has_upstream = false;
    let mut ahead = 0u32;
    let mut behind = 0u32;
    let mut entries = Vec::new();

    for line in stdout.lines() {
        if line.starts_with("## ") {
            let parsed = parse_branch_header(line, current_git_branch(workspace_dir));
            branch = parsed.0;
            has_upstream = parsed.1;
            ahead = parsed.2;
            behind = parsed.3;
            continue;
        }
        let mut chars = line.chars();
        let Some(x) = chars.next() else { continue };
        let Some(y) = chars.next() else { continue };
        if chars.next() != Some(' ') {
            continue;
        }
        let raw_path = chars.as_str();
        let Some(kind) = classify_porcelain_xy(x, y) else {
            continue;
        };
        let is_rename_or_copy = matches!(x, 'R' | 'C') || matches!(y, 'R' | 'C');
        let path_token = if is_rename_or_copy {
            extract_rename_destination(raw_path)
        } else {
            raw_path
        };
        let repo_rel = unquote_git_path(path_token);
        let rel_path = match &scope.prefix_with_slash {
            Some(prefix) => match repo_rel.strip_prefix(prefix.as_str()) {
                Some(stripped) if !stripped.is_empty() => stripped.to_string(),
                _ => continue,
            },
            None => repo_rel,
        };
        let (display_label, entity_kind) =
            map_entry_label(workspace_dir, &rel_path, kind, collections, requests, sets);
        entries.push(GitChangedEntry {
            rel_path,
            kind,
            display_label,
            entity_kind,
        });
    }

    let has_conflicts = entries.iter().any(|e| e.kind == GitChangeKind::Conflicted);

    Ok(GitWorkspaceStatus {
        repo_root: scope.repo_root,
        branch,
        ahead,
        behind,
        has_upstream,
        has_conflicts,
        entries,
    })
}

/// Refreshes `CATALOG.md`, stages ONLY files inside `workspace_dir`, creates a Git commit
/// with `message`, and returns the short commit SHA.
pub fn git_commit_workspace(
    workspace_dir: &Path,
    workspace_name: &str,
    collections: &Collections,
    requests: &[SavedRequest],
    message: &str,
) -> Result<String, GitOpError> {
    let message = message.trim();
    if message.is_empty() {
        return Err(GitOpError::EmptyCommitMessage);
    }

    let scope = resolve_repo_and_scope(workspace_dir)?;

    write_catalog_if_git_workspace(workspace_dir, workspace_name, collections, requests)?;

    let add_args = ["add", "-A", "--", scope.pathspec.as_str()];
    run_git_checked(&scope.repo_root, &add_args)?;

    let staged_args = [
        "diff",
        "--cached",
        "--name-only",
        "--",
        scope.pathspec.as_str(),
    ];
    let staged_out = run_git_checked(&scope.repo_root, &staged_args)?;
    let staged_list = String::from_utf8_lossy(&staged_out.stdout);
    if staged_list.trim().is_empty() {
        return Err(GitOpError::NothingToCommit);
    }

    let commit_args = ["commit", "-m", message];
    let commit_out = run_git_raw(&scope.repo_root, &commit_args)?;
    if !commit_out.status.success() {
        let conflicts = list_unmerged_files(&scope.repo_root);
        if !conflicts.is_empty() {
            return Err(GitOpError::MergeConflict(conflicts));
        }
        return Err(GitOpError::CommandFailed {
            cmd: format_git_cmd(&commit_args),
            stderr: combined_error_text(&commit_out),
        });
    }

    let sha_out = run_git_checked(&scope.repo_root, &["rev-parse", "--short", "HEAD"])?;
    Ok(String::from_utf8_lossy(&sha_out.stdout).trim().to_string())
}

/// Runs `git pull --rebase --autostash` in the workspace's Git repository and returns concise
/// output, or [`GitOpError::MergeConflict`] if rebase conflicts occur.
pub fn git_pull_rebase(workspace_dir: &Path) -> Result<String, GitOpError> {
    let scope = resolve_repo_and_scope(workspace_dir)?;
    let args = ["pull", "--rebase", "--autostash"];
    let output = run_git_raw(&scope.repo_root, &args)?;
    if output.status.success() {
        return Ok(concise_success_output(&output, "Already up to date."));
    }

    let conflicts = list_unmerged_files(&scope.repo_root);
    if !conflicts.is_empty() {
        return Err(GitOpError::MergeConflict(conflicts));
    }

    let combined = format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let parsed_conflicts: Vec<String> = combined
        .lines()
        .filter_map(|line| {
            line.strip_prefix("CONFLICT ")
                .and_then(|rest| rest.rsplit_once(" in "))
                .map(|(_, path)| path.trim().to_string())
        })
        .collect();
    if !parsed_conflicts.is_empty() {
        return Err(GitOpError::MergeConflict(parsed_conflicts));
    }

    Err(GitOpError::CommandFailed {
        cmd: format_git_cmd(&args),
        stderr: combined_error_text(&output),
    })
}

/// Runs `git push` in the workspace's Git repository and returns concise output.
pub fn git_push(workspace_dir: &Path) -> Result<String, GitOpError> {
    let scope = resolve_repo_and_scope(workspace_dir)?;
    let args = ["push"];
    let output = run_git_checked(&scope.repo_root, &args)?;
    Ok(concise_success_output(&output, "Pushed successfully."))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::folders::Folder;
    use crate::model::{Method, RequestDraft, RequestKind};

    fn run_test_git(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .current_dir(dir)
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("LC_MESSAGES", "C")
            .env("LANGUAGE", "C")
            .args(args)
            .output()
            .expect("git command should spawn in test");
        assert!(
            out.status.success(),
            "git {:?} failed in {}:\nstdout: {}\nstderr: {}",
            args,
            dir.display(),
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout)
            .trim_end_matches(['\r', '\n'])
            .to_string()
    }

    fn configure_local_identity(repo: &Path) {
        run_test_git(repo, &["config", "user.name", "GetCat Test"]);
        run_test_git(repo, &["config", "user.email", "test@getcat.local"]);
        run_test_git(repo, &["config", "commit.gpgsign", "false"]);
    }

    fn init_repo_with_bare_remote(base: &Path) -> (PathBuf, PathBuf) {
        let bare = base.join("remote.git");
        fs::create_dir_all(&bare).unwrap();
        run_test_git(&bare, &["init", "--bare", "-b", "main"]);

        let repo = base.join("work");
        fs::create_dir_all(&repo).unwrap();
        run_test_git(&repo, &["init", "-b", "main"]);
        configure_local_identity(&repo);
        run_test_git(&repo, &["remote", "add", "origin", bare.to_str().unwrap()]);

        fs::write(repo.join("README.md"), "# Repo\n").unwrap();
        run_test_git(&repo, &["add", "README.md"]);
        run_test_git(&repo, &["commit", "-m", "initial commit"]);
        run_test_git(&repo, &["push", "-u", "origin", "main"]);

        (bare, repo)
    }

    #[test]
    fn reads_branch_from_normal_repo_and_worktree() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        fs::create_dir_all(repo.join(".git")).unwrap();
        fs::create_dir_all(repo.join(".getcat/requests")).unwrap();
        fs::write(repo.join(".git/HEAD"), "ref: refs/heads/feat/workspaces\n").unwrap();
        assert_eq!(
            current_git_branch(&repo.join(".getcat")).as_deref(),
            Some("feat/workspaces")
        );

        // Detached HEAD
        fs::write(
            repo.join(".git/HEAD"),
            "0123456789abcdef0123456789abcdef01234567\n",
        )
        .unwrap();
        assert_eq!(current_git_branch(&repo).as_deref(), Some("0123456"));

        // Worktree `.git` file
        let wt = dir.path().join("wt");
        let gitdir = dir.path().join("gitdir-wt");
        fs::create_dir_all(&wt).unwrap();
        fs::create_dir_all(&gitdir).unwrap();
        fs::write(gitdir.join("HEAD"), "ref: refs/heads/hotfix\n").unwrap();
        fs::write(wt.join(".git"), format!("gitdir: {}\n", gitdir.display())).unwrap();
        assert_eq!(current_git_branch(&wt).as_deref(), Some("hotfix"));
    }

    #[test]
    fn ensure_gitignore_is_idempotent_and_preserves_existing_rules() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join(".gitignore"), "*.log\n").unwrap();
        ensure_gitignore(dir.path()).unwrap();
        let first = fs::read_to_string(dir.path().join(".gitignore")).unwrap();
        assert!(first.starts_with("*.log\n"));
        assert!(first.contains("secrets.enc\n"));
        assert!(first.contains("cookies.json\n"));

        ensure_gitignore(dir.path()).unwrap();
        let second = fs::read_to_string(dir.path().join(".gitignore")).unwrap();
        assert_eq!(first, second);
    }

    #[test]
    fn detects_git_conflict_markers() {
        let conflicted =
            b"{\n<<<<<<< HEAD\n  \"name\": \"a\"\n=======\n  \"name\": \"b\"\n>>>>>>> main\n}\n";
        assert!(has_git_conflict_markers(conflicted));
        assert!(!has_git_conflict_markers(br#"{"version":1}"#));
    }

    #[test]
    fn parses_porcelain_branch_headers_and_quoted_paths() {
        assert_eq!(
            parse_branch_header("## No commits yet on main", None),
            ("main".into(), false, 0, 0)
        );
        assert_eq!(
            parse_branch_header("## main", None),
            ("main".into(), false, 0, 0)
        );
        assert_eq!(
            parse_branch_header("## main...origin/main", None),
            ("main".into(), true, 0, 0)
        );
        assert_eq!(
            parse_branch_header("## feat/git...origin/feat/git [ahead 2]", None),
            ("feat/git".into(), true, 2, 0)
        );
        assert_eq!(
            parse_branch_header("## main...origin/main [behind 4]", None),
            ("main".into(), true, 0, 4)
        );
        assert_eq!(
            parse_branch_header("## main...origin/main [ahead 3, behind 5]", None),
            ("main".into(), true, 3, 5)
        );
        assert_eq!(
            parse_branch_header("## main...origin/main [gone]", None),
            ("main".into(), false, 0, 0)
        );
        assert_eq!(
            parse_branch_header("## HEAD (no branch)", Some("abc1234".into())),
            ("abc1234".into(), false, 0, 0)
        );

        assert_eq!(
            unquote_git_path(r#"".getcat/file \"quoted\" \344\270\255.json""#),
            ".getcat/file \"quoted\" 中.json"
        );
        assert_eq!(
            extract_rename_destination(r#""old -> name.json" -> "new name.json""#),
            r#""new name.json""#
        );
        assert_eq!(
            extract_rename_destination(".getcat/old.json -> .getcat/new.json"),
            ".getcat/new.json"
        );
    }

    #[test]
    fn git_status_detailed_maps_entities_and_scopes_to_workspace_dir() {
        let dir = tempfile::tempdir().unwrap();

        // Plain non-Git directory returns NotAGitRepo
        let plain = dir.path().join("not-a-repo");
        fs::create_dir_all(&plain).unwrap();
        let err = git_status_detailed(
            &plain,
            &Collections::default(),
            &[],
            &VariableSets::default(),
        )
        .unwrap_err();
        assert!(matches!(err, GitOpError::NotAGitRepo));

        let (_bare, repo) = init_repo_with_bare_remote(dir.path());
        let ws = repo.join(".getcat");
        fs::create_dir_all(ws.join("requests")).unwrap();
        fs::create_dir_all(ws.join("folders")).unwrap();
        fs::create_dir_all(ws.join("environments")).unwrap();

        let api = Folder::new("API", None);
        let users = Folder::new("Users", Some(api.id));
        let collections = Collections {
            folders: vec![api.clone(), users.clone()],
        };

        let mut req_http = SavedRequest::new(
            "Create User",
            RequestDraft {
                method: Method::Post,
                url: "https://api.example.com/users".into(),
                ..Default::default()
            },
        );
        req_http.folder = Some(users.id);

        let mut req_mcp = SavedRequest::new(
            "List Tools",
            RequestDraft {
                kind: RequestKind::Mcp,
                url: "https://mcp.example.com".into(),
                ..Default::default()
            },
        );
        req_mcp.folder = Some(api.id);

        let req_grpc = SavedRequest::new(
            "ChargeCard",
            RequestDraft {
                kind: RequestKind::Grpc,
                url: "grpc://billing.example.com".into(),
                ..Default::default()
            },
        );

        let deleted_id = Ulid::generate();
        let env_staging = Environment::new("Staging");
        let sets = VariableSets {
            environments: vec![env_staging.clone()],
            ..Default::default()
        };

        // Commit a tracked request that we will then delete on disk, plus globals.json
        let deleted_rel = format!("requests/{deleted_id}.json");
        fs::write(ws.join(&deleted_rel), "{}").unwrap();
        fs::write(ws.join("globals.json"), r#"{"version":1,"globals":[]}"#).unwrap();
        run_test_git(&repo, &["add", ".getcat"]);
        run_test_git(&repo, &["commit", "-m", "seed workspace"]);

        // Now create diverse changes inside `.getcat/` and unrelated changes outside `.getcat/`
        fs::remove_file(ws.join(&deleted_rel)).unwrap();
        fs::write(
            ws.join("globals.json"),
            r#"{"version":1,"globals":[{"key":"host","value":"a"}]}"#,
        )
        .unwrap();
        fs::write(ws.join(format!("requests/{}.json", req_http.id)), "{}").unwrap();
        fs::write(ws.join(format!("requests/{}.json", req_mcp.id)), "{}").unwrap();
        fs::write(ws.join(format!("requests/{}.json", req_grpc.id)), "{}").unwrap();
        fs::write(ws.join(format!("folders/{}.json", users.id)), "{}").unwrap();
        fs::write(
            ws.join(format!("environments/{}.json", env_staging.id)),
            "{}",
        )
        .unwrap();
        fs::write(ws.join("workspace.meta.json"), "{}").unwrap();
        fs::write(ws.join("CATALOG.md"), "# Catalog\n").unwrap();

        // Unrelated files outside workspace_dir must be excluded from status!
        fs::write(repo.join("README.md"), "# Modified outside\n").unwrap();
        fs::write(repo.join("outside.txt"), "do not include").unwrap();

        let status = git_status_detailed(
            &ws,
            &collections,
            &[req_http.clone(), req_mcp.clone(), req_grpc.clone()],
            &sets,
        )
        .unwrap();

        assert_eq!(status.repo_root, repo);
        assert_eq!(status.branch, "main");
        assert!(status.has_upstream);
        assert_eq!(status.ahead, 1);
        assert_eq!(status.behind, 0);
        assert!(!status.has_conflicts);

        // Verify unrelated files are excluded
        assert!(
            !status
                .entries
                .iter()
                .any(|e| e.rel_path.contains("README.md") || e.rel_path.contains("outside.txt")),
            "unrelated files outside workspace_dir leaked into status: {:?}",
            status.entries
        );

        let find = |rel: &str| {
            status
                .entries
                .iter()
                .find(|e| e.rel_path == rel)
                .unwrap_or_else(|| panic!("missing entry for {rel} in {:?}", status.entries))
        };

        let e_http = find(&format!("requests/{}.json", req_http.id));
        assert_eq!(e_http.kind, GitChangeKind::Untracked);
        assert_eq!(e_http.display_label, "POST API/Users/Create User");
        assert_eq!(e_http.entity_kind, "request");

        let e_mcp = find(&format!("requests/{}.json", req_mcp.id));
        assert_eq!(e_mcp.display_label, "MCP API/List Tools");
        assert_eq!(e_mcp.entity_kind, "request");

        let e_grpc = find(&format!("requests/{}.json", req_grpc.id));
        assert_eq!(e_grpc.display_label, "gRPC ChargeCard");
        assert_eq!(e_grpc.entity_kind, "request");

        let e_del = find(&deleted_rel);
        assert_eq!(e_del.kind, GitChangeKind::Deleted);
        assert_eq!(e_del.display_label, format!("Deleted request {deleted_id}"));
        assert_eq!(e_del.entity_kind, "request");

        let e_folder = find(&format!("folders/{}.json", users.id));
        assert_eq!(e_folder.display_label, "Folder: API/Users");
        assert_eq!(e_folder.entity_kind, "folder");

        let e_env = find(&format!("environments/{}.json", env_staging.id));
        assert_eq!(e_env.display_label, "Environment: Staging");
        assert_eq!(e_env.entity_kind, "environment");

        let e_globals = find("globals.json");
        assert_eq!(e_globals.kind, GitChangeKind::Modified);
        assert_eq!(e_globals.display_label, "Global Variables");
        assert_eq!(e_globals.entity_kind, "globals");

        let e_meta = find("workspace.meta.json");
        assert_eq!(e_meta.display_label, "Workspace Settings");
        assert_eq!(e_meta.entity_kind, "workspace_meta");

        let e_catalog = find("CATALOG.md");
        assert_eq!(e_catalog.display_label, "API Catalog Index");
        assert_eq!(e_catalog.entity_kind, "catalog");
    }

    #[test]
    fn git_commit_workspace_scopes_staging_refreshes_catalog_and_validates_errors() {
        let dir = tempfile::tempdir().unwrap();
        let (_bare, repo) = init_repo_with_bare_remote(dir.path());
        let ws = repo.join(".getcat");
        fs::create_dir_all(ws.join("requests")).unwrap();

        let api = Folder::new("API", None);
        let collections = Collections {
            folders: vec![api.clone()],
        };
        let mut req = SavedRequest::new(
            "Ping",
            RequestDraft {
                method: Method::Get,
                url: "https://api.example.com/ping".into(),
                ..Default::default()
            },
        );
        req.folder = Some(api.id);
        let requests = vec![req.clone()];

        // Empty / whitespace message is rejected before touching git
        let err =
            git_commit_workspace(&ws, "Demo", &collections, &requests, "   \n  ").unwrap_err();
        assert!(matches!(err, GitOpError::EmptyCommitMessage));

        // Create workspace request + unrelated modified & untracked files outside workspace_dir
        fs::write(ws.join(format!("requests/{}.json", req.id)), "{}").unwrap();
        fs::write(repo.join("README.md"), "# Unrelated edit\n").unwrap();
        fs::write(repo.join("scratch.txt"), "stay untracked\n").unwrap();

        let sha =
            git_commit_workspace(&ws, "Demo API", &collections, &requests, "Add Ping request")
                .unwrap();
        assert!(
            sha.len() >= 7 && sha.bytes().all(|b| b.is_ascii_hexdigit()),
            "expected short hex SHA, got {sha:?}"
        );

        // CATALOG.md was automatically generated and committed
        let catalog = fs::read_to_string(ws.join("CATALOG.md")).unwrap();
        assert!(catalog.contains("# Demo API — API Catalog"));
        assert!(catalog.contains(&format!("requests/{}.json", req.id)));

        let committed_files = run_test_git(&repo, &["show", "--pretty=", "--name-only", "HEAD"]);
        assert!(committed_files.contains(&format!(".getcat/requests/{}.json", req.id)));
        assert!(committed_files.contains(".getcat/CATALOG.md"));
        assert!(!committed_files.contains("README.md"));
        assert!(!committed_files.contains("scratch.txt"));

        // Unrelated files outside workspace_dir remain unstaged in git status!
        let outside_status = run_test_git(&repo, &["status", "--porcelain=v1"]);
        assert!(outside_status.contains(" M README.md"));
        assert!(outside_status.contains("?? scratch.txt"));

        // Second commit with no workspace changes returns NothingToCommit (despite outside changes!)
        let err = git_commit_workspace(
            &ws,
            "Demo API",
            &collections,
            &requests,
            "Should not commit",
        )
        .unwrap_err();
        assert!(matches!(err, GitOpError::NothingToCommit));
    }

    #[test]
    fn git_push_and_pull_rebase_sync_and_detect_conflicts() {
        let dir = tempfile::tempdir().unwrap();
        let (bare, repo_a) = init_repo_with_bare_remote(dir.path());

        // Clone a second working copy B from the same bare remote
        let repo_b = dir.path().join("work_b");
        run_test_git(
            dir.path(),
            &["clone", bare.to_str().unwrap(), repo_b.to_str().unwrap()],
        );
        configure_local_identity(&repo_b);

        // Commit workspace file in A and push
        let ws_a = repo_a.join(".getcat");
        fs::create_dir_all(&ws_a).unwrap();
        fs::write(ws_a.join("globals.json"), "{\n  \"val\": \"from-a\"\n}\n").unwrap();
        git_commit_workspace(&ws_a, "Team", &Collections::default(), &[], "Add globals").unwrap();

        let status_before_push = git_status_detailed(
            &ws_a,
            &Collections::default(),
            &[],
            &VariableSets::default(),
        )
        .unwrap();
        assert_eq!(status_before_push.ahead, 1);

        let push_out = git_push(&ws_a).unwrap();
        assert!(!push_out.is_empty());

        let status_after_push = git_status_detailed(
            &ws_a,
            &Collections::default(),
            &[],
            &VariableSets::default(),
        )
        .unwrap();
        assert_eq!(status_after_push.ahead, 0);
        assert_eq!(status_after_push.behind, 0);

        // Pull in B and verify B receives the workspace files
        let ws_b = repo_b.join(".getcat");
        fs::create_dir_all(&ws_b).unwrap();
        let pull_out = git_pull_rebase(&ws_b).unwrap();
        assert!(!pull_out.is_empty());
        assert_eq!(
            fs::read_to_string(ws_b.join("globals.json")).unwrap(),
            "{\n  \"val\": \"from-a\"\n}\n"
        );

        // Create a real conflict: A and B both edit `.getcat/globals.json` differently
        fs::write(ws_a.join("globals.json"), "{\n  \"val\": \"edit-a\"\n}\n").unwrap();
        git_commit_workspace(
            &ws_a,
            "Team",
            &Collections::default(),
            &[],
            "A edits globals",
        )
        .unwrap();
        git_push(&ws_a).unwrap();

        fs::write(ws_b.join("globals.json"), "{\n  \"val\": \"edit-b\"\n}\n").unwrap();
        git_commit_workspace(
            &ws_b,
            "Team",
            &Collections::default(),
            &[],
            "B edits globals",
        )
        .unwrap();

        let err = git_pull_rebase(&ws_b).unwrap_err();
        match err {
            GitOpError::MergeConflict(files) => {
                assert!(
                    files.iter().any(|f| f.ends_with("globals.json")),
                    "expected globals.json in conflict list, got {files:?}"
                );
            }
            other => panic!("expected MergeConflict, got {other:?}"),
        }

        // Detailed status must surface has_conflicts = true and Conflicted kind
        let conflict_status = git_status_detailed(
            &ws_b,
            &Collections::default(),
            &[],
            &VariableSets::default(),
        )
        .unwrap();
        assert!(conflict_status.has_conflicts);
        let globals_entry = conflict_status
            .entries
            .iter()
            .find(|e| e.rel_path == "globals.json")
            .expect("globals.json should appear in conflicted status");
        assert_eq!(globals_entry.kind, GitChangeKind::Conflicted);
        assert_eq!(globals_entry.display_label, "Global Variables");
    }

    #[test]
    fn workspace_at_repo_root_works_for_status_and_commit() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("root-ws");
        fs::create_dir_all(repo.join("requests")).unwrap();
        run_test_git(&repo, &["init", "-b", "main"]);
        configure_local_identity(&repo);

        let req = SavedRequest::new(
            "Health",
            RequestDraft {
                method: Method::Get,
                url: "https://example.test/health".into(),
                ..Default::default()
            },
        );
        fs::write(repo.join(format!("requests/{}.json", req.id)), "{}").unwrap();

        let status = git_status_detailed(
            &repo,
            &Collections::default(),
            std::slice::from_ref(&req),
            &VariableSets::default(),
        )
        .unwrap();
        assert_eq!(status.branch, "main");
        assert!(!status.has_upstream);
        assert_eq!(status.entries.len(), 1);
        assert_eq!(status.entries[0].display_label, "GET Health");

        let sha = git_commit_workspace(
            &repo,
            "Root WS",
            &Collections::default(),
            std::slice::from_ref(&req),
            "Initial workspace commit",
        )
        .unwrap();
        assert!(sha.len() >= 7);

        let clean = git_status_detailed(
            &repo,
            &Collections::default(),
            std::slice::from_ref(&req),
            &VariableSets::default(),
        )
        .unwrap();
        assert!(clean.entries.is_empty());
    }

    #[test]
    fn handles_staged_added_renamed_and_non_git_errors() {
        let dir = tempfile::tempdir().unwrap();

        // Non-Git errors across commit/pull/push
        let plain = dir.path().join("plain");
        fs::create_dir_all(&plain).unwrap();
        assert!(matches!(
            git_commit_workspace(&plain, "Plain", &Collections::default(), &[], "msg"),
            Err(GitOpError::NotAGitRepo)
        ));
        assert!(matches!(
            git_pull_rebase(&plain),
            Err(GitOpError::NotAGitRepo)
        ));
        assert!(matches!(git_push(&plain), Err(GitOpError::NotAGitRepo)));

        let (_bare, repo) = init_repo_with_bare_remote(dir.path());
        let ws = repo.join(".getcat");
        fs::create_dir_all(ws.join("requests")).unwrap();

        let req_old = SavedRequest::new(
            "Old Req",
            RequestDraft {
                method: Method::Get,
                url: "https://example.test/old".into(),
                ..Default::default()
            },
        );
        let req_new = SavedRequest::new(
            "New Req",
            RequestDraft {
                method: Method::Put,
                url: "https://example.test/new".into(),
                ..Default::default()
            },
        );

        let old_file = format!("requests/{}.json", req_old.id);
        let new_file = format!("requests/{}.json", req_new.id);
        let payload = crate::store::codec::encode(&req_old).unwrap();
        fs::write(ws.join(&old_file), &payload).unwrap();
        run_test_git(&repo, &["add", ".getcat"]);
        run_test_git(&repo, &["commit", "-m", "add old req"]);

        // Stage a rename + stage a newly added file
        run_test_git(
            &repo,
            &[
                "mv",
                &format!(".getcat/{old_file}"),
                &format!(".getcat/{new_file}"),
            ],
        );
        fs::write(ws.join("workspace.meta.json"), "{}").unwrap();
        run_test_git(&repo, &["add", ".getcat/workspace.meta.json"]);

        let status = git_status_detailed(
            &ws,
            &Collections::default(),
            std::slice::from_ref(&req_new),
            &VariableSets::default(),
        )
        .unwrap();

        let renamed = status
            .entries
            .iter()
            .find(|e| e.rel_path == new_file)
            .expect("renamed request should be listed");
        assert_eq!(renamed.kind, GitChangeKind::Renamed);
        assert_eq!(renamed.display_label, "PUT New Req");

        let added = status
            .entries
            .iter()
            .find(|e| e.rel_path == "workspace.meta.json")
            .expect("staged workspace.meta.json should be listed");
        assert_eq!(added.kind, GitChangeKind::Added);
        assert_eq!(added.display_label, "Workspace Settings");
    }
}
