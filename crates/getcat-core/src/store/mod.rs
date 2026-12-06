//! 纯文件持久化：版本化 JSON、路径布局、原子写、合并写队列、启动读取与损坏隔离（spec §9）。
//! 不存历史、不存响应。

pub mod codec;
pub mod disk;
pub mod location;
pub mod writer;

use std::{
    path::{Path, PathBuf},
    time::Duration,
};

pub use codec::{FORMAT_VERSION, StoreError};
pub use disk::{
    COLLECTIONS_FILE, COOKIES_FILE, DRAFTS_DIR, HISTORY_BODY_EXT, HISTORY_DIR, HISTORY_FILE,
    Layout, LoadError, Loaded, OAUTH_TOKENS_FILE, REQUESTS_DIR, SETTINGS_FILE, VARIABLES_FILE,
    WORKSPACE_FILE, copy_atomic, copy_atomic_user, load_all, load_all_readonly, write_atomic,
    write_atomic_user,
};
pub use writer::{COALESCE_WINDOW, FLUSH_TIMEOUT, StoreWriter};

use crate::auth::oauth2::TokenFile;
use crate::cookies::CookieFile;
use crate::folders::Collections;
use crate::model::{
    AppSettings, HistoryEntry, HistoryLog, SavedRequest, TabDraft, TabId, Ulid, VariableSets,
    WorkspaceState,
};

/// 持久化门面：路径布局 + 写入线程。可 Clone（共享同一线程）。
#[derive(Clone)]
pub struct Store {
    layout: Layout,
    writer: StoreWriter,
}

impl Store {
    /// 平台数据目录（spec §9.2）：macOS `~/Library/Application Support/GetCat`，
    /// Linux `$XDG_DATA_HOME/getcat`（默认 `~/.local/share/getcat`），Windows `%APPDATA%\GetCat\data`。
    pub fn default_root() -> Option<PathBuf> {
        directories::ProjectDirs::from("", "", "GetCat").map(|dirs| dirs.data_dir().to_path_buf())
    }

    pub fn open(root: PathBuf) -> Result<Store, StoreError> {
        Self::open_with_delay(root, COALESCE_WINDOW)
    }

    /// 创建目录、探测可写性、启动写入线程。`delay` 是合并窗口（测试用 `Duration::ZERO`）。
    pub fn open_with_delay(root: PathBuf, delay: Duration) -> Result<Store, StoreError> {
        let layout = Layout::new(root);
        layout.ensure()?;
        Ok(Store {
            layout,
            writer: StoreWriter::spawn(delay),
        })
    }

    pub fn layout(&self) -> &Layout {
        &self.layout
    }

    pub fn root(&self) -> &Path {
        self.layout.root()
    }

    /// 阻塞读取全部文件；只能在后台线程调用。
    pub fn load_all(&self) -> Loaded {
        disk::load_all(&self.layout)
    }

    pub fn write_request(&self, request: SavedRequest) {
        let path = self.layout.request_path(request.id);
        self.writer.write(path, move || codec::encode(&request));
    }

    pub fn write_draft(&self, draft: TabDraft) {
        let path = self.layout.draft_path(draft.id);
        self.writer.write(path, move || codec::encode(&draft));
    }

    pub fn write_workspace(&self, state: WorkspaceState) {
        let path = self.layout.workspace_path();
        self.writer.write(path, move || codec::encode(&state));
    }

    pub fn write_settings(&self, settings: AppSettings) {
        let path = self.layout.settings_path();
        self.writer.write(path, move || codec::encode(&settings));
    }

    pub fn write_variables(&self, sets: VariableSets) {
        let path = self.layout.variables_path();
        self.writer.write(path, move || codec::encode(&sets));
    }

    pub fn write_collections(&self, collections: Collections) {
        let path = self.layout.collections_path();
        self.writer.write(path, move || codec::encode(&collections));
    }

    pub fn write_cookies(&self, cookies: CookieFile) {
        let path = self.layout.cookies_path();
        self.writer.write(path, move || codec::encode(&cookies));
    }

