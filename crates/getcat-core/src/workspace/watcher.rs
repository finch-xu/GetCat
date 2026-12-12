//! File watcher for external folder-backed workspaces (Git pull / branch switch hot-reload).

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use tokio::sync::mpsc::{self, UnboundedReceiver};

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
    pub fn start(
        root: &Path,
    ) -> Result<(Self, UnboundedReceiver<WorkspaceFsEvent>), notify::Error> {
        let (tx, rx) = mpsc::unbounded_channel();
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

    #[tokio::test]
    async fn delivers_events_asynchronously_for_relevant_files() {
        // Avoid `tempfile`'s default `.tmp*` directory prefix, which `is_relevant_workspace_path`
        // intentionally ignores as an atomic-write staging path.
        let dir = tempfile::Builder::new()
            .prefix("getcat-watch-")
            .tempdir()
            .unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        let (_watcher, mut rx) = WorkspaceWatcher::start(&root).unwrap();

        let target = root.join("workspace.json");
        let event = tokio::time::timeout(Duration::from_secs(5), async {
            // macOS FSEvents starts its stream asynchronously ("since now"), so writing once
            // immediately can race stream registration; touch periodically until observed.
            let mut n = 0u32;
            loop {
                std::fs::write(&target, format!("{{\"n\":{n}}}")).unwrap();
                n += 1;
                tokio::select! {
                    ev = rx.recv() => break ev,
                    () = tokio::time::sleep(Duration::from_millis(100)) => {}
                }
            }
        })
        .await
        .expect("watcher should deliver event without polling")
        .expect("channel should remain open while watcher is alive");
        match event {
            WorkspaceFsEvent::Changed(paths) => {
                assert!(
                    paths
                        .iter()
                        .any(|p| p.file_name() == Some(std::ffi::OsStr::new("workspace.json"))),
                    "expected workspace.json in {paths:?}"
                );
            }
        }
    }
}
