//! Git helpers for external folder-backed workspaces.
//!
//! Includes both pure filesystem helpers (detecting `.git` roots including worktrees, reading
//! the active branch from `.git/HEAD`, maintaining `.gitignore`, and detecting merge conflict
//! markers) and `git`-CLI-backed workspace operations (scoped human-readable status, scoped
//! commit with `CATALOG.md` refresh, pull `--rebase --autostash`, and push).

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Output};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::diff::{self as text_diff, DiffLine};
use crate::folders::Collections;
use crate::folders::effective::compose;
use crate::model::{
    AuthConfig, BodyKind, Environment, KeyValue, SavedRequest, Ulid, Variable, VariableSets,
};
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

/// Multi-step Git operation currently paused in the repository (e.g. awaiting conflict resolution).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GitInProgressOp {
    #[default]
    None,
    Rebase,
    Merge,
    CherryPick,
    Revert,
}

impl GitInProgressOp {
    /// Returns `true` if a multi-step Git operation is actively paused.
    pub fn is_active(self) -> bool {
        !matches!(self, Self::None)
    }

    /// Returns a concise English name for this in-progress operation.
    pub fn label(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Rebase => "rebase",
            Self::Merge => "merge",
            Self::CherryPick => "cherry-pick",
            Self::Revert => "revert",
        }
    }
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
    #[error("invalid Git branch or ref name: {0}")]
    InvalidRefName(String),
    #[error("invalid workspace file path: {0}")]
    InvalidPath(String),
    #[error("no Git remote is configured for this repository")]
    NoRemoteConfigured,
    #[error("branch `{0}` has no upstream branch on the remote")]
    NoUpstreamBranch(String),
    #[error("HEAD is detached; switch to a branch first")]
    DetachedHead,
    #[error("repository has no commits yet")]
    NoCommitsYet,
    #[error("Git author identity is not configured (set user.name and user.email)")]
    MissingIdentity,
    #[error("remote contains commits you do not have locally; pull before pushing")]
    NonFastForward,
    #[error("Git authentication failed: {0}")]
    AuthFailed(String),
    #[error("cannot complete operation while a Git {0} is in progress")]
    InProgressOperation(String),
    #[error("invalid Git remote URL: {0}")]
    InvalidRemoteUrl(String),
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
    pub has_remote: bool,
    pub is_detached: bool,
    pub is_unborn: bool,
    pub in_progress_op: GitInProgressOp,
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

fn normalize_lexical_path(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => match out.components().next_back() {
                Some(Component::Normal(_)) => {
                    out.pop();
                }
                Some(Component::RootDir | Component::Prefix(_)) => {}
                _ => out.push(comp.as_os_str()),
            },
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn resolve_repo_and_scope(workspace_dir: &Path) -> Result<RepoScope, GitOpError> {
    let candidate = if workspace_dir.is_relative() {
        normalize_lexical_path(&std::env::current_dir()?.join(workspace_dir))
    } else {
        normalize_lexical_path(workspace_dir)
    };

    let (effective_ws, repo_root) = if let Some(root) = detect_git_root(&candidate) {
        (candidate, normalize_lexical_path(&root))
    } else if let Ok(canon) = fs::canonicalize(&candidate)
        && let Some(root) = detect_git_root(&canon)
    {
        (canon, normalize_lexical_path(&root))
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
    let mut cmd = Command::new("git");
    cmd.current_dir(repo_root)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("LC_MESSAGES", "C")
        .env("LANGUAGE", "C")
        .args(args);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // CREATE_NO_WINDOW prevents flashing console windows in GUI apps.
        cmd.creation_flags(0x0800_0000);
    }
    cmd.output().map_err(|e| {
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

fn is_missing_identity_error(stderr: &str) -> bool {
    let lower = stderr.to_ascii_lowercase();
    lower.contains("author identity unknown")
        || lower.contains("committer identity unknown")
        || lower.contains("unable to auto-detect email")
        || lower.contains("empty ident name")
        || lower.contains("please tell me who you are")
}

fn is_non_fast_forward_error(stderr: &str) -> bool {
    let lower = stderr.to_ascii_lowercase();
    lower.contains("non-fast-forward")
        || lower.contains("fetch first")
        || lower.contains("[rejected]")
        || lower.contains("updates were rejected because the tip of your current branch is behind")
        || lower.contains("updates were rejected because the remote contains work")
}

fn is_auth_error(stderr: &str) -> bool {
    let lower = stderr.to_ascii_lowercase();
    lower.contains("authentication failed")
        || lower.contains("could not read username")
        || lower.contains("could not read password")
        || lower.contains("terminal prompts disabled")
        || lower.contains("permission denied (publickey")
        || (lower.contains("permission to ") && lower.contains("denied"))
        || lower.contains("host key verification failed")
        || lower.contains("access denied")
        || lower.contains("invalid username or")
        || lower.contains("returned error: 401")
        || lower.contains("returned error: 403")
        || lower.contains("please make sure you have the correct access rights")
}

fn classify_remote_error(cmd: String, stderr: String, check_nff: bool) -> GitOpError {
    if is_auth_error(&stderr) {
        return GitOpError::AuthFailed(stderr);
    }
    if check_nff && is_non_fast_forward_error(&stderr) {
        return GitOpError::NonFastForward;
    }
    GitOpError::CommandFailed { cmd, stderr }
}

fn resolve_git_dir_via_git(repo_root: &Path) -> Option<PathBuf> {
    if let Ok(out) = run_git_raw(repo_root, &["rev-parse", "--git-dir"])
        && out.status.success()
    {
        let raw = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if !raw.is_empty() {
            let p = PathBuf::from(raw);
            return Some(if p.is_absolute() {
                p
            } else {
                repo_root.join(p)
            });
        }
    }
    resolve_git_dir(repo_root)
}

fn in_progress_op_for_repo(repo_root: &Path) -> GitInProgressOp {
    let Some(git_dir) = resolve_git_dir_via_git(repo_root) else {
        return GitInProgressOp::None;
    };
    if git_dir.join("rebase-merge").exists() || git_dir.join("rebase-apply").exists() {
        GitInProgressOp::Rebase
    } else if git_dir.join("MERGE_HEAD").exists() {
        GitInProgressOp::Merge
    } else if git_dir.join("CHERRY_PICK_HEAD").exists() {
        GitInProgressOp::CherryPick
    } else if git_dir.join("REVERT_HEAD").exists() {
        GitInProgressOp::Revert
    } else {
        GitInProgressOp::None
    }
}

/// Detects any paused multi-step Git operation (rebase, merge, cherry-pick, or revert).
pub fn git_in_progress_op(workspace_dir: &Path) -> Result<GitInProgressOp, GitOpError> {
    let scope = resolve_repo_and_scope(workspace_dir)?;
    Ok(in_progress_op_for_repo(&scope.repo_root))
}

fn current_symbolic_branch(repo_root: &Path) -> Option<String> {
    run_git_raw(repo_root, &["symbolic-ref", "--quiet", "--short", "HEAD"])
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|s| !s.is_empty())
}

fn list_remotes(repo_root: &Path) -> Result<Vec<String>, GitOpError> {
    let out = run_git_checked(repo_root, &["remote"])?;
    Ok(String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_string)
        .collect())
}

fn git_config_get(repo_root: &Path, key: &str) -> Option<String> {
    run_git_raw(repo_root, &["config", "--get", key])
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|s| !s.is_empty())
}

fn ref_exists(repo_root: &Path, full_ref: &str) -> bool {
    run_git_raw(repo_root, &["show-ref", "--verify", "--quiet", full_ref])
        .is_ok_and(|o| o.status.success())
}

fn resolve_target_remote(
    repo_root: &Path,
    branch: &str,
    for_push: bool,
) -> Result<String, GitOpError> {
    let remotes = list_remotes(repo_root)?;
    if remotes.is_empty() {
        return Err(GitOpError::NoRemoteConfigured);
    }
    if for_push {
        if let Some(r) = git_config_get(repo_root, &format!("branch.{branch}.pushRemote"))
            && remotes.contains(&r)
        {
            return Ok(r);
        }
        if let Some(r) = git_config_get(repo_root, "remote.pushDefault")
            && remotes.contains(&r)
        {
            return Ok(r);
        }
    }
    if let Some(r) = git_config_get(repo_root, &format!("branch.{branch}.remote"))
        && remotes.contains(&r)
    {
        return Ok(r);
    }
    if remotes.iter().any(|r| r == "origin") {
        return Ok("origin".to_string());
    }
    if remotes.len() == 1 {
        return Ok(remotes[0].clone());
    }
    Err(GitOpError::CommandFailed {
        cmd: "git remote".to_string(),
        stderr: format!(
            "multiple remotes configured ({}) and no default remote or `origin` is set for branch `{branch}`",
            remotes.join(", ")
        ),
    })
}

fn list_unmerged_files(repo_root: &Path) -> Vec<String> {
    let Ok(output) = run_git_raw(repo_root, &["diff", "--name-only", "--diff-filter=U", "-z"])
    else {
        return Vec::new();
    };
    if !output.status.success() {
        return Vec::new();
    }
    output
        .stdout
        .split(|&b| b == 0)
        .filter(|s| !s.is_empty())
        .map(|s| String::from_utf8_lossy(s).into_owned())
        .collect()
}

#[derive(Debug, PartialEq, Eq)]
struct ParsedBranchHeader {
    branch: String,
    has_upstream: bool,
    is_detached: bool,
    is_unborn: bool,
    ahead: u32,
    behind: u32,
}

/// Parses a `git status --porcelain=v1 -b` branch header line (`## ...`).
fn parse_branch_header(header: &str, fallback_branch: Option<String>) -> ParsedBranchHeader {
    let rest = header.strip_prefix("## ").unwrap_or(header).trim();

    if let Some(unborn) = rest
        .strip_prefix("No commits yet on ")
        .or_else(|| rest.strip_prefix("Initial commit on "))
    {
        let branch = unborn
            .split_once("...")
            .map(|(local, _)| local)
            .unwrap_or(unborn)
            .trim()
            .to_string();
        return ParsedBranchHeader {
            branch,
            has_upstream: false,
            is_detached: false,
            is_unborn: true,
            ahead: 0,
            behind: 0,
        };
    }

    if rest.starts_with("HEAD (no branch)") {
        return ParsedBranchHeader {
            branch: fallback_branch.unwrap_or_else(|| "HEAD".to_string()),
            has_upstream: false,
            is_detached: true,
            is_unborn: false,
            ahead: 0,
            behind: 0,
        };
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

        return ParsedBranchHeader {
            branch,
            has_upstream: !gone,
            is_detached: false,
            is_unborn: false,
            ahead,
            behind,
        };
    }

    ParsedBranchHeader {
        branch: rest.to_string(),
        has_upstream: false,
        is_detached: false,
        is_unborn: false,
        ahead: 0,
        behind: 0,
    }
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

/// Runs `git status --porcelain=v1 -b -z -uall` scoped strictly to `workspace_dir` and maps each
/// changed workspace entity path into a human-readable display label.
pub fn git_status_detailed(
    workspace_dir: &Path,
    collections: &Collections,
    requests: &[SavedRequest],
    sets: &VariableSets,
) -> Result<GitWorkspaceStatus, GitOpError> {
    let scope = resolve_repo_and_scope(workspace_dir)?;
    let args = [
        "--literal-pathspecs",
        "status",
        "--porcelain=v1",
        "-b",
        "-z",
        "-uall",
        "--",
        scope.pathspec.as_str(),
    ];
    let output = run_git_checked(&scope.repo_root, &args)?;

    let mut branch = current_git_branch(workspace_dir).unwrap_or_else(|| "HEAD".to_string());
    let mut has_upstream = false;
    let mut is_detached = false;
    let mut is_unborn = false;
    let mut ahead = 0u32;
    let mut behind = 0u32;
    let mut entries = Vec::new();

    let mut records = output.stdout.split(|&b| b == 0).peekable();
    while let Some(rec) = records.next() {
        if rec.is_empty() {
            continue;
        }
        if rec.starts_with(b"## ") {
            let header = String::from_utf8_lossy(rec);
            let parsed = parse_branch_header(&header, current_git_branch(workspace_dir));
            branch = parsed.branch;
            has_upstream = parsed.has_upstream;
            is_detached = parsed.is_detached;
            is_unborn = parsed.is_unborn;
            ahead = parsed.ahead;
            behind = parsed.behind;
            continue;
        }
        if rec.len() < 4 || rec[2] != b' ' {
            continue;
        }
        let x = rec[0] as char;
        let y = rec[1] as char;
        let is_rename_or_copy = matches!(x, 'R' | 'C') || matches!(y, 'R' | 'C');
        let repo_rel = String::from_utf8_lossy(&rec[3..]).into_owned();
        if is_rename_or_copy {
            // In porcelain v1 `-z` mode, rename/copy records are followed by an extra NUL-terminated
            // original path (`XY <dest>\0<orig>\0`); consume it so it is not parsed as a separate entry.
            let _ = records.next();
        }
        let Some(kind) = classify_porcelain_xy(x, y) else {
            continue;
        };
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

    let has_remote = !list_remotes(&scope.repo_root)?.is_empty();
    let in_progress_op = in_progress_op_for_repo(&scope.repo_root);
    if !has_upstream
        && has_remote
        && !is_unborn
        && let Ok(out) = run_git_raw(
            &scope.repo_root,
            &["rev-list", "--count", "HEAD", "--not", "--remotes"],
        )
        && out.status.success()
        && let Ok(count) = String::from_utf8_lossy(&out.stdout).trim().parse::<u32>()
    {
        ahead = count;
    }

    let has_conflicts = entries.iter().any(|e| e.kind == GitChangeKind::Conflicted)
        || !list_unmerged_files(&scope.repo_root).is_empty();

    Ok(GitWorkspaceStatus {
        repo_root: scope.repo_root,
        branch,
        ahead,
        behind,
        has_upstream,
        has_remote,
        is_detached,
        is_unborn,
        in_progress_op,
        has_conflicts,
        entries,
    })
}

/// Refreshes `CATALOG.md`, stages ONLY files inside `workspace_dir`, creates a Git commit
/// scoped strictly to `workspace_dir` with `message`, and returns the short commit SHA.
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

    // Reject unresolved conflicts or paused multi-step operations BEFORE touching CATALOG.md
    // or staging anything so conflict markers are never silently cleared and committed.
    let conflicts = list_unmerged_files(&scope.repo_root);
    if !conflicts.is_empty() {
        return Err(GitOpError::MergeConflict(conflicts));
    }
    let op = in_progress_op_for_repo(&scope.repo_root);
    if op.is_active() {
        return Err(GitOpError::InProgressOperation(op.label().to_string()));
    }

    write_catalog_if_git_workspace(workspace_dir, workspace_name, collections, requests)?;

    let add_args = [
        "--literal-pathspecs",
        "add",
        "-A",
        "--",
        scope.pathspec.as_str(),
    ];
    run_git_checked(&scope.repo_root, &add_args)?;

    let staged_args = [
        "--literal-pathspecs",
        "diff",
        "--cached",
        "--name-only",
        "-z",
        "--",
        scope.pathspec.as_str(),
    ];
    let staged_out = run_git_checked(&scope.repo_root, &staged_args)?;
    if staged_out.stdout.is_empty() {
        return Err(GitOpError::NothingToCommit);
    }

    let mut commit_args = vec!["--literal-pathspecs", "commit", "-m", message];
    if scope.prefix_with_slash.is_some() {
        // Scope the commit strictly to the workspace directory so pre-staged files outside
        // `.getcat` are never swept into a GetCat workspace commit.
        commit_args.push("--");
        commit_args.push(scope.pathspec.as_str());
    }
    let commit_out = run_git_raw(&scope.repo_root, &commit_args)?;
    if !commit_out.status.success() {
        let conflicts = list_unmerged_files(&scope.repo_root);
        if !conflicts.is_empty() {
            return Err(GitOpError::MergeConflict(conflicts));
        }
        let stderr = combined_error_text(&commit_out);
        if is_missing_identity_error(&stderr) {
            return Err(GitOpError::MissingIdentity);
        }
        return Err(GitOpError::CommandFailed {
            cmd: format_git_cmd(&commit_args),
            stderr,
        });
    }

    let sha_out = run_git_checked(&scope.repo_root, &["rev-parse", "--short", "HEAD"])?;
    Ok(String::from_utf8_lossy(&sha_out.stdout).trim().to_string())
}

/// Runs `git pull --rebase --autostash` in the workspace's Git repository and returns concise
/// output, or [`GitOpError::MergeConflict`] if rebase conflicts occur.
pub fn git_pull_rebase(workspace_dir: &Path) -> Result<String, GitOpError> {
    let scope = resolve_repo_and_scope(workspace_dir)?;

    let op = in_progress_op_for_repo(&scope.repo_root);
    if op.is_active() {
        return Err(GitOpError::InProgressOperation(op.label().to_string()));
    }
    let existing_conflicts = list_unmerged_files(&scope.repo_root);
    if !existing_conflicts.is_empty() {
        return Err(GitOpError::MergeConflict(existing_conflicts));
    }

    let branch = current_symbolic_branch(&scope.repo_root).ok_or(GitOpError::DetachedHead)?;
    if list_remotes(&scope.repo_root)?.is_empty() {
        return Err(GitOpError::NoRemoteConfigured);
    }

    let has_head = has_head_commit(&scope.repo_root);
    let has_valid_upstream = run_git_raw(
        &scope.repo_root,
        &["rev-parse", "--verify", "--quiet", "@{upstream}"],
    )
    .is_ok_and(|o| o.status.success());

    if has_valid_upstream && has_head {
        let args = ["pull", "--rebase", "--autostash"];
        let output = run_git_raw(&scope.repo_root, &args)?;
        if output.status.success() {
            return Ok(concise_success_output(&output, "Already up to date."));
        }
        let conflicts = list_unmerged_files(&scope.repo_root);
        if !conflicts.is_empty() {
            return Err(GitOpError::MergeConflict(conflicts));
        }
        return Err(classify_remote_error(
            format_git_cmd(&args),
            combined_error_text(&output),
            false,
        ));
    }

    // Upstream is missing, gone, or HEAD is unborn: fetch remote and check if `<remote>/<branch>` exists.
    let remote = resolve_target_remote(&scope.repo_root, &branch, false)?;
    let fetch_args = ["fetch", "--prune", remote.as_str()];
    let fetch_out = run_git_raw(&scope.repo_root, &fetch_args)?;
    if !fetch_out.status.success() {
        return Err(classify_remote_error(
            format_git_cmd(&fetch_args),
            combined_error_text(&fetch_out),
            false,
        ));
    }

    let remote_ref = format!("refs/remotes/{remote}/{branch}");
    if !ref_exists(&scope.repo_root, &remote_ref) {
        return Err(GitOpError::NoUpstreamBranch(branch));
    }

    let upstream_short = format!("{remote}/{branch}");
    if !has_head {
        let merge_args = ["merge", "--ff-only", remote_ref.as_str()];
        let merge_out = run_git_raw(&scope.repo_root, &merge_args)?;
        if !merge_out.status.success() {
            let conflicts = list_unmerged_files(&scope.repo_root);
            if !conflicts.is_empty() {
                return Err(GitOpError::MergeConflict(conflicts));
            }
            return Err(GitOpError::CommandFailed {
                cmd: format_git_cmd(&merge_args),
                stderr: combined_error_text(&merge_out),
            });
        }
        let _ = run_git_raw(
            &scope.repo_root,
            &["branch", "--set-upstream-to", &upstream_short, &branch],
        );
        return Ok(concise_success_output(&merge_out, "Already up to date."));
    }

    let pull_args = [
        "pull",
        "--rebase",
        "--autostash",
        remote.as_str(),
        branch.as_str(),
    ];
    let output = run_git_raw(&scope.repo_root, &pull_args)?;
    if output.status.success() {
        let _ = run_git_raw(
            &scope.repo_root,
            &["branch", "--set-upstream-to", &upstream_short, &branch],
        );
        return Ok(concise_success_output(&output, "Already up to date."));
    }

    let conflicts = list_unmerged_files(&scope.repo_root);
    if !conflicts.is_empty() {
        return Err(GitOpError::MergeConflict(conflicts));
    }
    Err(classify_remote_error(
        format_git_cmd(&pull_args),
        combined_error_text(&output),
        false,
    ))
}

/// Pushes the current branch to its configured remote, automatically setting upstream (`-u`)
/// when no valid matching upstream branch exists yet.
pub fn git_push(workspace_dir: &Path) -> Result<String, GitOpError> {
    let scope = resolve_repo_and_scope(workspace_dir)?;

    if !has_head_commit(&scope.repo_root) {
        return Err(GitOpError::NoCommitsYet);
    }
    let op = in_progress_op_for_repo(&scope.repo_root);
    if op.is_active() {
        return Err(GitOpError::InProgressOperation(op.label().to_string()));
    }
    let branch = current_symbolic_branch(&scope.repo_root).ok_or(GitOpError::DetachedHead)?;

    let remote = resolve_target_remote(&scope.repo_root, &branch, true)?;

    let has_valid_upstream = run_git_raw(
        &scope.repo_root,
        &["rev-parse", "--verify", "--quiet", "@{upstream}"],
    )
    .is_ok_and(|o| o.status.success());
    let expected_merge_ref = format!("refs/heads/{branch}");
    let merge_ref_matches = git_config_get(&scope.repo_root, &format!("branch.{branch}.merge"))
        .as_deref()
        == Some(expected_merge_ref.as_str());

    let (output, cmd_str) = if has_valid_upstream && merge_ref_matches {
        let args = ["push"];
        (run_git_raw(&scope.repo_root, &args)?, format_git_cmd(&args))
    } else {
        let args = [
            "push",
            "--set-upstream",
            remote.as_str(),
            expected_merge_ref.as_str(),
        ];
        (run_git_raw(&scope.repo_root, &args)?, format_git_cmd(&args))
    };

    if !output.status.success() {
        return Err(classify_remote_error(
            cmd_str,
            combined_error_text(&output),
            true,
        ));
    }
    Ok(concise_success_output(&output, "Pushed successfully."))
}

/// Pre-flight Git inspection of a candidate workspace directory (read-only and non-blocking).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct GitDirInspection {
    pub is_git_repo: bool,
    pub repo_root: Option<PathBuf>,
    /// Relative workspace scope inside `repo_root` (`None` at repo root, `Some(".getcat")` in subdir).
    pub rel_scope: Option<String>,
    pub branch: Option<String>,
    pub remote_origin: Option<String>,
    /// `true` when `dir` is the root of a Git repo that already holds non-GetCat project files.
    pub is_non_empty_code_root: bool,
    /// Up to 4 sample non-GetCat files/directories found at `dir` when `is_non_empty_code_root` is true.
    pub detected_project_entries: Vec<String>,
}

fn parse_remote_section_name(line: &str) -> Option<String> {
    let inner = line.strip_prefix('[')?.strip_suffix(']')?.trim();
    let (section, rest) = inner.split_once(char::is_whitespace)?;
    if !section.eq_ignore_ascii_case("remote") {
        return None;
    }
    let quoted = rest.trim().strip_prefix('"')?.strip_suffix('"')?;
    let mut name = String::with_capacity(quoted.len());
    let mut chars = quoted.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            if let Some(esc) = chars.next() {
                name.push(esc);
            }
        } else {
            name.push(c);
        }
    }
    Some(name)
}