    pub fn write_oauth_tokens(&self, tokens: TokenFile) {
        let path = self.layout.oauth_tokens_path();
        self.writer.write(path, move || codec::encode(&tokens));
    }

    pub fn write_history(&self, entries: Vec<HistoryEntry>) {
        let path = self.layout.history_path();
        let log = HistoryLog { entries };
        self.writer.write(path, move || codec::encode(&log));
    }

    /// 历史条目的响应正文；与 history.json 走同一个写入线程，先后顺序有保证。
    pub fn write_history_body(&self, id: Ulid, bytes: Vec<u8>) {
        let path = self.layout.history_body_path(id);
        self.writer.write(path, move || Ok(bytes));
    }

    pub fn delete_history_body(&self, id: Ulid) {
        self.writer.delete(self.layout.history_body_path(id));
    }

    /// 阻塞读取；只能在后台线程调用。先 flush，刚记录的正文也读得到。
    pub fn read_history_body(&self, id: Ulid) -> std::io::Result<Vec<u8>> {
        let path = self.layout.history_body_path(id);
        self.writer
            .read_snapshot(move || std::fs::read(path))
            .map_err(|e| std::io::Error::other(e.to_string()))?
    }

    /// 删掉没有对应历史条目的正文文件（上次在写 history.json 之前崩溃、或被外部改过）。
    /// 只看 id 时间早于 `older_than_ms` 的：启动后新记录的正文不在 `keep` 快照里，不能误删。
    /// 阻塞列目录；只能在后台线程调用。返回删除的个数。
    pub fn prune_history_bodies(
        &self,
        keep: &std::collections::HashSet<Ulid>,
        older_than_ms: u64,
    ) -> usize {
        let Ok(entries) = std::fs::read_dir(self.layout.history_dir()) else {
            return 0;
        };
        let mut removed = 0;
        for entry in entries.flatten() {
            let path = entry.path();
            if path
                .extension()
                .is_none_or(|ext| ext != disk::HISTORY_BODY_EXT)
            {
                continue;
            }
            let id = path
                .file_stem()
                .and_then(|s| s.to_str())
                .and_then(|s| s.parse::<Ulid>().ok());
            let stale = match id {
                Some(id) => !keep.contains(&id) && id.timestamp_ms() < older_than_ms,
                None => true,
            };
            if stale {
                self.writer.delete(path);
                removed += 1;
            }
        }
        removed
    }

    pub fn delete_request(&self, id: Ulid) {
        self.writer.delete(self.layout.request_path(id));
    }

    pub fn delete_draft(&self, id: TabId) {
        self.writer.delete(self.layout.draft_path(id));
    }

    /// 等待队列清空，最多 `FLUSH_TIMEOUT`（2 s）。
    pub fn flush(&self) -> bool {
        self.writer.flush(FLUSH_TIMEOUT)
    }

    pub fn flush_within(&self, timeout: Duration) -> bool {
        self.writer.flush(timeout)
    }

