//! Lightweight Git helpers for external folder-backed workspaces.
//!
//! Pure filesystem operations (no external `git` subprocess required): detects `.git`
//! roots (including worktrees), reads the current branch name from `.git/HEAD`, maintains
//! a safe `.gitignore`, and detects Git merge conflict markers in JSON files.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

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

#[cfg(test)]
mod tests {
    use super::*;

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
}