/// Decodes a `git-config(1)` value: strips leading horizontal whitespace, unquoted trailing
/// whitespace and `#`/`;` inline comments, removes enclosing/inline double quotes, and unescapes
/// `\\`, `\"`, `\n`, `\t`, and `\b`.
fn parse_git_config_value(raw: &str) -> String {
    let trimmed_start = raw.trim_start_matches([' ', '\t']);
    let mut out = String::with_capacity(trimmed_start.len());
    let mut chars = trimmed_start.chars();
    let mut in_quotes = false;
    let mut last_kept_len = 0;

    while let Some(c) = chars.next() {
        match c {
            '\\' => {
                let Some(esc) = chars.next() else {
                    break;
                };
                match esc {
                    '\\' => out.push('\\'),
                    '"' => out.push('"'),
                    'n' => out.push('\n'),
                    't' => out.push('\t'),
                    'b' => out.push('\x08'),
                    other => out.push(other),
                }
                last_kept_len = out.len();
            }
            '"' => {
                in_quotes = !in_quotes;
                last_kept_len = out.len();
            }
            '#' | ';' if !in_quotes => break,
            other => {
                out.push(other);
                if in_quotes || !matches!(other, ' ' | '\t') {
                    last_kept_len = out.len();
                }
            }
        }
    }
    out.truncate(last_kept_len);
    out
}

fn read_origin_from_git_config(git_dir: &Path) -> Option<String> {
    let config_path = if git_dir.join("config").is_file() {
        git_dir.join("config")
    } else if let Ok(common) = fs::read_to_string(git_dir.join("commondir")) {
        let trimmed = common.trim();
        let common_path = PathBuf::from(trimmed);
        let resolved = if common_path.is_absolute() {
            common_path
        } else {
            git_dir.join(common_path)
        };
        resolved.join("config")
    } else {
        return None;
    };

    let content = fs::read_to_string(config_path).ok()?;
    let mut current_remote: Option<String> = None;
    let mut origin_url: Option<String> = None;
    let mut first_remote_url: Option<String> = None;

    for raw_line in content.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            current_remote = parse_remote_section_name(line);
            continue;
        }
        if let Some(ref remote_name) = current_remote
            && let Some((k, v)) = line.split_once('=')
            && k.trim().eq_ignore_ascii_case("url")
        {
            let url = parse_git_config_value(v);
            if !url.is_empty() {
                if remote_name == "origin" {
                    origin_url = Some(url.clone());
                }
                if first_remote_url.is_none() {
                    first_remote_url = Some(url);
                }
            }
        }
    }
    origin_url.or(first_remote_url)
}

fn is_ignored_or_getcat_entry(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        ".git"
            | ".gitignore"
            | ".gitattributes"
            | ".ds_store"
            | "thumbs.db"
            | "catalog.md"
            | "workspace.meta.json"
            | "globals.json"
            | "collections.json"
            | "variables.json"
            | "secrets.shared.enc"
            | "requests"
            | "folders"
            | "environments"
            | ".getcat-local"
    ) || lower.starts_with("readme")
        || lower.starts_with("license")
}

/// Inspects `dir` (even if a not-yet-created subdir inside an existing repo) for Git repository
/// metadata, workspace relative scope, remote `origin`, and whether `dir` is a non-empty code root.
pub fn inspect_git_dir(dir: &Path) -> GitDirInspection {
    let existing_anchor = {
        let mut cursor = Some(dir);
        let mut found = None;
        while let Some(p) = cursor {
            if p.exists() {
                found = Some(p.to_path_buf());
                break;
            }
            cursor = p.parent();
        }
        found
    };
    let Some(anchor) = existing_anchor else {
        return GitDirInspection::default();
    };
    let Some(repo_root) = detect_git_root(&anchor) else {
        return GitDirInspection::default();
    };

    let branch = current_git_branch(&repo_root);
    let remote_origin = resolve_git_dir(&repo_root)
        .and_then(|gd| read_origin_from_git_config(&gd))
        .or_else(|| git_config_get(&repo_root, "remote.origin.url"))
        .or_else(|| {
            list_remotes(&repo_root)
                .ok()
                .and_then(|remotes| remotes.into_iter().next())
                .and_then(|name| git_config_get(&repo_root, &format!("remote.{name}.url")))
        });

    let canon_root = fs::canonicalize(&repo_root).unwrap_or_else(|_| repo_root.clone());
    let effective_dir = if dir.exists() {
        fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf())
    } else if let Ok(rel_tail) = dir.strip_prefix(&anchor) {
        let canon_anchor = fs::canonicalize(&anchor).unwrap_or_else(|_| anchor.clone());
        canon_anchor.join(rel_tail)
    } else {
        dir.to_path_buf()
    };

    let rel_scope = effective_dir
        .strip_prefix(&canon_root)
        .ok()
        .map(|rel| {
            rel.components()
                .filter_map(|c| match c {
                    Component::Normal(seg) => Some(seg.to_string_lossy().into_owned()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("/")
        })
        .filter(|s| !s.is_empty());

    let mut detected_project_entries = Vec::new();
    if rel_scope.is_none()
        && effective_dir.is_dir()
        && let Ok(entries) = fs::read_dir(&effective_dir)
    {
        let mut names: Vec<(String, bool)> = entries
            .flatten()
            .filter_map(|entry| {
                let name = entry.file_name().to_string_lossy().into_owned();
                if is_ignored_or_getcat_entry(&name) {
                    return None;
                }
                let is_dir = entry.file_type().map(|t| t.is_dir()).unwrap_or(false);
                Some((name, is_dir))
            })
            .collect();
        names.sort_by(|a, b| a.0.cmp(&b.0));
        for (name, is_dir) in names.into_iter().take(4) {
            if is_dir {
                detected_project_entries.push(format!("{name}/"));
            } else {
                detected_project_entries.push(name);
            }
        }
    }
    let is_non_empty_code_root = !detected_project_entries.is_empty();

    GitDirInspection {
        is_git_repo: true,
        repo_root: Some(canon_root),
        rel_scope,
        branch,
        remote_origin,
        is_non_empty_code_root,
        detected_project_entries,
    }
}

fn validate_ref_name_inner(raw: &str, allow_head: bool) -> Result<String, GitOpError> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed == "@"
        || (!allow_head && trimmed == "HEAD")
        || trimmed.starts_with('-')
        || trimmed.starts_with('/')
        || trimmed.ends_with('/')
        || trimmed.ends_with('.')
        || trimmed.contains("..")
        || trimmed.contains("//")
        || trimmed.contains("@{")
        || trimmed
            .split('/')
            .any(|part| part.is_empty() || part.starts_with('.') || part.ends_with(".lock"))
        || trimmed.chars().any(|c| {
            c.is_whitespace()
                || c.is_control()
                || matches!(c, '~' | '^' | ':' | '?' | '*' | '[' | '\\')
        })
    {
        return Err(GitOpError::InvalidRefName(raw.to_string()));
    }
    Ok(trimmed.to_string())
}

fn validate_ref_name(raw: &str) -> Result<String, GitOpError> {
    validate_ref_name_inner(raw, false)
}

fn validate_revision(raw: &str) -> Result<String, GitOpError> {
    validate_ref_name_inner(raw, true)
}

fn validate_rel_path(rel_path: &str) -> Result<String, GitOpError> {
    if rel_path.is_empty() || rel_path.contains('\0') {
        return Err(GitOpError::InvalidPath(rel_path.to_string()));
    }
    let normalized = rel_path.replace('\\', "/");
    if normalized.starts_with('/') {
        return Err(GitOpError::InvalidPath(rel_path.to_string()));
    }
    let mut parts = Vec::new();
    for comp in Path::new(&normalized).components() {
        match comp {
            Component::Normal(seg) => parts.push(seg.to_string_lossy().into_owned()),
            _ => return Err(GitOpError::InvalidPath(rel_path.to_string())),
        }
    }
    if parts.is_empty() {
        return Err(GitOpError::InvalidPath(rel_path.to_string()));
    }
    Ok(parts.join("/"))
}

fn scope_repo_rel(scope: &RepoScope, rel_path: &str) -> Result<String, GitOpError> {
    let clean = validate_rel_path(rel_path)?;
    Ok(match &scope.prefix_with_slash {
        Some(prefix) => format!("{prefix}{clean}"),
        None => clean,
    })
}

fn has_head_commit(repo_root: &Path) -> bool {
    run_git_raw(repo_root, &["rev-parse", "--verify", "HEAD"]).is_ok_and(|out| out.status.success())
}

/// Configures or updates the `origin` remote URL for the workspace's Git repository.
pub fn git_set_remote_origin(workspace_dir: &Path, url: &str) -> Result<(), GitOpError> {
    if url.chars().any(|c| c.is_control()) {
        return Err(GitOpError::InvalidRemoteUrl(url.to_string()));
    }
    let url = url.trim();
    if url.is_empty() || url.starts_with('-') {
        return Err(GitOpError::InvalidRemoteUrl(url.to_string()));
    }
    let scope = resolve_repo_and_scope(workspace_dir)?;
    let has_origin = run_git_raw(&scope.repo_root, &["remote", "get-url", "origin"])
        .is_ok_and(|o| o.status.success());
    let args = if has_origin {
        ["remote", "set-url", "origin", url]
    } else {
        ["remote", "add", "origin", url]
    };
    run_git_checked(&scope.repo_root, &args)?;
    Ok(())
}

/// Initializes a Git repository at `dir` with `default_branch` (defaulting to `"main"`) and an
/// optional `origin` remote URL, without writing GetCat data files.
pub fn git_init_repo(
    dir: &Path,
    default_branch: &str,
    remote_origin: Option<&str>,
) -> Result<GitDirInspection, GitOpError> {
    let branch_raw = default_branch.trim();
    let branch = if branch_raw.is_empty() {
        "main".to_string()
    } else {
        validate_ref_name(branch_raw)?
    };
    fs::create_dir_all(dir)?;

    let init_with_b = run_git_raw(dir, &["init", "-b", &branch])?;
    if !init_with_b.status.success() {
        // Fallback for Git < 2.28 that lacks `git init -b`.
        run_git_checked(dir, &["init"])?;
        let head_ref = format!("refs/heads/{branch}");
        run_git_checked(dir, &["symbolic-ref", "HEAD", &head_ref])?;
    }

    if let Some(url) = remote_origin.filter(|u| !u.trim().is_empty()) {
        git_set_remote_origin(dir, url)?;
    }

    Ok(inspect_git_dir(dir))
}

/// Local or remote branch metadata returned by [`git_list_branches`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitBranchInfo {
    pub name: String,
    pub is_current: bool,
    pub upstream: Option<String>,
    pub is_remote: bool,
}

