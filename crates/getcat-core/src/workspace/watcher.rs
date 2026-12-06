//! File watcher for external folder-backed workspaces (Git pull / branch switch hot-reload).

use std::path::{Path, PathBuf};
use std::sync::{
    Arc, Mutex,
    mpsc::{self, Receiver},
};
use std::time::{Duration, Instant};

use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};

/// Events emitted when shared workspace files change externally on disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkspaceFsEvent {
    Changed(Vec<PathBuf>),
}

/// Watches an external workspace directory for changes while ignoring `.git/` and `.tmp*` files
/// and suppressing self-triggered write bursts.
pub struct WorkspaceWatcher {
    _watcher: RecommendedWatcher,
    suppress_until: Arc<Mutex<Option<Instant>>>,
}

impl WorkspaceWatcher {
    /// Starts watching `root` recursively and returns `(watcher_guard, receiver)`.
    pub fn start(root: &Path) -> Result<(Self, Receiver<WorkspaceFsEvent>), notify::Error> {
        let (tx, rx) = mpsc::channel();
        let suppress_until: Arc<Mutex<Option<Instant>>> = Arc::new(Mutex::new(None));
        let suppress_clone = suppress_until.clone();

        let mut watcher = notify::recommended_watcher(move |res: Result<Event, notify::Error>| {
            let Ok(event) = res else {
                return;
            };
            if matches!(event.kind, EventKind::Access(_)) {
                return;
            }
            if let Ok(guard) = suppress_clone.lock()
                && guard.is_some_and(|until| Instant::now() < until)
            {
                return;
            }
            let relevant: Vec<PathBuf> = event
                .paths
                .into_iter()
                .filter(|p| is_relevant_workspace_path(p))
                .collect();
            if !relevant.is_empty() {
                let _ = tx.send(WorkspaceFsEvent::Changed(relevant));
            }
        })?;
        watcher.watch(root, RecursiveMode::Recursive)?;
        Ok((
            Self {
                _watcher: watcher,
                suppress_until,
            },
            rx,
        ))
    }

    /// Suppresses watcher notifications briefly while GetCat itself writes to the workspace.
    pub fn suppress_for(&self, duration: Duration) {
        if let Ok(mut guard) = self.suppress_until.lock() {
            *guard = Some(Instant::now() + duration);
        }
    }
}

fn is_relevant_workspace_path(path: &Path) -> bool {
    for component in path.components() {
        let s = component.as_os_str().to_string_lossy();
        if s == ".git" || s == ".getcat-local" || s.starts_with(".tmp") {
            return false;
        }
    }
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    name.ends_with(".json") || name.ends_with(".enc")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filters_git_and_temp_paths() {
        assert!(!is_relevant_workspace_path(Path::new("/repo/.git/HEAD")));
        assert!(!is_relevant_workspace_path(Path::new(
            "/repo/requests/.tmpABC"
        )));
        assert!(is_relevant_workspace_path(Path::new(
            "/repo/requests/01J.json"
        )));
        assert!(is_relevant_workspace_path(Path::new(
            "/repo/secrets.shared.enc"
        )));
    }
}