    /// 先落盘，再在当前写入队列内读取快照，避免复制途中与同一工作区写入交错。
    pub fn read_snapshot<R: Send + 'static>(
        &self,
        read: impl FnOnce() -> R + Send + 'static,
    ) -> Result<R, StoreError> {
        self.writer.read_snapshot(read)
    }

    /// 最近一次写入失败（供顶部横幅；O(1)）。
    pub fn last_error(&self) -> Option<String> {
        self.writer.last_error()
    }

    pub fn write_count(&self) -> u64 {
        self.writer.write_count()
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::model::{RequestDraft, ThemePref};

    fn open(delay: Duration) -> (tempfile::TempDir, Store) {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open_with_delay(dir.path().to_path_buf(), delay).unwrap();
        (dir, store)
    }

    fn draft(url: &str) -> TabDraft {
        TabDraft {
            id: Ulid::generate(),
            draft: RequestDraft {
                url: url.into(),
                ..Default::default()
            },
            saved_id: None,
            dirty: false,
            folder: None,
            environment: crate::model::TabEnvironment::Inherit,
        }
    }

    #[cfg(not(windows))] // Windows 下是 %APPDATA%\GetCat\data，末段为 data
    #[test]
    fn default_root_ends_with_getcat() {
        let root = Store::default_root().expect("home dir available");
        let name = root.file_name().unwrap().to_str().unwrap();
        assert!(name.eq_ignore_ascii_case("getcat"), "{name}");
    }

    #[test]
    fn open_creates_layout_and_roundtrips_all_three_kinds() {
        let (_dir, store) = open(Duration::ZERO);
        assert!(store.layout().requests_dir().is_dir());
        let mut req = SavedRequest::new("a", RequestDraft::default());
        req.group = Some("订单".into());
        let d = draft("https://d");
        let ws = WorkspaceState {
            tab_order: vec![d.id],
            active: Some(d.id),
            theme: ThemePref::Light,
            ..Default::default()
        };
        store.write_request(req.clone());
        store.write_draft(d.clone());
        store.write_workspace(ws.clone());
        assert!(store.flush());
        let loaded = store.load_all();
        assert_eq!(loaded.requests, vec![req]);
        assert_eq!(loaded.drafts, vec![d]);
        assert_eq!(loaded.workspace, Some(ws));
        assert!(loaded.errors.is_empty());
    }

    #[test]
    fn repeated_draft_writes_are_coalesced_per_tab() {
        let (_dir, store) = open(Duration::from_millis(300));
        let mut d = draft("u0");
        for i in 1..=9 {
            d.draft.url = format!("u{i}");
            store.write_draft(d.clone());
        }
        let other = draft("other");
        store.write_draft(other.clone());
        assert!(store.flush());
        assert_eq!(store.write_count(), 2);
        let loaded = store.load_all();
        let urls: Vec<&str> = loaded.drafts.iter().map(|d| d.draft.url.as_str()).collect();
        assert!(urls.contains(&"u9") && urls.contains(&"other"), "{urls:?}");
    }

    #[test]
    fn delete_removes_files() {
        let (_dir, store) = open(Duration::ZERO);
        let req = SavedRequest::new("a", RequestDraft::default());
        let d = draft("x");
        store.write_request(req.clone());
        store.write_draft(d.clone());
        assert!(store.flush());
        store.delete_request(req.id);
        store.delete_draft(d.id);
        assert!(store.flush());
        let loaded = store.load_all();
        assert!(loaded.requests.is_empty() && loaded.drafts.is_empty());
        assert!(!store.layout().request_path(req.id).exists());
    }

    #[test]
    fn write_variables_round_trips() {
        let (_dir, store) = open(Duration::ZERO);
        let mut sets = crate::model::VariableSets::default();
        let env = crate::model::Environment::new("dev");
        sets.active_environment = Some(env.id);
        sets.environments.push(env);
        store.write_variables(sets.clone());
        assert!(store.flush());
        assert_eq!(store.load_all().variables, Some(sets));
    }

    #[test]
    fn write_collections_round_trips() {
        let (_dir, store) = open(Duration::ZERO);
        let root = crate::folders::Folder::new("A", None);
        let child = crate::folders::Folder::new("B", Some(root.id));
        let collections = crate::folders::Collections {
            folders: vec![root, child],
        };
        store.write_collections(collections.clone());
        assert!(store.flush());
        assert_eq!(store.load_all().collections, Some(collections));
    }

    #[test]
    fn write_cookies_round_trips_and_is_a_root_file() {
        let (_dir, store) = open(Duration::ZERO);
        let jar = crate::cookies::SharedJar::default();
        jar.upsert(
            "env",
            crate::cookies::CookieRecord {
                name: "sid".into(),
                value: "1".into(),
                domain: "example.com".into(),
                path: "/".into(),
                host_only: true,
                secure: false,
                http_only: true,
                expires_ms: None,
            },
            None,
        )
        .unwrap();
        store.write_cookies(jar.snapshot());
        assert!(store.flush());
        assert_eq!(store.load_all().cookies, Some(jar.snapshot()));
        assert_eq!(
            store.layout().cookies_path().file_name().unwrap(),
            COOKIES_FILE
        );
    }

    #[test]
    fn write_oauth_tokens_round_trips() {
        let (_dir, store) = open(Duration::ZERO);
        let tokens = crate::auth::oauth2::TokenStore::default();
        tokens.put(
            "fp",
            crate::auth::oauth2::StoredToken {
                access_token: "AT".into(),
                refresh_token: Some("RT".into()),
                expires_at_ms: Some(1),
                token_type: "Bearer".into(),
                scope: String::new(),
            },
        );
        store.write_oauth_tokens(tokens.snapshot());
        assert!(store.flush());
        assert_eq!(store.load_all().oauth_tokens, Some(tokens.snapshot()));
        assert_eq!(
            store.layout().oauth_tokens_path().file_name().unwrap(),
            OAUTH_TOKENS_FILE
        );
    }

    #[test]
    fn corrupt_collections_is_quarantined_and_reported() {
        let (dir, store) = open(Duration::ZERO);
        let path = dir.path().join(COLLECTIONS_FILE);
        std::fs::write(&path, br#"{"version":1,"folders":5}"#).unwrap();
        let loaded = store.load_all();
        assert_eq!(loaded.collections, None);
        assert!(loaded.errors.iter().any(|e| e.path == path));
        assert!(!path.exists(), "损坏文件应被改名隔离");
    }

    #[test]
    fn loading_collections_repairs_cycles() {
        let (dir, store) = open(Duration::ZERO);
        let mut x = crate::folders::Folder::new("X", None);
        let mut y = crate::folders::Folder::new("Y", None);
        x.parent = Some(y.id);
        y.parent = Some(x.id);
        let bytes = codec::encode(&crate::folders::Collections {
            folders: vec![x, y],
        })
        .unwrap();
        std::fs::write(dir.path().join(COLLECTIONS_FILE), bytes).unwrap();
        let loaded = store.load_all().collections.unwrap();
        assert!(loaded.folders.iter().any(|f| f.parent.is_none()));
    }

    #[test]
    fn write_history_round_trips() {
        let (_dir, store) = open(Duration::ZERO);
        let entry = HistoryEntry {
            id: Ulid::generate(),
            timestamp: 1_700_000_000_000,
            draft: RequestDraft {
                url: "https://api.example.com/orders".into(),
                ..Default::default()
            },
            status: Some(200),
            duration_ms: 85,
            body_len: Some(1024),
            error: None,
            folder: None,
            response: None,
            saved_id: None,
            saved_name: None,
            env_id: None,
            env_name: None,
            is_sse: false,
        };
        store.write_history(vec![entry.clone()]);
        assert!(store.flush());
        assert_eq!(store.load_all().history, vec![entry]);
    }

    #[test]
    fn history_bodies_write_read_delete_and_prune() {
        let (dir, store) = open(Duration::from_millis(10));
        let keep = Ulid::generate();
        let orphan = Ulid::generate();
        store.write_history_body(keep, b"kept".to_vec());
        store.write_history_body(orphan, b"lost".to_vec());
        assert_eq!(store.read_history_body(keep).unwrap(), b"kept");
        assert!(
            dir.path()
                .join("history")
                .join(format!("{keep}.body"))
                .is_file()
        );
        // 无关文件不碰
        std::fs::write(dir.path().join("history/notes.txt"), b"x").unwrap();
        let keep_set = [keep].into_iter().collect();
        // 截止时间之前生成的才算孤儿
        assert_eq!(store.prune_history_bodies(&keep_set, 0), 0);
        let removed = store.prune_history_bodies(&keep_set, u64::MAX);
        assert_eq!(removed, 1);
        assert!(store.flush());
        assert!(store.read_history_body(orphan).is_err());
        assert!(dir.path().join("history/notes.txt").is_file());
        store.delete_history_body(keep);
        assert!(store.read_history_body(keep).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn unwritable_root_fails_to_open() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("ro");
        std::fs::create_dir(&root).unwrap();
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o555)).unwrap();
        let result = Store::open_with_delay(root.clone(), Duration::ZERO);
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o755)).unwrap();
        match result {
            Err(StoreError::Unwritable { .. }) => {}
            Ok(_) => eprintln!("running with elevated permissions; skipping"),
            Err(other) => panic!("expected Unwritable, got {other:?}"),
        }
    }
}