/// Lists local branches (including an unborn initial branch) and remote-only branches that do
/// not yet have a matching local branch name.
pub fn git_list_branches(workspace_dir: &Path) -> Result<Vec<GitBranchInfo>, GitOpError> {
    let scope = resolve_repo_and_scope(workspace_dir)?;
    // Only consider symbolic HEAD so a detached HEAD SHA is never fabricated as a local branch.
    let current = current_symbolic_branch(&scope.repo_root);
    let output = run_git_checked(
        &scope.repo_root,
        &[
            "for-each-ref",
            "--format=%(refname:short)\t%(upstream:short)",
            "refs/heads",
        ],
    )?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut branches = Vec::new();
    let mut local_names = HashSet::new();
    let mut seen_current = false;

    for line in stdout.lines() {
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            continue;
        }
        let (name, upstream_raw) = trimmed.split_once('\t').unwrap_or((trimmed, ""));
        let is_current = current.as_deref() == Some(name);
        if is_current {
            seen_current = true;
        }
        let upstream = {
            let u = upstream_raw.trim();
            if u.is_empty() {
                None
            } else {
                Some(u.to_string())
            }
        };
        local_names.insert(name.to_string());
        branches.push(GitBranchInfo {
            name: name.to_string(),
            is_current,
            upstream,
            is_remote: false,
        });
    }

    if !seen_current && let Some(cur) = current {
        local_names.insert(cur.clone());
        branches.insert(
            0,
            GitBranchInfo {
                name: cur,
                is_current: true,
                upstream: None,
                is_remote: false,
            },
        );
    }

    // Append remote-only branches (`refs/remotes/<remote>/<branch>`) excluding `*/HEAD`
    // and any branch whose short name already exists locally.
    let mut remotes = list_remotes(&scope.repo_root)?;
    remotes.sort_by_key(|r| std::cmp::Reverse(r.len()));
    let remote_out = run_git_checked(
        &scope.repo_root,
        &["for-each-ref", "--format=%(refname)", "refs/remotes"],
    )?;
    for line in String::from_utf8_lossy(&remote_out.stdout).lines() {
        let trimmed = line.trim_end_matches(['\r', '\n']);
        let Some(short) = trimmed.strip_prefix("refs/remotes/") else {
            continue;
        };
        if short.ends_with("/HEAD") {
            continue;
        }
        let local_equiv = remotes
            .iter()
            .find_map(|r| short.strip_prefix(&format!("{r}/")))
            .or_else(|| short.split_once('/').map(|(_, rest)| rest));
        let Some(local_equiv) = local_equiv else {
            continue;
        };
        if local_equiv.is_empty() || local_equiv == "HEAD" || local_names.contains(local_equiv) {
            continue;
        }
        branches.push(GitBranchInfo {
            name: short.to_string(),
            is_current: false,
            upstream: None,
            is_remote: true,
        });
    }

    branches.sort_by(|a, b| {
        b.is_current
            .cmp(&a.is_current)
            .then_with(|| a.is_remote.cmp(&b.is_remote))
            .then_with(|| {
                let rank = |info: &GitBranchInfo| {
                    if info.is_remote {
                        2u8
                    } else {
                        match info.name.as_str() {
                            "main" => 0u8,
                            "master" => 1u8,
                            _ => 2u8,
                        }
                    }
                };
                rank(a).cmp(&rank(b))
            })
            .then_with(|| a.name.cmp(&b.name))
    });

    Ok(branches)
}

fn run_checkout_with_autostash(repo_root: &Path, args: &[&str]) -> Result<(), GitOpError> {
    let direct = run_git_raw(repo_root, args)?;
    if direct.status.success() {
        return Ok(());
    }

    // Retry with an explicit stash/pop cycle only if there are actually local changes to save.
    let stash = run_git_raw(
        repo_root,
        &["stash", "push", "-u", "-m", "getcat-autostash"],
    )?;
    if !stash.status.success() {
        return Err(GitOpError::CommandFailed {
            cmd: format_git_cmd(args),
            stderr: combined_error_text(&direct),
        });
    }
    let stash_out = String::from_utf8_lossy(&stash.stdout);
    let created_stash = !stash_out.contains("No local changes to save");
    if !created_stash {
        return Err(GitOpError::CommandFailed {
            cmd: format_git_cmd(args),
            stderr: combined_error_text(&direct),
        });
    }

    let checkout = run_git_raw(repo_root, args)?;
    if !checkout.status.success() {
        let checkout_err = combined_error_text(&checkout);
        let pop = run_git_raw(repo_root, &["stash", "pop"])?;
        if !pop.status.success() {
            let conflicts = list_unmerged_files(repo_root);
            if !conflicts.is_empty() {
                return Err(GitOpError::MergeConflict(conflicts));
            }
            return Err(GitOpError::CommandFailed {
                cmd: format_git_cmd(args),
                stderr: format!(
                    "{checkout_err}; rollback `git stash pop` also failed (changes remain in stash): {}",
                    combined_error_text(&pop)
                ),
            });
        }
        return Err(GitOpError::CommandFailed {
            cmd: format_git_cmd(args),
            stderr: checkout_err,
        });
    }

    let pop = run_git_raw(repo_root, &["stash", "pop"])?;
    if !pop.status.success() {
        let conflicts = list_unmerged_files(repo_root);
        if !conflicts.is_empty() {
            return Err(GitOpError::MergeConflict(conflicts));
        }
        return Err(GitOpError::CommandFailed {
            cmd: "git stash pop".to_string(),
            stderr: combined_error_text(&pop),
        });
    }

    Ok(())
}

/// Switches the workspace's Git repository to `branch` (local or remote-tracking),
/// autostashing local changes only when the resolved target branch is blocked by a dirty tree.
pub fn git_checkout_branch(workspace_dir: &Path, branch: &str) -> Result<String, GitOpError> {
    let branch = validate_ref_name(branch)?;
    let scope = resolve_repo_and_scope(workspace_dir)?;

    let op = in_progress_op_for_repo(&scope.repo_root);
    if op.is_active() {
        return Err(GitOpError::InProgressOperation(op.label().to_string()));
    }
    let conflicts = list_unmerged_files(&scope.repo_root);
    if !conflicts.is_empty() {
        return Err(GitOpError::MergeConflict(conflicts));
    }

    enum CheckoutTarget {
        Local(String),
        TrackRemote {
            full_remote_ref: String,
            local_name: String,
        },
        UnbornLocal(String),
    }

    let local_ref = format!("refs/heads/{branch}");
    let remote_ref = format!("refs/remotes/{branch}");
    let mut remotes = list_remotes(&scope.repo_root)?;
    remotes.sort_by_key(|r| std::cmp::Reverse(r.len()));

    let target = if ref_exists(&scope.repo_root, &local_ref) {
        CheckoutTarget::Local(branch)
    } else if ref_exists(&scope.repo_root, &remote_ref) {
        let local_name = remotes
            .iter()
            .find_map(|r| branch.strip_prefix(&format!("{r}/")))
            .or_else(|| branch.split_once('/').map(|(_, rest)| rest))
            .map(str::to_string)
            .filter(|name| !name.is_empty() && name != "HEAD")
            .ok_or_else(|| GitOpError::InvalidRefName(branch.clone()))?;
        if ref_exists(&scope.repo_root, &format!("refs/heads/{local_name}")) {
            CheckoutTarget::Local(local_name)
        } else {
            CheckoutTarget::TrackRemote {
                full_remote_ref: remote_ref,
                local_name,
            }
        }
    } else {
        let matching_remotes: Vec<&String> = remotes
            .iter()
            .filter(|r| ref_exists(&scope.repo_root, &format!("refs/remotes/{r}/{branch}")))
            .collect();
        if matching_remotes.len() == 1 {
            CheckoutTarget::TrackRemote {
                full_remote_ref: format!("refs/remotes/{}/{branch}", matching_remotes[0]),
                local_name: branch,
            }
        } else if matching_remotes.len() > 1 {
            let names: Vec<&str> = matching_remotes.iter().map(|s| s.as_str()).collect();
            return Err(GitOpError::CommandFailed {
                cmd: format!("git checkout {branch}"),
                stderr: format!(
                    "branch `{branch}` exists on multiple remotes ({}); specify `<remote>/{branch}` explicitly",
                    names.join(", ")
                ),
            });
        } else if !has_head_commit(&scope.repo_root) {
            CheckoutTarget::UnbornLocal(branch)
        } else {
            return Err(GitOpError::CommandFailed {
                cmd: format!("git checkout {branch}"),
                stderr: format!("branch `{branch}` does not exist locally or on any remote"),
            });
        }
    };

    match target {
        CheckoutTarget::UnbornLocal(name) => {
            let full = format!("refs/heads/{name}");
            run_git_checked(&scope.repo_root, &["symbolic-ref", "HEAD", &full])?;
            Ok(name)
        }
        CheckoutTarget::Local(name) => {
            run_checkout_with_autostash(&scope.repo_root, &["checkout", &name, "--"])?;
            Ok(name)
        }
        CheckoutTarget::TrackRemote {
            full_remote_ref,
            local_name,
        } => {
            run_checkout_with_autostash(
                &scope.repo_root,
                &["checkout", "--track", "-b", &local_name, &full_remote_ref],
            )?;
            Ok(local_name)
        }
    }
}

/// Creates a new local branch and checks it out (optionally starting from `start_point` with
/// `--no-track` so branching from a remote ref like `origin/main` does not bind the wrong upstream).
pub fn git_create_branch(
    workspace_dir: &Path,
    new_branch: &str,
    start_point: Option<&str>,
) -> Result<String, GitOpError> {
    let new_branch = validate_ref_name(new_branch)?;
    let scope = resolve_repo_and_scope(workspace_dir)?;

    let op = in_progress_op_for_repo(&scope.repo_root);
    if op.is_active() {
        return Err(GitOpError::InProgressOperation(op.label().to_string()));
    }
    let conflicts = list_unmerged_files(&scope.repo_root);
    if !conflicts.is_empty() {
        return Err(GitOpError::MergeConflict(conflicts));
    }

    let base = match start_point.map(str::trim).filter(|s| !s.is_empty()) {
        Some(raw) => Some(validate_revision(raw)?),
        None => None,
    };

    if !has_head_commit(&scope.repo_root) {
        if let Some(ref base) = base {
            let commit_spec = format!("{base}^{{commit}}");
            if !run_git_raw(
                &scope.repo_root,
                &["rev-parse", "--verify", "--quiet", &commit_spec],
            )
            .is_ok_and(|o| o.status.success())
            {
                return Err(GitOpError::CommandFailed {
                    cmd: format!("git checkout --no-track -b {new_branch} {base}"),
                    stderr: format!("invalid start point `{base}`"),
                });
            }
            run_git_checked(
                &scope.repo_root,
                &["checkout", "--no-track", "-b", &new_branch, base],
            )?;
            return Ok(new_branch);
        }
        let target = format!("refs/heads/{new_branch}");
        run_git_checked(&scope.repo_root, &["symbolic-ref", "HEAD", &target])?;
        return Ok(new_branch);
    }

    if let Some(ref base) = base {
        let local_exists = ref_exists(&scope.repo_root, &format!("refs/heads/{new_branch}"));
        let commit_spec = format!("{base}^{{commit}}");
        let base_exists = run_git_raw(
            &scope.repo_root,
            &["rev-parse", "--verify", "--quiet", &commit_spec],
        )
        .is_ok_and(|o| o.status.success());

        if !local_exists && base_exists {
            run_checkout_with_autostash(
                &scope.repo_root,
                &["checkout", "--no-track", "-b", &new_branch, base],
            )?;
        } else {
            run_git_checked(
                &scope.repo_root,
                &["checkout", "--no-track", "-b", &new_branch, base],
            )?;
        }
    } else {
        run_git_checked(&scope.repo_root, &["checkout", "-b", &new_branch])?;
    }
    Ok(new_branch)
}

/// Runs `git fetch --all --prune` when at least one remote is configured.
///
/// Returns `Ok(true)` if remotes were fetched, or `Ok(false)` if no remotes are configured.
pub fn git_fetch(workspace_dir: &Path) -> Result<bool, GitOpError> {
    let scope = resolve_repo_and_scope(workspace_dir)?;
    let remotes = list_remotes(&scope.repo_root)?;
    if remotes.is_empty() {
        return Ok(false);
    }
    let args = ["fetch", "--all", "--prune"];
    let output = run_git_raw(&scope.repo_root, &args)?;
    if !output.status.success() {
        return Err(classify_remote_error(
            format_git_cmd(&args),
            combined_error_text(&output),
            false,
        ));
    }
    Ok(true)
}

fn find_staged_rename_source(repo_root: &Path, target_repo_rel: &str) -> Option<String> {
    let out = run_git_raw(
        repo_root,
        &[
            "--literal-pathspecs",
            "diff",
            "--cached",
            "--name-status",
            "-M",
            "-z",
        ],
    )
    .ok()
    .filter(|o| o.status.success())?;

    let mut tokens = out.stdout.split(|&b| b == 0);
    while let Some(status_bytes) = tokens.next() {
        if status_bytes.is_empty() {
            continue;
        }
        let status = String::from_utf8_lossy(status_bytes);
        let first = status.chars().next().unwrap_or('M');
        if matches!(first, 'R' | 'C') {
            let Some(old_bytes) = tokens.next() else {
                break;
            };
            let Some(new_bytes) = tokens.next() else {
                break;
            };
            if first == 'R' && String::from_utf8_lossy(new_bytes) == target_repo_rel {
                return Some(String::from_utf8_lossy(old_bytes).into_owned());
            }
        } else {
            let _ = tokens.next();
        }
    }
    None
}

/// Discards uncommitted modifications to a single workspace file (restoring from `HEAD`,
/// reversing staged renames back to their original path, or removing an untracked/newly-staged file).
pub fn git_discard_entry(workspace_dir: &Path, rel_path: &str) -> Result<(), GitOpError> {
    let scope = resolve_repo_and_scope(workspace_dir)?;
    let clean_rel = validate_rel_path(rel_path)?;
    let repo_rel = scope_repo_rel(&scope, &clean_rel)?;
    let has_head = has_head_commit(&scope.repo_root);

    let rename_source = if has_head {
        find_staged_rename_source(&scope.repo_root, &repo_rel)
    } else {
        None
    };

    let spec = format!("HEAD:{repo_rel}");
    let exists_in_head = has_head
        && run_git_raw(&scope.repo_root, &["cat-file", "-e", &spec])
            .is_ok_and(|o| o.status.success());

    if exists_in_head {
        run_git_checked(
            &scope.repo_root,
            &[
                "--literal-pathspecs",
                "reset",
                "-q",
                "HEAD",
                "--",
                &repo_rel,
            ],
        )?;
        run_git_checked(
            &scope.repo_root,
            &["--literal-pathspecs", "checkout", "HEAD", "--", &repo_rel],
        )?;
    } else {
        run_git_checked(
            &scope.repo_root,
            &[
                "--literal-pathspecs",
                "rm",
                "-f",
                "--cached",
                "--ignore-unmatch",
                "-q",
                "--",
                &repo_rel,
            ],
        )?;
        let abs = scope.repo_root.join(&repo_rel);
        if let Ok(meta) = abs.symlink_metadata() {
            if meta.is_dir() && !meta.file_type().is_symlink() {
                fs::remove_dir_all(&abs)?;
            } else {
                fs::remove_file(&abs)?;
            }
        }
    }

    if let Some(old_repo_rel) = rename_source {
        run_git_checked(
            &scope.repo_root,
            &[
                "--literal-pathspecs",
                "reset",
                "-q",
                "HEAD",
                "--",
                &old_repo_rel,
            ],
        )?;
        run_git_checked(
            &scope.repo_root,
            &[
                "--literal-pathspecs",
                "checkout",
                "HEAD",
                "--",
                &old_repo_rel,
            ],
        )?;
    }

    Ok(())
}

/// Which side of a Git merge/rebase conflict to keep.
///
/// Always expressed semantically from the user's perspective:
/// - [`ConflictSide::Ours`] = **Keep Local**
/// - [`ConflictSide::Theirs`] = **Take Remote**
///
/// Internally, [`git_resolve_conflict`] maps these to Git's stage 2 (`--ours`) and stage 3
/// (`--theirs`), automatically inverting during an active `git rebase` where Git swaps
/// `ours` (upstream/remote) and `theirs` (replayed local commit).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConflictSide {
    /// Keep Local changes.
    Ours,
    /// Take Remote / incoming changes.
    Theirs,
}

/// Returns `true` when an active Git rebase is paused in the workspace's repository.
pub fn is_rebase_in_progress(workspace_dir: &Path) -> bool {
    matches!(
        git_in_progress_op(workspace_dir),
        Ok(GitInProgressOp::Rebase)
    )
}

/// Resolves a conflicted workspace file by selecting either [`ConflictSide::Ours`] (Keep Local)
/// or [`ConflictSide::Theirs`] (Take Remote) and staging the result.
pub fn git_resolve_conflict(
    workspace_dir: &Path,
    rel_path: &str,
    side: ConflictSide,
) -> Result<(), GitOpError> {
    let scope = resolve_repo_and_scope(workspace_dir)?;
    let repo_rel = scope_repo_rel(&scope, rel_path)?;

    // During rebase, Git resets HEAD to upstream (stage 2 / --ours) and replays the local commit
    // (stage 3 / --theirs), so Keep Local (`Ours`) maps to stage 3 / `--theirs` and Take Remote
    // (`Theirs`) maps to stage 2 / `--ours`.
    let is_rebase = matches!(
        in_progress_op_for_repo(&scope.repo_root),
        GitInProgressOp::Rebase
    );
    let (target_stage, flag) = match (side, is_rebase) {
        (ConflictSide::Ours, false) | (ConflictSide::Theirs, true) => ("2", "--ours"),
        (ConflictSide::Theirs, false) | (ConflictSide::Ours, true) => ("3", "--theirs"),
    };

    // Inspect unmerged index stages using `-z` to handle modify/delete conflicts accurately.
    let stages_out = run_git_raw(
        &scope.repo_root,
        &[
            "--literal-pathspecs",
            "ls-files",
            "-u",
            "-z",
            "--",
            &repo_rel,
        ],
    )?;
    let stage_entries: Vec<&[u8]> = stages_out
        .stdout
        .split(|&b| b == 0)
        .filter(|s| !s.is_empty())
        .collect();
    let has_target_stage = stage_entries.iter().any(|entry| {
        let text = String::from_utf8_lossy(entry);
        let meta = text.split('\t').next().unwrap_or("");
        meta.split_whitespace()
            .nth(2)
            .is_some_and(|stage| stage == target_stage)
    });

    if !stage_entries.is_empty() && !has_target_stage {
        run_git_checked(
            &scope.repo_root,
            &["--literal-pathspecs", "rm", "-f", "--", &repo_rel],
        )?;
        return Ok(());
    }

    run_git_checked(
        &scope.repo_root,
        &["--literal-pathspecs", "checkout", flag, "--", &repo_rel],
    )?;
    run_git_checked(
        &scope.repo_root,
        &["--literal-pathspecs", "add", "--", &repo_rel],
    )?;
    Ok(())
}

/// Continues any paused multi-step Git operation (rebase, merge, cherry-pick, or revert)
/// without spawning an interactive editor.
pub fn git_continue_in_progress(workspace_dir: &Path) -> Result<String, GitOpError> {
    let scope = resolve_repo_and_scope(workspace_dir)?;
    let op = in_progress_op_for_repo(&scope.repo_root);
    let (subcmd, fallback_msg): (&str, &str) = match op {
        GitInProgressOp::Rebase => ("rebase", "Rebase completed."),
        GitInProgressOp::Merge => ("merge", "Merge completed."),
        GitInProgressOp::CherryPick => ("cherry-pick", "Cherry-pick completed."),
        GitInProgressOp::Revert => ("revert", "Revert completed."),
        GitInProgressOp::None => {
            let conflicts = list_unmerged_files(&scope.repo_root);
            if !conflicts.is_empty() {
                return Err(GitOpError::MergeConflict(conflicts));
            }
            return Ok("No in-progress Git operation to continue.".to_string());
        }
    };

    let mut cmd = Command::new("git");
    cmd.current_dir(&scope.repo_root)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_EDITOR", ":")
        .env("LC_MESSAGES", "C")
        .env("LANGUAGE", "C")
        .args(["-c", "core.editor=:", subcmd, "--continue"]);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let output = cmd.output().map_err(|e| {
        if e.kind() == io::ErrorKind::NotFound {
            GitOpError::GitNotFound
        } else {
            GitOpError::Io(e)
        }
    })?;
    if output.status.success() {
        return Ok(concise_success_output(&output, fallback_msg));
    }
    let conflicts = list_unmerged_files(&scope.repo_root);
    if !conflicts.is_empty() {
        return Err(GitOpError::MergeConflict(conflicts));
    }
    let stderr = combined_error_text(&output);
    if is_missing_identity_error(&stderr) {
        return Err(GitOpError::MissingIdentity);
    }
    Err(GitOpError::CommandFailed {
        cmd: format!("git {subcmd} --continue"),
        stderr,
    })
}

/// Aborts any paused multi-step Git operation (rebase, merge, cherry-pick, or revert), or resets
/// unmerged index entries (such as a conflicted `stash pop`) cleanly via `git reset --merge`.
pub fn git_abort_in_progress(workspace_dir: &Path) -> Result<(), GitOpError> {
    let scope = resolve_repo_and_scope(workspace_dir)?;
    match in_progress_op_for_repo(&scope.repo_root) {
        GitInProgressOp::Rebase => {
            run_git_checked(&scope.repo_root, &["rebase", "--abort"])?;
        }
        GitInProgressOp::Merge => {
            run_git_checked(&scope.repo_root, &["merge", "--abort"])?;
        }
        GitInProgressOp::CherryPick => {
            run_git_checked(&scope.repo_root, &["cherry-pick", "--abort"])?;
        }
        GitInProgressOp::Revert => {
            run_git_checked(&scope.repo_root, &["revert", "--abort"])?;
        }
        GitInProgressOp::None => {
            if !list_unmerged_files(&scope.repo_root).is_empty() {
                run_git_checked(&scope.repo_root, &["reset", "--merge"])?;
            }
        }
    }
    Ok(())
}

/// Continues a paused Git rebase (or other in-progress multi-step operation) without spawning
/// an interactive editor.
pub fn git_rebase_continue(workspace_dir: &Path) -> Result<String, GitOpError> {
    git_continue_in_progress(workspace_dir)
}

/// Aborts an in-progress Git rebase, merge, cherry-pick, revert, or unmerged stash-pop state.
pub fn git_rebase_abort(workspace_dir: &Path) -> Result<(), GitOpError> {
    git_abort_in_progress(workspace_dir)
}

/// Generates a concise conventional commit message summarizing changed workspace API entities.
pub fn suggest_commit_message(entries: &[GitChangedEntry]) -> String {
    if entries.is_empty() {
        return String::new();
    }
    let meaningful: Vec<&GitChangedEntry> = entries
        .iter()
        .filter(|e| e.entity_kind != "catalog")
        .collect();
    let list = if meaningful.is_empty() {
        entries.iter().collect::<Vec<_>>()
    } else {
        meaningful
    };

    let all_added = list
        .iter()
        .all(|e| matches!(e.kind, GitChangeKind::Added | GitChangeKind::Untracked));
    let all_deleted = list.iter().all(|e| e.kind == GitChangeKind::Deleted);
    let prefix = if all_added {
        "feat(api): add"
    } else if all_deleted {
        "chore(api): remove"
    } else {
        "chore(api): update"
    };

    match list.as_slice() {
        [one] => format!("{prefix} {}", one.display_label),
        [first, second] => format!(
            "{prefix} {} and {}",
            first.display_label, second.display_label
        ),
        [first, rest @ ..] => {
            format!(
                "{prefix} {} and {} other items",
                first.display_label,
                rest.len()
            )
        }
        [] => String::new(),
    }
}

/// One human-readable field change produced by [`git_diff_entity`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SemanticFieldChange {
    pub field: String,
    pub old_value: Option<String>,
    pub new_value: Option<String>,
}

/// Combined semantic field diff and raw line diff for a changed workspace file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitEntityDiff {
    pub rel_path: String,
    pub display_label: String,
    pub kind: GitChangeKind,
    pub semantic: Vec<SemanticFieldChange>,
    pub diff_lines: Vec<DiffLine>,
    pub deleted_lines: usize,
    pub inserted_lines: usize,
}

fn summarize_auth(auth: &AuthConfig) -> String {
    match auth {
        AuthConfig::Inherit => "Inherit".to_string(),
        AuthConfig::None => "None".to_string(),
        AuthConfig::Bearer { .. } => "Bearer Token".to_string(),
        AuthConfig::Basic { username, .. } => format!("Basic ({username})"),
        AuthConfig::ApiKey { key, .. } => format!("API Key ({key})"),
        AuthConfig::Digest { username, .. } => format!("Digest ({username})"),
        AuthConfig::AwsSigV4 {
            region, service, ..
        } => format!("AWS SigV4 ({service}/{region})"),
        AuthConfig::OAuth2 { grant, .. } => format!("OAuth 2.0 ({grant:?})"),
        AuthConfig::JwtBearer { algorithm, .. } => format!("JWT ({algorithm:?})"),
    }
}

fn summarize_body(body: &BodyKind) -> String {
    match body {
        BodyKind::None => "None".to_string(),
        BodyKind::Raw { format, text } => {
            format!("Raw ({format:?}, {} bytes)", text.len())
        }
        BodyKind::FormData { fields } => format!("FormData ({} fields)", fields.len()),
        BodyKind::FormUrlEncoded { fields } => format!("URL-Encoded ({} fields)", fields.len()),
        BodyKind::Binary { path, .. } => format!("Binary ({})", path.display()),
        BodyKind::GraphQl {
            query,
            operation_name,
            ..
        } => {
            if operation_name.is_empty() {
                format!("GraphQL ({} bytes)", query.len())
            } else {
                format!("GraphQL ({operation_name})")
            }
        }
    }
}

fn diff_kv_list(
    prefix: &str,
    old_list: &[KeyValue],
    new_list: &[KeyValue],
    out: &mut Vec<SemanticFieldChange>,
) {
    let to_map = |list: &[KeyValue]| -> BTreeMap<String, String> {
        let mut m = BTreeMap::new();
        for kv in list {
            if kv.enabled && !kv.key.trim().is_empty() {
                m.insert(kv.key.trim().to_string(), kv.value.clone());
            }
        }
        m
    };
    let old_map = to_map(old_list);
    let new_map = to_map(new_list);
    let mut keys: Vec<&String> = old_map.keys().chain(new_map.keys()).collect();
    keys.sort();
    keys.dedup();
    for k in keys {
        let ov = old_map.get(k);
        let nv = new_map.get(k);
        if ov != nv {
            out.push(SemanticFieldChange {
                field: format!("{prefix} · {k}"),
                old_value: ov.cloned(),
                new_value: nv.cloned(),
            });
        }
    }
}

fn diff_var_list(
    prefix: &str,
    old_vars: &[Variable],
    new_vars: &[Variable],
    out: &mut Vec<SemanticFieldChange>,
) {
    let format_var = |v: &Variable| -> String {
        if v.secret {
            "<secret — isolated locally>".to_string()
        } else if !v.enabled {
            format!("{} (disabled)", v.value)
        } else {
            v.value.clone()
        }
    };
    let to_map = |vars: &[Variable]| -> BTreeMap<String, String> {
        let mut m = BTreeMap::new();
        for v in vars {
            if !v.key.trim().is_empty() {
                m.insert(v.key.trim().to_string(), format_var(v));
            }
        }
        m
    };
    let old_map = to_map(old_vars);
    let new_map = to_map(new_vars);
    let mut keys: Vec<&String> = old_map.keys().chain(new_map.keys()).collect();
    keys.sort();
    keys.dedup();
    for k in keys {
        let ov = old_map.get(k);
        let nv = new_map.get(k);
        if ov != nv {
            out.push(SemanticFieldChange {
                field: format!("{prefix} · {k}"),
                old_value: ov.cloned(),
                new_value: nv.cloned(),
            });
        }
    }
}

fn semantic_diff_requests(
    old_req: Option<&SavedRequest>,
    new_req: Option<&SavedRequest>,
    collections: &Collections,
) -> Vec<SemanticFieldChange> {
    let mut out = Vec::new();
    match (old_req, new_req) {
        (None, Some(new_r)) => {
            out.push(SemanticFieldChange {
                field: "Endpoint".to_string(),
                old_value: None,
                new_value: Some(format!(
                    "{} {}",
                    new_r.draft.badge().label(),
                    new_r.draft.url
                )),
            });
            if !new_r.draft.headers.is_empty() {
                diff_kv_list("Header", &[], &new_r.draft.headers, &mut out);
            }
            if new_r.draft.body != BodyKind::None {
                out.push(SemanticFieldChange {
                    field: "Body".to_string(),
                    old_value: None,
                    new_value: Some(summarize_body(&new_r.draft.body)),
                });
            }
        }
        (Some(old_r), None) => {
            out.push(SemanticFieldChange {
                field: "Deleted Endpoint".to_string(),
                old_value: Some(format!(
                    "{} {}",
                    old_r.draft.badge().label(),
                    old_r.draft.url
                )),
                new_value: None,
            });
        }
        (Some(old_r), Some(new_r)) => {
            if old_r.name != new_r.name {
                out.push(SemanticFieldChange {
                    field: "Name".to_string(),
                    old_value: Some(old_r.name.clone()),
                    new_value: Some(new_r.name.clone()),
                });
            }
            if old_r.folder != new_r.folder {
                let fmt_folder = |fid: Option<Ulid>| {
                    fid.map(|id| folder_slash_path(collections, id))
                        .filter(|s| !s.is_empty())
                        .unwrap_or_else(|| "(Root)".to_string())
                };
                out.push(SemanticFieldChange {
                    field: "Folder".to_string(),
                    old_value: Some(fmt_folder(old_r.folder)),
                    new_value: Some(fmt_folder(new_r.folder)),
                });
            }
            let old_badge = old_r.draft.badge().label();
            let new_badge = new_r.draft.badge().label();
            if old_badge != new_badge {
                out.push(SemanticFieldChange {
                    field: "Method / Kind".to_string(),
                    old_value: Some(old_badge.to_string()),
                    new_value: Some(new_badge.to_string()),
                });
            }
            if old_r.draft.url != new_r.draft.url {
                out.push(SemanticFieldChange {
                    field: "URL".to_string(),
                    old_value: Some(old_r.draft.url.clone()),
                    new_value: Some(new_r.draft.url.clone()),
                });
            }
            diff_kv_list("Query", &old_r.draft.params, &new_r.draft.params, &mut out);
            diff_kv_list(
                "Header",
                &old_r.draft.headers,
                &new_r.draft.headers,
                &mut out,
            );
            if old_r.draft.auth != new_r.draft.auth {
                out.push(SemanticFieldChange {
                    field: "Auth".to_string(),
                    old_value: Some(summarize_auth(&old_r.draft.auth)),
                    new_value: Some(summarize_auth(&new_r.draft.auth)),
                });
            }
            if old_r.draft.body != new_r.draft.body {
                out.push(SemanticFieldChange {
                    field: "Body".to_string(),
                    old_value: Some(summarize_body(&old_r.draft.body)),
                    new_value: Some(summarize_body(&new_r.draft.body)),
                });
            }
            if old_r.draft.pre_ops != new_r.draft.pre_ops
                || old_r.draft.post_ops != new_r.draft.post_ops
            {
                out.push(SemanticFieldChange {
                    field: "Pre / Post Ops".to_string(),
                    old_value: Some(format!(
                        "{} pre / {} post",
                        old_r.draft.pre_ops.len(),
                        old_r.draft.post_ops.len()
                    )),
                    new_value: Some(format!(
                        "{} pre / {} post",
                        new_r.draft.pre_ops.len(),
                        new_r.draft.post_ops.len()
                    )),
                });
            }
            if old_r.draft.pre_script != new_r.draft.pre_script
                || old_r.draft.post_script != new_r.draft.post_script
            {
                out.push(SemanticFieldChange {
                    field: "Scripts".to_string(),
                    old_value: Some("Modified".to_string()),
                    new_value: Some("Updated pre/post script".to_string()),
                });
            }
            if old_r.draft.description != new_r.draft.description {
                out.push(SemanticFieldChange {
                    field: "Documentation".to_string(),
                    old_value: Some(format!("{} chars", old_r.draft.description.len())),
                    new_value: Some(format!("{} chars", new_r.draft.description.len())),
                });
            }
        }
        (None, None) => {}
    }
    out
}

/// Computes both semantic API field changes and unified raw JSON diff lines for one workspace file.
pub fn git_diff_entity(
    workspace_dir: &Path,
    rel_path: &str,
    kind: GitChangeKind,
    collections: &Collections,
    requests: &[SavedRequest],
    sets: &VariableSets,
) -> Result<GitEntityDiff, GitOpError> {
    let scope = resolve_repo_and_scope(workspace_dir)?;
    let clean_rel = validate_rel_path(rel_path)?;
    let repo_rel = scope_repo_rel(&scope, &clean_rel)?;

    let old_text = if matches!(kind, GitChangeKind::Added | GitChangeKind::Untracked)
        || !has_head_commit(&scope.repo_root)
    {
        String::new()
    } else {
        let spec = format!("HEAD:{repo_rel}");
        run_git_raw(&scope.repo_root, &["show", &spec])
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
            .unwrap_or_default()
    };

    let new_text = if kind == GitChangeKind::Deleted {
        String::new()
    } else {
        fs::read_to_string(workspace_dir.join(&clean_rel)).unwrap_or_default()
    };

    let diff_lines = text_diff::lines(&old_text, &new_text).unwrap_or_default();
    let (deleted_lines, inserted_lines) = text_diff::counts(&diff_lines);
    let (display_label, entity_kind) =
        map_entry_label(workspace_dir, &clean_rel, kind, collections, requests, sets);

    let mut semantic = Vec::new();
    match entity_kind.as_str() {
        "request" => {
            let old_req = (!old_text.is_empty())
                .then(|| decode::<SavedRequest>(old_text.as_bytes()).ok())
                .flatten();
            let new_req = (!new_text.is_empty())
                .then(|| decode::<SavedRequest>(new_text.as_bytes()).ok())
                .flatten();
            semantic = semantic_diff_requests(old_req.as_ref(), new_req.as_ref(), collections);
        }
        "environment" => {
            let old_env = (!old_text.is_empty())
                .then(|| decode::<Environment>(old_text.as_bytes()).ok())
                .flatten();
            let new_env = (!new_text.is_empty())
                .then(|| decode::<Environment>(new_text.as_bytes()).ok())
                .flatten();
            if let (Some(o), Some(n)) = (&old_env, &new_env)
                && o.name != n.name
            {
                semantic.push(SemanticFieldChange {
                    field: "Environment Name".to_string(),
                    old_value: Some(o.name.clone()),
                    new_value: Some(n.name.clone()),
                });
            }
            diff_var_list(
                "Variable",
                old_env
                    .as_ref()
                    .map(|e| e.variables.as_slice())
                    .unwrap_or(&[]),
                new_env
                    .as_ref()
                    .map(|e| e.variables.as_slice())
                    .unwrap_or(&[]),
                &mut semantic,
            );
        }
        "folder" => {
            let old_f = (!old_text.is_empty())
                .then(|| decode::<FolderFile>(old_text.as_bytes()).ok())
                .flatten();
            let new_f = (!new_text.is_empty())
                .then(|| decode::<FolderFile>(new_text.as_bytes()).ok())
                .flatten();
            if let (Some(o), Some(n)) = (&old_f, &new_f) {
                if o.folder.name != n.folder.name {
                    semantic.push(SemanticFieldChange {
                        field: "Folder Name".to_string(),
                        old_value: Some(o.folder.name.clone()),
                        new_value: Some(n.folder.name.clone()),
                    });
                }
                if o.folder.config.base_url != n.folder.config.base_url {
                    semantic.push(SemanticFieldChange {
                        field: "Base URL".to_string(),
                        old_value: Some(o.folder.config.base_url.clone()),
                        new_value: Some(n.folder.config.base_url.clone()),
                    });
                }
                if o.folder.config.auth != n.folder.config.auth {
                    semantic.push(SemanticFieldChange {
                        field: "Auth".to_string(),
                        old_value: Some(summarize_auth(&o.folder.config.auth)),
                        new_value: Some(summarize_auth(&n.folder.config.auth)),
                    });
                }
                diff_kv_list(
                    "Header",
                    &o.folder.config.headers,
                    &n.folder.config.headers,
                    &mut semantic,
                );
            }
            diff_var_list(
                "Folder Var",
                old_f
                    .as_ref()
                    .map(|f| f.variables.as_slice())
                    .unwrap_or(&[]),
                new_f
                    .as_ref()
                    .map(|f| f.variables.as_slice())
                    .unwrap_or(&[]),
                &mut semantic,
            );
        }
        "globals" => {
            let old_g: Vec<Variable> = if old_text.is_empty() {
                Vec::new()
            } else {
                decode::<Vec<Variable>>(old_text.as_bytes()).unwrap_or_default()
            };
            let new_g: Vec<Variable> = if new_text.is_empty() {
                Vec::new()
            } else {
                decode::<Vec<Variable>>(new_text.as_bytes()).unwrap_or_default()
            };
            diff_var_list("Global", &old_g, &new_g, &mut semantic);
        }
        _ => {}
    }

    if semantic.is_empty() && (deleted_lines > 0 || inserted_lines > 0) {
        semantic.push(SemanticFieldChange {
            field: clean_rel.clone(),
            old_value: (deleted_lines > 0).then(|| format!("-{deleted_lines} lines")),
            new_value: (inserted_lines > 0).then(|| format!("+{inserted_lines} lines")),
        });
    }

    Ok(GitEntityDiff {
        rel_path: clean_rel,
        display_label,
        kind,
        semantic,
        diff_lines,
        deleted_lines,
        inserted_lines,
    })
}

/// Detailed metadata and semantically mapped changed files for one historical commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitCommitDetail {
    pub sha: String,
    pub short_sha: String,
    pub subject: String,
    pub body: String,
    pub author: String,
    pub timestamp_ms: i64,
    pub entries: Vec<GitChangedEntry>,
}

/// Fetches full commit details and maps changed workspace files to human-readable API labels.
pub fn git_commit_detail(
    workspace_dir: &Path,
    sha: &str,
    collections: &Collections,
    requests: &[SavedRequest],
    sets: &VariableSets,
) -> Result<GitCommitDetail, GitOpError> {
    let sha = validate_revision(sha)?;
    let scope = resolve_repo_and_scope(workspace_dir)?;
    let args = [
        "show",
        "-m",
        "--first-parent",
        "--name-status",
        "-z",
        "--format=%H\x1f%h\x1f%an\x1f%ct\x1f%s\x1f%b\x1e",
        sha.as_str(),
    ];
    let output = run_git_checked(&scope.repo_root, &args)?;
    let raw = &output.stdout;
    let sep_pos = raw.iter().position(|&b| b == 0x1e);
    let (header_bytes, files_bytes) = match sep_pos {
        Some(pos) => (&raw[..pos], &raw[pos + 1..]),
        None => (raw.as_slice(), &[][..]),
    };
    let header_str = String::from_utf8_lossy(header_bytes);
    let fields: Vec<&str> = header_str.split('\x1f').collect();
    if fields.len() < 6 {
        return Err(GitOpError::CommandFailed {
            cmd: format!("git show {sha}"),
            stderr: "unexpected commit format output".to_string(),
        });
    }
    let timestamp_ms = fields[3].trim().parse::<i64>().unwrap_or(0) * 1000;
    let mut entries = Vec::new();
    let mut tokens = files_bytes.split(|&b| b == 0);
    while let Some(status_bytes) = tokens.next() {
        let status_raw = String::from_utf8_lossy(status_bytes);
        let status_token = status_raw.trim_matches(['\r', '\n']);
        if status_token.is_empty() {
            continue;
        }
        let status_char = status_token.chars().next().unwrap_or('M');
        let kind = match status_char {
            'A' => GitChangeKind::Added,
            'D' => GitChangeKind::Deleted,
            'R' | 'C' => GitChangeKind::Renamed,
            _ => GitChangeKind::Modified,
        };
        let path_bytes = if matches!(status_char, 'R' | 'C') {
            let _ = tokens.next();
            tokens.next()
        } else {
            tokens.next()
        };
        let Some(path_bytes) = path_bytes else {
            break;
        };
        if path_bytes.is_empty() {
            continue;
        }
        // Preserve leading/trailing spaces in file paths (never `.trim()`).
        let repo_rel = String::from_utf8_lossy(path_bytes).into_owned();
        let (rel_path, display_label, entity_kind) = match &scope.prefix_with_slash {
            Some(prefix) => {
                if let Some(stripped) = repo_rel.strip_prefix(prefix.as_str()) {
                    let (lbl, ek) =
                        map_entry_label(workspace_dir, stripped, kind, collections, requests, sets);
                    (stripped.to_string(), lbl, ek)
                } else {
                    (repo_rel.clone(), repo_rel, "repo_file".to_string())
                }
            }
            None => {
                let (lbl, ek) =
                    map_entry_label(workspace_dir, &repo_rel, kind, collections, requests, sets);
                (repo_rel, lbl, ek)
            }
        };
        entries.push(GitChangedEntry {
            rel_path,
            kind,
            display_label,
            entity_kind,
        });
    }

    Ok(GitCommitDetail {
        sha: fields[0].trim().to_string(),
        short_sha: fields[1].trim().to_string(),
        author: fields[2].trim().to_string(),
        timestamp_ms,
        subject: fields[4].trim().to_string(),
        body: fields[5].trim().to_string(),
        entries,
    })
}

/// Maximum number of concurrent visual branch lanes allocated in the commit graph.
pub const MAX_GRAPH_LANES: usize = 6;

/// Visual category of a Git ref badge attached to a commit row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GitRefBadgeKind {
    Head,
    LocalBranch,
    RemoteBranch,
    Tag,
}

/// One branch/tag/HEAD ref badge displayed beside a commit subject.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitRefBadge {
    pub label: String,
    pub kind: GitRefBadgeKind,
}

/// Vertical anchor inside a fixed-height commit graph row slice.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SegmentY {
    Top,
    Mid,
    Bottom,
}

/// One line or smooth cubic Bezier curve painted inside a single commit row's graph slice.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GraphSegment {
    pub from_lane: usize,
    pub from_y: SegmentY,
    pub to_lane: usize,
    pub to_y: SegmentY,
    pub color_slot: u8,
    pub dashed: bool,
}

/// Self-contained per-row geometry for painting a seamless virtualized Git commit graph.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GraphRowSlice {
    pub node_lane: usize,
    pub node_color_slot: u8,
    pub lane_count: usize,
    pub segments: Vec<GraphSegment>,
}

/// Raw commit record fed into [`layout_commit_graph`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawGitCommit {
    pub sha: String,
    pub short_sha: String,
    pub parents: Vec<String>,
    pub subject: String,
    pub author: String,
    pub timestamp_ms: i64,
    pub refs: Vec<GitRefBadge>,
    pub unpushed: bool,
}

/// Commit row enriched with precomputed lane layout for `uniform_list` + `PathBuilder` rendering.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitGraphCommitRow {
    pub sha: String,
    pub short_sha: String,
    pub parents: Vec<String>,
    pub subject: String,
    pub author: String,
    pub timestamp_ms: i64,
    pub refs: Vec<GitRefBadge>,
    pub unpushed: bool,
    pub slice: GraphRowSlice,
}

#[derive(Clone)]
struct ActiveLane {
    expected_sha: String,
    color_slot: u8,
    dashed: bool,
}

/// Pure Active-Lanes layout algorithm computing seamless per-row commit graph slices.
pub fn layout_commit_graph(raw_commits: Vec<RawGitCommit>) -> Vec<GitGraphCommitRow> {
    let mut lanes: Vec<Option<ActiveLane>> = Vec::new();
    let mut next_color: u8 = 0;
    let mut out = Vec::with_capacity(raw_commits.len());

    let alloc_color = |counter: &mut u8| -> u8 {
        let c = *counter % (MAX_GRAPH_LANES as u8);
        *counter = counter.wrapping_add(1);
        c
    };

    for commit in raw_commits {
        let matching_lanes: Vec<usize> = lanes
            .iter()
            .enumerate()
            .filter_map(|(ix, slot)| {
                slot.as_ref()
                    .filter(|l| l.expected_sha == commit.sha)
                    .map(|_| ix)
            })
            .collect();

        let (node_lane, node_color) = if let Some(&first) = matching_lanes.first() {
            let color = lanes[first].as_ref().map_or(0, |l| l.color_slot);
            (first, color)
        } else if let Some(free) = lanes.iter().position(Option::is_none) {
            (free, alloc_color(&mut next_color))
        } else if lanes.len() < MAX_GRAPH_LANES {
            lanes.push(None);
            (lanes.len() - 1, alloc_color(&mut next_color))
        } else {
            (MAX_GRAPH_LANES - 1, alloc_color(&mut next_color))
        };

        let mut segments = Vec::new();
        let mut pass_through: Vec<(usize, u8, bool)> = Vec::new();

        for (col, slot) in lanes.iter().enumerate() {
            let Some(active) = slot else { continue };
            if matching_lanes.contains(&col) {
                segments.push(GraphSegment {
                    from_lane: col,
                    from_y: SegmentY::Top,
                    to_lane: node_lane,
                    to_y: SegmentY::Mid,
                    color_slot: active.color_slot,
                    dashed: active.dashed,
                });
            } else {
                pass_through.push((col, active.color_slot, active.dashed));
            }
        }

        // Clear all lanes that terminated at this commit before assigning parent expectations.
        for &col in &matching_lanes {
            lanes[col] = None;
        }
        if node_lane < lanes.len() && matching_lanes.is_empty() && lanes[node_lane].is_none() {
            // Fresh branch tip slot is already empty.
        }

        for (parent_ix, parent_sha) in commit.parents.iter().enumerate() {
            let existing = lanes
                .iter()
                .position(|slot| slot.as_ref().is_some_and(|l| l.expected_sha == *parent_sha));

            if let Some(target_lane) = existing {
                let edge_color = if parent_ix == 0 {
                    node_color
                } else {
                    lanes[target_lane]
                        .as_ref()
                        .map_or(node_color, |l| l.color_slot)
                };
                segments.push(GraphSegment {
                    from_lane: node_lane,
                    from_y: SegmentY::Mid,
                    to_lane: target_lane,
                    to_y: SegmentY::Bottom,
                    color_slot: edge_color,
                    dashed: commit.unpushed,
                });
            } else if parent_ix == 0 && node_lane < lanes.len() && lanes[node_lane].is_none() {
                lanes[node_lane] = Some(ActiveLane {
                    expected_sha: parent_sha.clone(),
                    color_slot: node_color,
                    dashed: commit.unpushed,
                });
                segments.push(GraphSegment {
                    from_lane: node_lane,
                    from_y: SegmentY::Mid,
                    to_lane: node_lane,
                    to_y: SegmentY::Bottom,
                    color_slot: node_color,
                    dashed: commit.unpushed,
                });
            } else {
                let edge_color = if parent_ix == 0 {
                    node_color
                } else {
                    alloc_color(&mut next_color)
                };
                let target_lane = if let Some(free) = lanes.iter().position(Option::is_none) {
                    lanes[free] = Some(ActiveLane {
                        expected_sha: parent_sha.clone(),
                        color_slot: edge_color,
                        dashed: commit.unpushed,
                    });
                    free
                } else if lanes.len() < MAX_GRAPH_LANES {
                    lanes.push(Some(ActiveLane {
                        expected_sha: parent_sha.clone(),
                        color_slot: edge_color,
                        dashed: commit.unpushed,
                    }));
                    lanes.len() - 1
                } else {
                    MAX_GRAPH_LANES - 1
                };
                segments.push(GraphSegment {
                    from_lane: node_lane,
                    from_y: SegmentY::Mid,
                    to_lane: target_lane,
                    to_y: SegmentY::Bottom,
                    color_slot: edge_color,
                    dashed: commit.unpushed,
                });
            }
        }

        for (col, color_slot, dashed) in pass_through {
            segments.push(GraphSegment {
                from_lane: col,
                from_y: SegmentY::Top,
                to_lane: col,
                to_y: SegmentY::Bottom,
                color_slot,
                dashed,
            });
        }

        while lanes.last().is_some_and(Option::is_none) {
            lanes.pop();
        }
        let max_seg_lane = segments
            .iter()
            .flat_map(|s| [s.from_lane, s.to_lane])
            .max()
            .unwrap_or(0);
        let lane_count = lanes
            .len()
            .max(node_lane + 1)
            .max(max_seg_lane + 1)
            .clamp(1, MAX_GRAPH_LANES);

        out.push(GitGraphCommitRow {
            sha: commit.sha,
            short_sha: commit.short_sha,
            parents: commit.parents,
            subject: commit.subject,
            author: commit.author,
            timestamp_ms: commit.timestamp_ms,
            refs: commit.refs,
            unpushed: commit.unpushed,
            slice: GraphRowSlice {
                node_lane,
                node_color_slot: node_color,
                lane_count,
                segments,
            },
        });
    }

    out
}

fn parse_decorate_refs(raw: &str) -> Vec<GitRefBadge> {
    let mut out = Vec::new();
    for token in raw.split(',').map(str::trim).filter(|t| !t.is_empty()) {
        if let Some(target) = token.strip_prefix("HEAD -> ") {
            let name = target
                .trim()
                .strip_prefix("refs/heads/")
                .unwrap_or(target.trim());
            out.push(GitRefBadge {
                label: format!("HEAD -> {name}"),
                kind: GitRefBadgeKind::Head,
            });
        } else if token == "HEAD" {
            out.push(GitRefBadge {
                label: "HEAD".to_string(),
                kind: GitRefBadgeKind::Head,
            });
        } else if let Some(tag) = token.strip_prefix("tag: ") {
            let name = tag.trim().strip_prefix("refs/tags/").unwrap_or(tag.trim());
            out.push(GitRefBadge {
                label: name.to_string(),
                kind: GitRefBadgeKind::Tag,
            });
        } else if let Some(remote) = token.strip_prefix("refs/remotes/") {
            if remote.ends_with("/HEAD") {
                continue;
            }
            out.push(GitRefBadge {
                label: remote.to_string(),
                kind: GitRefBadgeKind::RemoteBranch,
            });
        } else if let Some(local) = token.strip_prefix("refs/heads/") {
            out.push(GitRefBadge {
                label: local.to_string(),
                kind: GitRefBadgeKind::LocalBranch,
            });
        }
    }
    out
}

/// Reads the workspace's Git commit graph (up to `limit` commits) and computes per-row lane slices.
/// When `scope_only` is true and the workspace lives in a repository subdirectory, restricts history
/// to commits touching that subdirectory (`--simplify-merges -- <pathspec>`).
pub fn git_log_graph(
    workspace_dir: &Path,
    limit: usize,
    scope_only: bool,
) -> Result<Vec<GitGraphCommitRow>, GitOpError> {
    let scope = resolve_repo_and_scope(workspace_dir)?;
    if !has_head_commit(&scope.repo_root) {
        return Ok(Vec::new());
    }

    let mut unpushed_shas: HashSet<String> = HashSet::new();
    for rev_args in [
        &["rev-list", "--branches", "--not", "--remotes"][..],
        &["rev-list", "@{upstream}..HEAD"][..],
    ] {
        if let Ok(out) = run_git_raw(&scope.repo_root, rev_args)
            && out.status.success()
        {
            for line in String::from_utf8_lossy(&out.stdout).lines() {
                let sha = line.trim();
                if !sha.is_empty() {
                    unpushed_shas.insert(sha.to_string());
                }
            }
        }
    }

    let limit_arg = format!("-n{}", limit.clamp(1, 500));
    let mut args = vec![
        "--literal-pathspecs",
        "log",
        "--topo-order",
        "--all",
        limit_arg.as_str(),
        "--decorate=full",
        "--format=%H\x1f%h\x1f%P\x1f%an\x1f%ct\x1f%D\x1f%s\x1e",
    ];
    if scope_only && scope.prefix_with_slash.is_some() {
        args.push("--simplify-merges");
        args.push("--");
        args.push(scope.pathspec.as_str());
    }

    let output = run_git_checked(&scope.repo_root, &args)?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut raw_commits = Vec::new();

    for rec in stdout.split('\x1e') {
        let trimmed = rec.trim_matches(['\r', '\n']);
        if trimmed.is_empty() {
            continue;
        }
        let parts: Vec<&str> = trimmed.split('\x1f').collect();
        if parts.len() < 7 {
            continue;
        }
        let sha = parts[0].trim().to_string();
        let short_sha = parts[1].trim().to_string();
        let parents: Vec<String> = parts[2].split_whitespace().map(str::to_string).collect();
        let author = parts[3].trim().to_string();
        let timestamp_ms = parts[4].trim().parse::<i64>().unwrap_or(0) * 1000;
        let refs = parse_decorate_refs(parts[5]);
        let subject = parts[6].trim().to_string();
        let unpushed = unpushed_shas.contains(&sha);
        raw_commits.push(RawGitCommit {
            sha,
            short_sha,
            parents,
            subject,
            author,
            timestamp_ms,
            refs,
            unpushed,
        });
    }

    Ok(layout_commit_graph(raw_commits))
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
            .args(["-c", "core.autocrlf=false"])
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
        run_test_git(repo, &["config", "core.autocrlf", "false"]);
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
    fn parses_porcelain_branch_headers() {
        assert_eq!(
            parse_branch_header("## No commits yet on main", None),
            ParsedBranchHeader {
                branch: "main".into(),
                has_upstream: false,
                is_detached: false,
                is_unborn: true,
                ahead: 0,
                behind: 0,
            }
        );
        assert_eq!(
            parse_branch_header("## main", None),
            ParsedBranchHeader {
                branch: "main".into(),
                has_upstream: false,
                is_detached: false,
                is_unborn: false,
                ahead: 0,
                behind: 0,
            }
        );
        assert_eq!(
            parse_branch_header("## main...origin/main", None),
            ParsedBranchHeader {
                branch: "main".into(),
                has_upstream: true,
                is_detached: false,
                is_unborn: false,
                ahead: 0,
                behind: 0,
            }
        );
        assert_eq!(
            parse_branch_header("## feat/git...origin/feat/git [ahead 2]", None),
            ParsedBranchHeader {
                branch: "feat/git".into(),
                has_upstream: true,
                is_detached: false,
                is_unborn: false,
                ahead: 2,
                behind: 0,
            }
        );
        assert_eq!(
            parse_branch_header("## main...origin/main [behind 4]", None),
            ParsedBranchHeader {
                branch: "main".into(),
                has_upstream: true,
                is_detached: false,
                is_unborn: false,
                ahead: 0,
                behind: 4,
            }
        );
        assert_eq!(
            parse_branch_header("## main...origin/main [ahead 3, behind 5]", None),
            ParsedBranchHeader {
                branch: "main".into(),
                has_upstream: true,
                is_detached: false,
                is_unborn: false,
                ahead: 3,
                behind: 5,
            }
        );
        assert_eq!(
            parse_branch_header("## main...origin/main [gone]", None),
            ParsedBranchHeader {
                branch: "main".into(),
                has_upstream: false,
                is_detached: false,
                is_unborn: false,
                ahead: 0,
                behind: 0,
            }
        );
        assert_eq!(
            parse_branch_header("## HEAD (no branch)", Some("abc1234".into())),
            ParsedBranchHeader {
                branch: "abc1234".into(),
                has_upstream: false,
                is_detached: true,
                is_unborn: false,
                ahead: 0,
                behind: 0,
            }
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
            fs::read_to_string(ws_b.join("globals.json"))
                .unwrap()
                .replace("\r\n", "\n"),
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

    #[test]
    fn inspect_git_dir_distinguishes_non_git_code_root_and_subdir() {
        let dir = tempfile::tempdir().unwrap();
        let plain = dir.path().join("plain");
        fs::create_dir_all(&plain).unwrap();
        let plain_insp = inspect_git_dir(&plain);
        assert!(!plain_insp.is_git_repo);
        assert!(plain_insp.repo_root.is_none());

        // Initialize a repo with non-GetCat project files and an origin URL
        let repo = dir.path().join("service-repo");
        let init_insp =
            git_init_repo(&repo, "main", Some("git@github.com:acme/service.git")).unwrap();
        assert!(init_insp.is_git_repo);
        assert_eq!(init_insp.branch.as_deref(), Some("main"));
        assert_eq!(
            init_insp.remote_origin.as_deref(),
            Some("git@github.com:acme/service.git")
        );
        assert!(!init_insp.is_non_empty_code_root);

        fs::write(repo.join("Cargo.toml"), "[package]\nname = \"demo\"\n").unwrap();
        fs::create_dir_all(repo.join("src")).unwrap();
        let root_insp = inspect_git_dir(&repo);
        assert!(root_insp.is_git_repo);
        assert!(root_insp.is_non_empty_code_root);
        assert!(
            root_insp
                .detected_project_entries
                .contains(&"Cargo.toml".to_string())
        );
        assert!(
            root_insp
                .detected_project_entries
                .contains(&"src/".to_string())
        );
        assert!(root_insp.rel_scope.is_none());

        // Subdirectory (even before creation) resolves rel_scope and is NOT flagged as code root
        let sub_insp = inspect_git_dir(&repo.join(".getcat"));
        assert!(sub_insp.is_git_repo);
        assert_eq!(sub_insp.rel_scope.as_deref(), Some(".getcat"));
        assert!(!sub_insp.is_non_empty_code_root);
    }

    #[test]
    fn unborn_repo_handles_branches_graph_diff_and_discard_cleanly() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("fresh");
        git_init_repo(&repo, "develop", None).unwrap();

        let branches = git_list_branches(&repo).unwrap();
        assert_eq!(branches.len(), 1);
        assert_eq!(branches[0].name, "develop");
        assert!(branches[0].is_current);

        assert!(git_log_graph(&repo, 50, false).unwrap().is_empty());

        let req = SavedRequest::new(
            "Ping",
            RequestDraft {
                method: Method::Get,
                url: "https://example.test/ping".into(),
                ..Default::default()
            },
        );
        fs::create_dir_all(repo.join("requests")).unwrap();
        let rel = format!("requests/{}.json", req.id);
        fs::write(repo.join(&rel), crate::store::codec::encode(&req).unwrap()).unwrap();

        let diff = git_diff_entity(
            &repo,
            &rel,
            GitChangeKind::Untracked,
            &Collections::default(),
            std::slice::from_ref(&req),
            &VariableSets::default(),
        )
        .unwrap();
        assert!(!diff.semantic.is_empty());
        assert!(diff.inserted_lines > 0);
        assert_eq!(diff.deleted_lines, 0);

        git_discard_entry(&repo, &rel).unwrap();
        assert!(!repo.join(&rel).exists());
    }

    #[test]
    fn branches_semantic_diff_masking_and_commit_graph_work_end_to_end() {
        let dir = tempfile::tempdir().unwrap();
        let (_bare, repo) = init_repo_with_bare_remote(dir.path());
        let ws = repo.join(".getcat");
        fs::create_dir_all(ws.join("requests")).unwrap();
        fs::create_dir_all(ws.join("environments")).unwrap();

        let mut req = SavedRequest::new(
            "Refund Order",
            RequestDraft {
                method: Method::Post,
                url: "https://api.example.com/v1/refund".into(),
                ..Default::default()
            },
        );
        let req_rel = format!("requests/{}.json", req.id);
        fs::write(
            ws.join(&req_rel),
            crate::store::codec::encode(&req).unwrap(),
        )
        .unwrap();

        let mut env = Environment::new("Staging");
        env.variables
            .push(Variable::new("base_url", "https://v1.example.com"));
        let mut secret_var = Variable::new("api_key", "super-secret-value-1");
        secret_var.secret = true;
        env.variables.push(secret_var);
        let env_rel = format!("environments/{}.json", env.id);
        fs::write(
            ws.join(&env_rel),
            crate::store::codec::encode(&env).unwrap(),
        )
        .unwrap();

        git_commit_workspace(
            &ws,
            "Orders",
            &Collections::default(),
            std::slice::from_ref(&req),
            "feat(api): add refund and staging env",
        )
        .unwrap();

        // Create feature branch, modify request & secret variable
        git_create_branch(&ws, "feat/v2", None).unwrap();
        assert_eq!(current_git_branch(&ws).as_deref(), Some("feat/v2"));
        req.draft.url = "https://api.example.com/v2/refund".into();
        req.draft.headers.push(KeyValue {
            key: "Idempotency-Key".into(),
            value: "{{$uuid}}".into(),
            enabled: true,
            description: String::new(),
        });
        fs::write(
            ws.join(&req_rel),
            crate::store::codec::encode(&req).unwrap(),
        )
        .unwrap();

        env.variables[0].value = "https://v2.example.com".into();
        env.variables[1].value = "super-secret-value-2".into();
        fs::write(
            ws.join(&env_rel),
            crate::store::codec::encode(&env).unwrap(),
        )
        .unwrap();

        let req_diff = git_diff_entity(
            &ws,
            &req_rel,
            GitChangeKind::Modified,
            &Collections::default(),
            std::slice::from_ref(&req),
            &VariableSets::default(),
        )
        .unwrap();
        assert!(req_diff.semantic.iter().any(|s| s.field == "URL"));
        assert!(
            req_diff
                .semantic
                .iter()
                .any(|s| s.field == "Header · Idempotency-Key")
        );

        let env_diff = git_diff_entity(
            &ws,
            &env_rel,
            GitChangeKind::Modified,
            &Collections::default(),
            std::slice::from_ref(&req),
            &VariableSets {
                environments: vec![env.clone()],
                ..Default::default()
            },
        )
        .unwrap();
        assert!(
            env_diff
                .semantic
                .iter()
                .any(|s| s.field == "Variable · base_url")
        );
        // Secret values must never appear in semantic diff output
        assert!(env_diff.semantic.iter().all(|s| {
            !s.old_value
                .as_deref()
                .is_some_and(|v| v.contains("super-secret"))
                && !s
                    .new_value
                    .as_deref()
                    .is_some_and(|v| v.contains("super-secret"))
        }));

        let status = git_status_detailed(
            &ws,
            &Collections::default(),
            std::slice::from_ref(&req),
            &VariableSets {
                environments: vec![env.clone()],
                ..Default::default()
            },
        )
        .unwrap();
        let suggested = suggest_commit_message(&status.entries);
        assert!(suggested.contains("POST Refund Order"));

        let sha = git_commit_workspace(
            &ws,
            "Orders",
            &Collections::default(),
            std::slice::from_ref(&req),
            &suggested,
        )
        .unwrap();
        let detail = git_commit_detail(
            &ws,
            &sha,
            &Collections::default(),
            std::slice::from_ref(&req),
            &VariableSets {
                environments: vec![env],
                ..Default::default()
            },
        )
        .unwrap();
        assert!(detail.entries.iter().any(|e| e.rel_path == req_rel));

        // Commit graph should include the unpushed commit and valid lane continuity
        let graph = git_log_graph(&ws, 50, true).unwrap();
        assert!(graph.len() >= 2);
        assert!(graph[0].unpushed);
        assert!(
            graph[0]
                .refs
                .iter()
                .any(|r| r.kind == GitRefBadgeKind::Head)
        );

        // Checkout back to main cleanly
        git_checkout_branch(&ws, "main").unwrap();
        assert_eq!(current_git_branch(&ws).as_deref(), Some("main"));
    }

    #[test]
    fn layout_commit_graph_handles_fork_and_merge_continuity() {
        // DAG: m1 (merge of f1 and b1) -> f1 -> root, b1 -> root
        let raw = vec![
            RawGitCommit {
                sha: "m1".into(),
                short_sha: "m1".into(),
                parents: vec!["b1".into(), "f1".into()],
                subject: "merge feat".into(),
                author: "Alice".into(),
                timestamp_ms: 4000,
                refs: vec![],
                unpushed: true,
            },
            RawGitCommit {
                sha: "f1".into(),
                short_sha: "f1".into(),
                parents: vec!["root".into()],
                subject: "feat commit".into(),
                author: "Alice".into(),
                timestamp_ms: 3000,
                refs: vec![],
                unpushed: false,
            },
            RawGitCommit {
                sha: "b1".into(),
                short_sha: "b1".into(),
                parents: vec!["root".into()],
                subject: "main commit".into(),
                author: "Bob".into(),
                timestamp_ms: 2000,
                refs: vec![],
                unpushed: false,
            },
            RawGitCommit {
                sha: "root".into(),
                short_sha: "root".into(),
                parents: vec![],
                subject: "init".into(),
                author: "Bob".into(),
                timestamp_ms: 1000,
                refs: vec![],
                unpushed: false,
            },
        ];
        let rows = layout_commit_graph(raw);
        assert_eq!(rows.len(), 4);
        assert_eq!(rows[0].slice.node_lane, 0);
        // Merge opens lane 1 for second parent f1
        assert!(
            rows[0]
                .slice
                .segments
                .iter()
                .any(|s| s.to_lane == 1 && s.to_y == SegmentY::Bottom)
        );
        assert_eq!(rows[1].slice.node_lane, 1);
        // Lane 0 passes straight through row 1 while waiting for b1
        assert!(rows[1].slice.segments.iter().any(|s| s.from_lane == 0
            && s.from_y == SegmentY::Top
            && s.to_lane == 0
            && s.to_y == SegmentY::Bottom));
        // Verify bottom lanes of row i match top lanes of row i+1
        for i in 0..rows.len() - 1 {
            let mut bottoms: Vec<usize> = rows[i]
                .slice
                .segments
                .iter()
                .filter(|s| s.to_y == SegmentY::Bottom)
                .map(|s| s.to_lane)
                .collect();
            bottoms.sort();
            bottoms.dedup();
            let mut tops: Vec<usize> = rows[i + 1]
                .slice
                .segments
                .iter()
                .filter(|s| s.from_y == SegmentY::Top)
                .map(|s| s.from_lane)
                .collect();
            tops.sort();
            tops.dedup();
            assert_eq!(
                bottoms,
                tops,
                "lane continuity broken between row {i} and {}",
                i + 1
            );
        }
    }

    #[test]
    fn resolve_conflict_ours_and_rebase_continue_succeed() {
        let dir = tempfile::tempdir().unwrap();
        let (bare, repo_a) = init_repo_with_bare_remote(dir.path());
        let ws_a = repo_a.join(".getcat");
        fs::create_dir_all(&ws_a).unwrap();
        fs::write(ws_a.join("globals.json"), r#"{"version":1,"data":[]}"#).unwrap();
        run_test_git(&repo_a, &["add", ".getcat"]);
        run_test_git(&repo_a, &["commit", "-m", "init globals"]);
        run_test_git(&repo_a, &["push"]);

        // Second clone updates globals.json and pushes
        let repo_b = dir.path().join("clone-b");
        run_test_git(
            dir.path(),
            &["clone", bare.to_str().unwrap(), repo_b.to_str().unwrap()],
        );
        configure_local_identity(&repo_b);
        fs::write(
            repo_b.join(".getcat/globals.json"),
            "{\"version\":1,\n\"note\":\"remote\"\n}\n",
        )
        .unwrap();
        run_test_git(&repo_b, &["add", ".getcat"]);
        run_test_git(&repo_b, &["commit", "-m", "remote edit"]);
        run_test_git(&repo_b, &["push"]);

        // First clone makes conflicting local commit and pulls with rebase
        fs::write(
            ws_a.join("globals.json"),
            "{\"version\":1,\n\"note\":\"local\"\n}\n",
        )
        .unwrap();
        run_test_git(&repo_a, &["add", ".getcat"]);
        run_test_git(&repo_a, &["commit", "-m", "local edit"]);

        let pull_err = git_pull_rebase(&ws_a).unwrap_err();
        assert!(matches!(pull_err, GitOpError::MergeConflict(_)));
        assert!(is_rebase_in_progress(&ws_a));
        assert_eq!(git_in_progress_op(&ws_a).unwrap(), GitInProgressOp::Rebase);

        // Ours = Keep Local (must keep "local" during rebase, NOT "remote"!)
        git_resolve_conflict(&ws_a, "globals.json", ConflictSide::Ours).unwrap();
        git_rebase_continue(&ws_a).unwrap();
        assert!(!is_rebase_in_progress(&ws_a));
        assert_eq!(git_in_progress_op(&ws_a).unwrap(), GitInProgressOp::None);
        assert!(
            fs::read_to_string(ws_a.join("globals.json"))
                .unwrap()
                .contains("local")
        );
    }

    #[test]
    fn resolve_conflict_theirs_during_rebase_takes_remote() {
        let dir = tempfile::tempdir().unwrap();
        let (bare, repo_a) = init_repo_with_bare_remote(dir.path());
        let ws_a = repo_a.join(".getcat");
        fs::create_dir_all(&ws_a).unwrap();
        fs::write(ws_a.join("globals.json"), "{\"v\":0}\n").unwrap();
        run_test_git(&repo_a, &["add", ".getcat"]);
        run_test_git(&repo_a, &["commit", "-m", "base"]);
        run_test_git(&repo_a, &["push"]);

        let repo_b = dir.path().join("clone-b");
        run_test_git(
            dir.path(),
            &["clone", bare.to_str().unwrap(), repo_b.to_str().unwrap()],
        );
        configure_local_identity(&repo_b);
        fs::write(
            repo_b.join(".getcat/globals.json"),
            "{\"note\":\"remote\"}\n",
        )
        .unwrap();
        run_test_git(&repo_b, &["add", ".getcat"]);
        run_test_git(&repo_b, &["commit", "-m", "remote edit"]);
        run_test_git(&repo_b, &["push"]);

        fs::write(ws_a.join("globals.json"), "{\"note\":\"local\"}\n").unwrap();
        run_test_git(&repo_a, &["add", ".getcat"]);
        run_test_git(&repo_a, &["commit", "-m", "local edit"]);

        assert!(matches!(
            git_pull_rebase(&ws_a),
            Err(GitOpError::MergeConflict(_))
        ));
        git_resolve_conflict(&ws_a, "globals.json", ConflictSide::Theirs).unwrap();
        git_continue_in_progress(&ws_a).unwrap();
        assert_eq!(git_in_progress_op(&ws_a).unwrap(), GitInProgressOp::None);
        assert!(
            fs::read_to_string(ws_a.join("globals.json"))
                .unwrap()
                .contains("remote")
        );
    }

    #[test]
    fn resolve_modify_delete_conflicts_during_rebase_both_sides() {
        // Case 1: Remote deleted globals.json, local modified it.
        // Ours (Keep Local) keeps modified file; Theirs (Take Remote) deletes it.
        for keep_local in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let (bare, repo_a) = init_repo_with_bare_remote(dir.path());
            let ws_a = repo_a.join(".getcat");
            fs::create_dir_all(&ws_a).unwrap();
            fs::write(ws_a.join("globals.json"), "{\"v\":1}\n").unwrap();
            run_test_git(&repo_a, &["add", ".getcat"]);
            run_test_git(&repo_a, &["commit", "-m", "base"]);
            run_test_git(&repo_a, &["push"]);

            let repo_b = dir.path().join("clone-b");
            run_test_git(
                dir.path(),
                &["clone", bare.to_str().unwrap(), repo_b.to_str().unwrap()],
            );
            configure_local_identity(&repo_b);
            fs::remove_file(repo_b.join(".getcat/globals.json")).unwrap();
            run_test_git(&repo_b, &["add", "-A", ".getcat"]);
            run_test_git(&repo_b, &["commit", "-m", "remote delete"]);
            run_test_git(&repo_b, &["push"]);

            fs::write(ws_a.join("globals.json"), "{\"v\":2,\"local\":true}\n").unwrap();
            run_test_git(&repo_a, &["add", ".getcat"]);
            run_test_git(&repo_a, &["commit", "-m", "local modify"]);

            let err = git_pull_rebase(&ws_a).unwrap_err();
            match err {
                GitOpError::MergeConflict(files) => {
                    assert!(
                        files.iter().any(|f| f == ".getcat/globals.json"),
                        "expected exact file path, got {files:?}"
                    );
                }
                other => panic!("expected MergeConflict, got {other:?}"),
            }

            let side = if keep_local {
                ConflictSide::Ours
            } else {
                ConflictSide::Theirs
            };
            git_resolve_conflict(&ws_a, "globals.json", side).unwrap();
            git_continue_in_progress(&ws_a).unwrap();
            if keep_local {
                assert!(
                    fs::read_to_string(ws_a.join("globals.json"))
                        .unwrap()
                        .contains("local")
                );
            } else {
                assert!(!ws_a.join("globals.json").exists());
            }
        }
    }

    #[test]
    fn resolve_merge_cherry_pick_revert_and_stash_pop_conflicts() {
        let dir = tempfile::tempdir().unwrap();
        let (_bare, repo) = init_repo_with_bare_remote(dir.path());
        let ws = repo.join(".getcat");
        fs::create_dir_all(&ws).unwrap();
        fs::write(ws.join("globals.json"), "base\n").unwrap();
        run_test_git(&repo, &["add", ".getcat"]);
        run_test_git(&repo, &["commit", "-m", "base"]);

        // Create branch with conflicting change
        run_test_git(&repo, &["checkout", "-b", "other"]);
        fs::write(ws.join("globals.json"), "other-branch\n").unwrap();
        run_test_git(&repo, &["add", ".getcat"]);
        run_test_git(&repo, &["commit", "-m", "other edit"]);
        let other_sha = run_test_git(&repo, &["rev-parse", "HEAD"]);

        run_test_git(&repo, &["checkout", "main"]);
        fs::write(ws.join("globals.json"), "main-branch\n").unwrap();
        run_test_git(&repo, &["add", ".getcat"]);
        run_test_git(&repo, &["commit", "-m", "main edit"]);

        // 1. Merge conflict: Ours keeps main-branch, continue completes merge
        let merge_out = run_git_raw(&repo, &["merge", "other"]).unwrap();
        assert!(!merge_out.status.success());
        assert_eq!(git_in_progress_op(&ws).unwrap(), GitInProgressOp::Merge);
        assert!(!is_rebase_in_progress(&ws));
        git_resolve_conflict(&ws, "globals.json", ConflictSide::Ours).unwrap();
        git_continue_in_progress(&ws).unwrap();
        assert_eq!(git_in_progress_op(&ws).unwrap(), GitInProgressOp::None);
        assert_eq!(
            fs::read_to_string(ws.join("globals.json"))
                .unwrap()
                .replace("\r\n", "\n"),
            "main-branch\n"
        );

        // 2. Cherry-pick conflict: detect & abort
        run_test_git(&repo, &["reset", "--hard", "HEAD~1"]);
        let cp_out = run_git_raw(&repo, &["cherry-pick", &other_sha]).unwrap();
        assert!(!cp_out.status.success());
        assert_eq!(
            git_in_progress_op(&ws).unwrap(),
            GitInProgressOp::CherryPick
        );
        git_abort_in_progress(&ws).unwrap();
        assert_eq!(git_in_progress_op(&ws).unwrap(), GitInProgressOp::None);

        // 3. Revert conflict: detect & abort
        fs::write(ws.join("globals.json"), "line-1\n").unwrap();
        run_test_git(&repo, &["add", ".getcat"]);
        run_test_git(&repo, &["commit", "-m", "c1"]);
        let c1 = run_test_git(&repo, &["rev-parse", "HEAD"]);
        fs::write(ws.join("globals.json"), "line-2\n").unwrap();
        run_test_git(&repo, &["add", ".getcat"]);
        run_test_git(&repo, &["commit", "-m", "c2"]);
        let rev_out = run_git_raw(&repo, &["revert", "--no-edit", &c1]).unwrap();
        assert!(!rev_out.status.success());
        assert_eq!(git_in_progress_op(&ws).unwrap(), GitInProgressOp::Revert);
        git_abort_in_progress(&ws).unwrap();
        assert_eq!(git_in_progress_op(&ws).unwrap(), GitInProgressOp::None);

        // 4. Stash-pop conflict (in_progress_op == None, unmerged files exist): abort cleans up!
        fs::write(ws.join("globals.json"), "stashed-edit\n").unwrap();
        run_test_git(&repo, &["stash", "push"]);
        fs::write(ws.join("globals.json"), "committed-conflict\n").unwrap();
        run_test_git(&repo, &["add", ".getcat"]);
        run_test_git(&repo, &["commit", "-m", "conflict before pop"]);
        let pop_out = run_git_raw(&repo, &["stash", "pop"]).unwrap();
        assert!(!pop_out.status.success());
        assert_eq!(git_in_progress_op(&ws).unwrap(), GitInProgressOp::None);
        assert!(!list_unmerged_files(&repo).is_empty());
        git_abort_in_progress(&ws).unwrap();
        assert!(list_unmerged_files(&repo).is_empty());
    }

    #[test]
    fn git_push_handles_new_branch_feat_dev2_mismatched_and_gone_upstreams() {
        let dir = tempfile::tempdir().unwrap();
        let (bare, repo) = init_repo_with_bare_remote(dir.path());
        let ws = repo.join(".getcat");
        fs::create_dir_all(&ws).unwrap();

        // Scenario A: User creates `feat/dev2` (no upstream), commits, and pushes
        git_create_branch(&ws, "feat/dev2", None).unwrap();
        fs::write(ws.join("globals.json"), "{\"branch\":\"feat/dev2\"}\n").unwrap();
        git_commit_workspace(
            &ws,
            "Demo",
            &Collections::default(),
            &[],
            "feat(api): work on feat/dev2",
        )
        .unwrap();

        let status_before =
            git_status_detailed(&ws, &Collections::default(), &[], &VariableSets::default())
                .unwrap();
        assert_eq!(status_before.branch, "feat/dev2");
        assert!(status_before.has_remote);
        assert!(!status_before.has_upstream);
        assert_eq!(status_before.ahead, 1);

        git_push(&ws).unwrap();

        let status_after =
            git_status_detailed(&ws, &Collections::default(), &[], &VariableSets::default())
                .unwrap();
        assert!(status_after.has_upstream);
        assert_eq!(status_after.ahead, 0);

        // Scenario B: Upstream is deleted remotely -> `[gone]` -> git_push re-publishes cleanly
        run_test_git(&bare, &["branch", "-D", "feat/dev2"]);
        assert!(git_fetch(&ws).unwrap());
        let status_gone =
            git_status_detailed(&ws, &Collections::default(), &[], &VariableSets::default())
                .unwrap();
        assert!(!status_gone.has_upstream);
        git_push(&ws).unwrap();
        let status_republished =
            git_status_detailed(&ws, &Collections::default(), &[], &VariableSets::default())
                .unwrap();
        assert!(status_republished.has_upstream);

        // Scenario C: Branch created from `origin/main` must use --no-track and push cleanly
        git_create_branch(&ws, "feat/from-origin", Some("origin/main")).unwrap();
        assert!(git_config_get(&repo, "branch.feat/from-origin.merge").is_none());
        fs::create_dir_all(&ws).unwrap();
        fs::write(ws.join("globals.json"), "{\"v\":\"from-origin\"}\n").unwrap();
        git_commit_workspace(&ws, "Demo", &Collections::default(), &[], "from origin").unwrap();
        git_push(&ws).unwrap();
        assert_eq!(
            git_config_get(&repo, "branch.feat/from-origin.merge").as_deref(),
            Some("refs/heads/feat/from-origin")
        );

        // Scenario D: Branch with mismatched upstream (`origin/main`) still pushes to its own remote branch
        git_create_branch(&ws, "feat/mismatch", None).unwrap();
        run_test_git(&repo, &["branch", "--set-upstream-to", "origin/main"]);
        fs::write(ws.join("globals.json"), "{\"v\":\"mismatch\"}\n").unwrap();
        git_commit_workspace(&ws, "Demo", &Collections::default(), &[], "mismatch").unwrap();
        git_push(&ws).unwrap();
        assert_eq!(
            git_config_get(&repo, "branch.feat/mismatch.merge").as_deref(),
            Some("refs/heads/feat/mismatch")
        );
    }

    #[test]
    fn git_push_guards_unborn_detached_no_remote_custom_remote_and_non_ff() {
        let dir = tempfile::tempdir().unwrap();

        // 1. Unborn repo -> NoCommitsYet
        let fresh = dir.path().join("fresh");
        git_init_repo(&fresh, "main", None).unwrap();
        configure_local_identity(&fresh);
        assert!(matches!(git_push(&fresh), Err(GitOpError::NoCommitsYet)));

        // 2. Repo with commit but no remote -> NoRemoteConfigured
        fs::write(fresh.join("globals.json"), "{}\n").unwrap();
        git_commit_workspace(&fresh, "Fresh", &Collections::default(), &[], "init").unwrap();
        assert!(matches!(
            git_push(&fresh),
            Err(GitOpError::NoRemoteConfigured)
        ));

        // 3. Single non-origin remote (`upstream`) -> pushes to `upstream`
        let bare_up = dir.path().join("upstream.git");
        fs::create_dir_all(&bare_up).unwrap();
        run_test_git(&bare_up, &["init", "--bare", "-b", "main"]);
        run_test_git(
            &fresh,
            &["remote", "add", "upstream", bare_up.to_str().unwrap()],
        );
        git_push(&fresh).unwrap();
        assert_eq!(
            git_config_get(&fresh, "branch.main.remote").as_deref(),
            Some("upstream")
        );

        // 4. Detached HEAD -> DetachedHead
        let sha = run_test_git(&fresh, &["rev-parse", "HEAD"]);
        run_test_git(&fresh, &["checkout", "--detach", &sha]);
        assert!(matches!(git_push(&fresh), Err(GitOpError::DetachedHead)));
        run_test_git(&fresh, &["checkout", "main"]);

        // 5. Non-fast-forward rejection -> NonFastForward
        let clone = dir.path().join("clone");
        run_test_git(
            dir.path(),
            &["clone", bare_up.to_str().unwrap(), clone.to_str().unwrap()],
        );
        configure_local_identity(&clone);
        fs::write(clone.join("globals.json"), "{\"from\":\"clone\"}\n").unwrap();
        git_commit_workspace(&clone, "Clone", &Collections::default(), &[], "clone edit").unwrap();
        git_push(&clone).unwrap();

        fs::write(fresh.join("globals.json"), "{\"from\":\"fresh\"}\n").unwrap();
        git_commit_workspace(&fresh, "Fresh", &Collections::default(), &[], "fresh edit").unwrap();
        assert!(matches!(git_push(&fresh), Err(GitOpError::NonFastForward)));
    }

    #[test]
    fn git_commit_workspace_preserves_prestaged_outside_files_and_guards_conflicts_and_identity() {
        let dir = tempfile::tempdir().unwrap();

        // Part A: Unborn HEAD with pre-staged file outside `.getcat`
        let unborn = dir.path().join("unborn-scoped");
        fs::create_dir_all(unborn.join("src")).unwrap();
        fs::create_dir_all(unborn.join(".getcat")).unwrap();
        run_test_git(&unborn, &["init", "-b", "main"]);
        configure_local_identity(&unborn);
        fs::write(unborn.join("src/wip.rs"), "fn wip() {}\n").unwrap();
        run_test_git(&unborn, &["add", "src/wip.rs"]);
        fs::write(unborn.join(".getcat/globals.json"), "{\"v\":1}\n").unwrap();

        git_commit_workspace(
            &unborn.join(".getcat"),
            "Scoped",
            &Collections::default(),
            &[],
            "initial api commit",
        )
        .unwrap();

        let committed = run_test_git(&unborn, &["show", "--pretty=", "--name-only", "HEAD"]);
        assert!(committed.contains(".getcat/globals.json"));
        assert!(!committed.contains("src/wip.rs"));
        let still_staged = run_test_git(&unborn, &["diff", "--cached", "--name-only"]);
        assert_eq!(still_staged.trim(), "src/wip.rs");

        // Part B: Normal commit with pre-staged outside file + missing identity detection
        fs::write(unborn.join(".getcat/globals.json"), "{\"v\":2}\n").unwrap();
        git_commit_workspace(
            &unborn.join(".getcat"),
            "Scoped",
            &Collections::default(),
            &[],
            "second api commit",
        )
        .unwrap();
        let committed2 = run_test_git(&unborn, &["show", "--pretty=", "--name-only", "HEAD"]);
        assert!(committed2.contains(".getcat/globals.json"));
        assert!(!committed2.contains("src/wip.rs"));
        assert_eq!(
            run_test_git(&unborn, &["diff", "--cached", "--name-only"]).trim(),
            "src/wip.rs"
        );

        // Missing identity -> MissingIdentity
        run_test_git(&unborn, &["config", "user.name", ""]);
        run_test_git(&unborn, &["config", "user.email", ""]);
        fs::write(unborn.join(".getcat/globals.json"), "{\"v\":3}\n").unwrap();
        assert!(matches!(
            git_commit_workspace(
                &unborn.join(".getcat"),
                "Scoped",
                &Collections::default(),
                &[],
                "should fail identity",
            ),
            Err(GitOpError::MissingIdentity)
        ));

        // Part C: Unresolved conflict must block commit BEFORE touching CATALOG.md or git add
        let (bare, repo_a) = init_repo_with_bare_remote(&dir.path().join("conflict-case"));
        let ws_a = repo_a.join(".getcat");
        fs::create_dir_all(&ws_a).unwrap();
        fs::write(ws_a.join("globals.json"), "base\n").unwrap();
        run_test_git(&repo_a, &["add", ".getcat"]);
        run_test_git(&repo_a, &["commit", "-m", "base"]);
        run_test_git(&repo_a, &["push"]);

        let repo_b = dir.path().join("conflict-case/clone-b");
        run_test_git(
            &dir.path().join("conflict-case"),
            &["clone", bare.to_str().unwrap(), repo_b.to_str().unwrap()],
        );
        configure_local_identity(&repo_b);
        fs::write(repo_b.join(".getcat/globals.json"), "remote\n").unwrap();
        run_test_git(&repo_b, &["add", ".getcat"]);
        run_test_git(&repo_b, &["commit", "-m", "remote"]);
        run_test_git(&repo_b, &["push"]);

        fs::write(ws_a.join("globals.json"), "local\n").unwrap();
        run_test_git(&repo_a, &["add", ".getcat"]);
        run_test_git(&repo_a, &["commit", "-m", "local"]);
        assert!(matches!(
            git_pull_rebase(&ws_a),
            Err(GitOpError::MergeConflict(_))
        ));

        assert!(matches!(
            git_commit_workspace(
                &ws_a,
                "Team",
                &Collections::default(),
                &[],
                "must not commit conflict markers",
            ),
            Err(GitOpError::MergeConflict(_))
        ));
        // Unmerged state must remain intact
        assert!(!list_unmerged_files(&repo_a).is_empty());
        assert!(!ws_a.join("CATALOG.md").exists());

        // Even after resolving conflicts, commit must still be rejected while rebase is paused
        git_resolve_conflict(&ws_a, "globals.json", ConflictSide::Ours).unwrap();
        assert!(matches!(
            git_commit_workspace(
                &ws_a,
                "Team",
                &Collections::default(),
                &[],
                "still rebasing",
            ),
            Err(GitOpError::InProgressOperation(_))
        ));
    }

    #[test]
    fn git_pull_rebase_handles_unborn_head_no_upstream_detached_and_no_remote() {
        let dir = tempfile::tempdir().unwrap();
        let (bare, repo) = init_repo_with_bare_remote(dir.path());
        let ws = repo.join(".getcat");
        fs::create_dir_all(&ws).unwrap();
        fs::write(ws.join("globals.json"), "{\"ok\":true}\n").unwrap();
        git_commit_workspace(&ws, "Demo", &Collections::default(), &[], "seed").unwrap();
        git_push(&ws).unwrap();

        // 1. Fresh unborn repo pointed at existing bare remote -> pulls and sets upstream
        let unborn = dir.path().join("unborn-pull");
        git_init_repo(&unborn, "main", Some(bare.to_str().unwrap())).unwrap();
        configure_local_identity(&unborn);
        git_pull_rebase(&unborn).unwrap();
        assert_eq!(
            fs::read_to_string(unborn.join(".getcat/globals.json"))
                .unwrap()
                .replace("\r\n", "\n"),
            "{\"ok\":true}\n"
        );
        assert_eq!(
            git_config_get(&unborn, "branch.main.merge").as_deref(),
            Some("refs/heads/main")
        );

        // 2. Local-only branch with no remote counterpart -> NoUpstreamBranch
        git_create_branch(&ws, "feat/local-only", None).unwrap();
        assert!(matches!(
            git_pull_rebase(&ws),
            Err(GitOpError::NoUpstreamBranch(ref b)) if b == "feat/local-only"
        ));

        // 3. Detached HEAD -> DetachedHead
        let sha = run_test_git(&repo, &["rev-parse", "HEAD"]);
        run_test_git(&repo, &["checkout", "--detach", &sha]);
        assert!(matches!(
            git_pull_rebase(&ws),
            Err(GitOpError::DetachedHead)
        ));

        // 4. No remote -> NoRemoteConfigured
        let local_only = dir.path().join("local-only");
        git_init_repo(&local_only, "main", None).unwrap();
        assert!(matches!(
            git_pull_rebase(&local_only),
            Err(GitOpError::NoRemoteConfigured)
        ));
    }

    #[test]
    fn git_checkout_handles_nonexistent_without_stash_remote_tracking_and_dir_collision() {
        let dir = tempfile::tempdir().unwrap();
        let (bare, repo_a) = init_repo_with_bare_remote(dir.path());
        let ws_a = repo_a.join(".getcat");
        fs::create_dir_all(ws_a.join("requests")).unwrap();

        // Create remote branch `feat/remote-only` and branch `requests` (collides with subdir name)
        git_create_branch(&ws_a, "feat/remote-only", None).unwrap();
        fs::write(ws_a.join("globals.json"), "{\"r\":1}\n").unwrap();
        git_commit_workspace(&ws_a, "Demo", &Collections::default(), &[], "remote feat").unwrap();
        git_push(&ws_a).unwrap();

        git_create_branch(&ws_a, "requests", Some("main")).unwrap();
        git_push(&ws_a).unwrap();

        // Clone B only has `main` locally
        let repo_b = dir.path().join("clone-b");
        run_test_git(
            dir.path(),
            &["clone", bare.to_str().unwrap(), repo_b.to_str().unwrap()],
        );
        configure_local_identity(&repo_b);
        let ws_b = repo_b.join(".getcat");
        fs::create_dir_all(ws_b.join("requests")).unwrap();
        fs::create_dir_all(repo_b.join("requests")).unwrap();
        fs::write(repo_b.join("dirty.txt"), "unsaved\n").unwrap();

        // Nonexistent branch must fail immediately WITHOUT touching git stash!
        assert!(git_checkout_branch(&ws_b, "does-not-exist").is_err());
        assert!(run_test_git(&repo_b, &["stash", "list"]).is_empty());
        assert_eq!(
            fs::read_to_string(repo_b.join("dirty.txt")).unwrap(),
            "unsaved\n"
        );

        // Checking out `origin/feat/remote-only` creates local tracking branch (NOT detached HEAD!)
        let checked = git_checkout_branch(&ws_b, "origin/feat/remote-only").unwrap();
        assert_eq!(checked, "feat/remote-only");
        assert_eq!(
            current_symbolic_branch(&repo_b).as_deref(),
            Some("feat/remote-only")
        );
        assert_eq!(
            git_config_get(&repo_b, "branch.feat/remote-only.merge").as_deref(),
            Some("refs/heads/feat/remote-only")
        );

        // Checking out short remote-only branch name colliding with directory `requests` succeeds!
        let checked_dir = git_checkout_branch(&ws_b, "requests").unwrap();
        assert_eq!(checked_dir, "requests");
        assert_eq!(
            current_symbolic_branch(&repo_b).as_deref(),
            Some("requests")
        );
    }

    #[test]
    fn git_discard_restores_staged_rename_and_handles_glob_metachars() {
        let dir = tempfile::tempdir().unwrap();
        let (_bare, repo) = init_repo_with_bare_remote(dir.path());
        let ws = repo.join(".getcat");
        fs::create_dir_all(&ws).unwrap();
        fs::write(ws.join("old.json"), "original\n").unwrap();
        fs::write(ws.join("api[v1].json"), "bracket-orig\n").unwrap();
        fs::write(ws.join("api1.json"), "sibling-orig\n").unwrap();
        run_test_git(&repo, &["add", ".getcat"]);
        run_test_git(&repo, &["commit", "-m", "seed"]);

        // 1. Staged rename old.json -> new.json; discarding new.json must restore old.json too!
        run_test_git(&repo, &["mv", ".getcat/old.json", ".getcat/new.json"]);
        git_discard_entry(&ws, "new.json").unwrap();
        assert!(!ws.join("new.json").exists());
        assert_eq!(
            fs::read_to_string(ws.join("old.json"))
                .unwrap()
                .replace("\r\n", "\n"),
            "original\n"
        );

        // 2. Glob metacharacters in filename must not touch sibling files!
        fs::write(ws.join("api[v1].json"), "bracket-edited\n").unwrap();
        fs::write(ws.join("api1.json"), "sibling-edited\n").unwrap();
        git_discard_entry(&ws, "api[v1].json").unwrap();
        assert_eq!(
            fs::read_to_string(ws.join("api[v1].json"))
                .unwrap()
                .replace("\r\n", "\n"),
            "bracket-orig\n"
        );
        assert_eq!(
            fs::read_to_string(ws.join("api1.json")).unwrap(),
            "sibling-edited\n"
        );

        // 3. Broken symlink in workspace is cleanly removed via symlink_metadata
        #[cfg(unix)]
        {
            let broken = ws.join("dangling.json");
            std::os::unix::fs::symlink(ws.join("nonexistent-target.json"), &broken).unwrap();
            assert!(broken.symlink_metadata().is_ok());
            git_discard_entry(&ws, "dangling.json").unwrap();
            assert!(broken.symlink_metadata().is_err());
        }
    }

    #[test]
    fn fetch_status_branches_graph_and_validation_edge_cases() {
        let dir = tempfile::tempdir().unwrap();

        // 1. git_fetch returns Ok(false) with no remotes, and fetches ALL remotes with 2 non-origin remotes
        let repo_local = dir.path().join("multi-remote");
        git_init_repo(&repo_local, "main", None).unwrap();
        configure_local_identity(&repo_local);
        assert!(!git_fetch(&repo_local).unwrap());

        let bare1 = dir.path().join("r1.git");
        let bare2 = dir.path().join("r2.git");
        fs::create_dir_all(&bare1).unwrap();
        fs::create_dir_all(&bare2).unwrap();
        run_test_git(&bare1, &["init", "--bare", "-b", "main"]);
        run_test_git(&bare2, &["init", "--bare", "-b", "main"]);

        // Seed bare1 and bare2 with different branches
        let seed = dir.path().join("seed");
        git_init_repo(&seed, "main", None).unwrap();
        configure_local_identity(&seed);
        fs::write(seed.join("a.txt"), "1\n").unwrap();
        run_test_git(&seed, &["add", "."]);
        run_test_git(&seed, &["commit", "-m", "c1"]);
        run_test_git(
            &seed,
            &["push", bare1.to_str().unwrap(), "main:refs/heads/from-r1"],
        );
        run_test_git(
            &seed,
            &["push", bare2.to_str().unwrap(), "main:refs/heads/from-r2"],
        );

        run_test_git(
            &repo_local,
            &["remote", "add", "r1", bare1.to_str().unwrap()],
        );
        run_test_git(
            &repo_local,
            &["remote", "add", "r2", bare2.to_str().unwrap()],
        );
        assert!(git_fetch(&repo_local).unwrap());
        assert!(ref_exists(&repo_local, "refs/remotes/r1/from-r1"));
        assert!(ref_exists(&repo_local, "refs/remotes/r2/from-r2"));

        // 2. git_list_branches includes remote-only branches and never fabricates detached SHA
        let branches = git_list_branches(&repo_local).unwrap();
        assert!(
            branches
                .iter()
                .any(|b| b.name == "r1/from-r1" && b.is_remote)
        );
        assert!(
            branches
                .iter()
                .any(|b| b.name == "r2/from-r2" && b.is_remote)
        );

        let (_bare, repo) = init_repo_with_bare_remote(&dir.path().join("graph-case"));
        let ws = repo.join(".getcat");
        fs::create_dir_all(&ws).unwrap();

        // Create unpushed commit on `feat/unpushed`, then switch back to `main`
        git_create_branch(&ws, "feat/unpushed", None).unwrap();
        // `>` is reserved on Windows NTFS; keep ` -> ` rename-separator coverage on Unix while
        // still testing leading-space + multi-space `-z` path parsing on Windows.
        #[cfg(not(windows))]
        let tricky_name = " lead -> arrow.json";
        #[cfg(windows)]
        let tricky_name = " lead -- space.json";
        fs::write(ws.join(tricky_name), "{}\n").unwrap();
        let unpushed_sha =
            git_commit_workspace(&ws, "Demo", &Collections::default(), &[], "unpushed commit")
                .unwrap();

        // Verify git_commit_detail preserves leading spaces (and ` -> ` on Unix) via -z
        let detail = git_commit_detail(
            &ws,
            &unpushed_sha,
            &Collections::default(),
            &[],
            &VariableSets::default(),
        )
        .unwrap();
        assert!(
            detail.entries.iter().any(|e| e.rel_path == tricky_name),
            "expected exact path {tricky_name:?}, got {:?}",
            detail.entries
        );

        git_checkout_branch(&ws, "main").unwrap();
        let graph = git_log_graph(&ws, 20, false).unwrap();
        let unpushed_row = graph
            .iter()
            .find(|r| r.short_sha == unpushed_sha)
            .expect("feat/unpushed commit should appear in graph");
        assert!(
            unpushed_row.unpushed,
            "unpushed commit on non-current branch must remain flagged as unpushed"
        );

        // Detached HEAD must NOT fabricate a fake branch in git_list_branches
        let head_sha = run_test_git(&repo, &["rev-parse", "HEAD"]);
        let short_head = run_test_git(&repo, &["rev-parse", "--short", "HEAD"]);
        run_test_git(&repo, &["checkout", "--detach", &head_sha]);
        let det_branches = git_list_branches(&ws).unwrap();
        assert!(!det_branches.iter().any(|b| b.name == short_head));
        let det_status =
            git_status_detailed(&ws, &Collections::default(), &[], &VariableSets::default())
                .unwrap();
        assert!(det_status.is_detached);
        assert!(!det_status.is_unborn);

        // 3. Validation checks
        assert!(validate_ref_name("HEAD").is_err());
        assert!(validate_ref_name(".hidden").is_err());
        assert!(validate_ref_name("feat/.hidden").is_err());
        assert!(validate_ref_name("main.lock").is_err());
        assert!(validate_ref_name("feat/dev.lock").is_err());
        assert!(validate_ref_name("feat/dev2").is_ok());

        assert_eq!(validate_rel_path(" lead.json").unwrap(), " lead.json");
        assert!(matches!(
            git_set_remote_origin(&ws, "https://example.com/repo.git\nevil"),
            Err(GitOpError::InvalidRemoteUrl(_))
        ));
        assert!(matches!(
            git_set_remote_origin(&ws, "--upload-pack=evil"),
            Err(GitOpError::InvalidRemoteUrl(_))
        ));

        // 4. Case-insensitive `[REMOTE "origin"]` and non-origin remote inspection
        let cfg_dir = dir.path().join("cfg-test/.git");
        fs::create_dir_all(&cfg_dir).unwrap();
        fs::write(
            cfg_dir.join("config"),
            "[REMOTE \"origin\"]\n\tURL = https://example.com/upper.git\n",
        )
        .unwrap();
        assert_eq!(
            read_origin_from_git_config(&cfg_dir).as_deref(),
            Some("https://example.com/upper.git")
        );
        fs::write(
            cfg_dir.join("config"),
            "[remote \"upstream\"]\n\turl = https://example.com/up.git\n",
        )
        .unwrap();
        assert_eq!(
            read_origin_from_git_config(&cfg_dir).as_deref(),
            Some("https://example.com/up.git")
        );

        // 5. Error classifiers
        assert!(is_missing_identity_error("Author identity unknown"));
        assert!(is_missing_identity_error(
            "unable to auto-detect email address"
        ));
        assert!(is_missing_identity_error("fatal: empty ident name"));
        assert!(is_non_fast_forward_error(
            "! [rejected] main -> main (fetch first)"
        ));
        assert!(is_non_fast_forward_error(
            "error: failed to push some refs (non-fast-forward)"
        ));
        assert!(is_auth_error(
            "fatal: Authentication failed for 'https://github.com/a/b.git'"
        ));
        assert!(is_auth_error("Permission denied (publickey)."));
        assert!(is_auth_error("Host key verification failed."));
    }

    #[test]
    fn resolve_repo_and_scope_handles_dotdot_and_outside_conflicts_in_status() {
        let dir = tempfile::tempdir().unwrap();
        let (bare, repo) = init_repo_with_bare_remote(dir.path());
        let ws = repo.join(".getcat");
        fs::create_dir_all(&ws).unwrap();
        fs::create_dir_all(repo.join("sub")).unwrap();

        // Path with `..` normalizes cleanly
        let dotdot_ws = repo.join("sub/../.getcat");
        let scope = resolve_repo_and_scope(&dotdot_ws).unwrap();
        assert_eq!(scope.pathspec, ".getcat");
        assert!(!scope.repo_root.to_string_lossy().contains(".."));

        // Symlinked workspace directory pointing into a Git repo resolves via canonicalize fallback
        #[cfg(unix)]
        {
            let link_ws = dir.path().join("external-symlink-ws");
            std::os::unix::fs::symlink(&ws, &link_ws).unwrap();
            let link_scope = resolve_repo_and_scope(&link_ws).unwrap();
            assert_eq!(link_scope.pathspec, ".getcat");
        }

        // Conflict outside `.getcat` must still set `status.has_conflicts = true`
        let repo_b = dir.path().join("clone-b");
        run_test_git(
            dir.path(),
            &["clone", bare.to_str().unwrap(), repo_b.to_str().unwrap()],
        );
        configure_local_identity(&repo_b);
        fs::write(repo_b.join("README.md"), "# remote change\n").unwrap();
        run_test_git(&repo_b, &["add", "README.md"]);
        run_test_git(&repo_b, &["commit", "-m", "remote readme"]);
        run_test_git(&repo_b, &["push"]);

        fs::write(repo.join("README.md"), "# local change\n").unwrap();
        run_test_git(&repo, &["add", "README.md"]);
        run_test_git(&repo, &["commit", "-m", "local readme"]);
        assert!(matches!(
            git_pull_rebase(&ws),
            Err(GitOpError::MergeConflict(_))
        ));

        let status =
            git_status_detailed(&ws, &Collections::default(), &[], &VariableSets::default())
                .unwrap();
        assert!(status.has_conflicts);
        assert_eq!(status.in_progress_op, GitInProgressOp::Rebase);
    }

    #[test]
    fn read_origin_from_git_config_unescapes_windows_paths_and_quotes() {
        let dir = tempfile::tempdir().unwrap();
        let cfg_dir = dir.path().join("win-cfg/.git");
        fs::create_dir_all(&cfg_dir).unwrap();

        // Unquoted Windows drive path written by git remote add
        fs::write(
            cfg_dir.join("config"),
            "[remote \"origin\"]\n\turl = C:\\\\Users\\\\RUNNER~1\\\\AppData\\\\Local\\\\Temp\\\\.tmpXWL4x7\\\\remote-b.git\n",
        )
        .unwrap();
        assert_eq!(
            read_origin_from_git_config(&cfg_dir).as_deref(),
            Some(r"C:\Users\RUNNER~1\AppData\Local\Temp\.tmpXWL4x7\remote-b.git")
        );

        // Quoted Windows path with spaces and trailing inline comment
        fs::write(
            cfg_dir.join("config"),
            "[remote \"origin\"]\n\turl = \"C:\\\\Program Files\\\\GetCat\\\\remote.git\" ; mirror\n",
        )
        .unwrap();
        assert_eq!(
            read_origin_from_git_config(&cfg_dir).as_deref(),
            Some(r"C:\Program Files\GetCat\remote.git")
        );

        // Windows UNC path
        fs::write(
            cfg_dir.join("config"),
            "[remote \"origin\"]\n\turl = \\\\\\\\server\\\\share\\\\repo.git\n",
        )
        .unwrap();
        assert_eq!(
            read_origin_from_git_config(&cfg_dir).as_deref(),
            Some(r"\\server\share\repo.git")
        );

        // Quoted URL containing `#` must not be truncated as a comment
        fs::write(
            cfg_dir.join("config"),
            "[remote \"origin\"]\n\turl = \"https://example.com/repo#frag\"\n",
        )
        .unwrap();
        assert_eq!(
            read_origin_from_git_config(&cfg_dir).as_deref(),
            Some("https://example.com/repo#frag")
        );

        // Round-trip via real `git_init_repo` + `inspect_git_dir`
        let win_style_repo = dir.path().join("win-roundtrip");
        let win_remote = r"C:\Users\RUNNER~1\Temp\remote-b.git";
        git_init_repo(&win_style_repo, "main", Some(win_remote)).unwrap();
        assert_eq!(
            inspect_git_dir(&win_style_repo).remote_origin.as_deref(),
            Some(win_remote)
        );
    }
}
