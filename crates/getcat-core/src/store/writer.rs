//! 写入线程：接收写 / 删任务，按路径合并（同一路径窗口内只落盘最后一份），原子写入，支持 flush。

use std::{
    collections::{HashMap, VecDeque},
    panic::{AssertUnwindSafe, catch_unwind},
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, Sender, SyncSender},
    },
    thread,
    time::{Duration, Instant},
};

use tracing::{debug, warn};

use crate::store::codec::StoreError;
use crate::store::disk::{remove_if_exists, write_atomic, write_atomic_user};

/// 同一路径的合并窗口（spec §9.3）。
pub const COALESCE_WINDOW: Duration = Duration::from_millis(500);
/// 退出 / 关窗时等待队列清空的上限（spec §9.3）。
pub const FLUSH_TIMEOUT: Duration = Duration::from_secs(2);

type Encode = Box<dyn FnOnce() -> Result<Vec<u8>, StoreError> + Send>;

enum Op {
    Write { encode: Encode, user_perms: bool },
    Delete,
}

enum Msg {
    Op { path: PathBuf, op: Op },
    Flush(SyncSender<()>),
    ReadSnapshot(Box<dyn FnOnce(bool) + Send>),
}

struct Pending {
    path: PathBuf,
    op: Op,
}

struct PendingEntry {
    op: Op,
    due: Instant,
}

/// O(1) path-coalescing queue ordered by first-arrival `due` timestamp.
///
/// Subsequent writes/deletes to an already-queued path replace `op` in place without changing
/// `due` or `order`, so `order.front()` always carries the earliest due time while keeping
/// last-operation-wins and FIFO flush semantics.
#[derive(Default)]
struct PendingQueue {
    order: VecDeque<PathBuf>,
    entries: HashMap<PathBuf, PendingEntry>,
}

impl PendingQueue {
    fn enqueue(&mut self, path: PathBuf, op: Op, delay: Duration) {
        if let Some(existing) = self.entries.get_mut(&path) {
            existing.op = op;
        } else {
            self.entries.insert(
                path.clone(),
                PendingEntry {
                    op,
                    due: Instant::now() + delay,
                },
            );
            self.order.push_back(path);
        }
    }

    fn next_due(&self) -> Option<Instant> {
        self.order
            .front()
            .and_then(|path| self.entries.get(path))
            .map(|entry| entry.due)
    }

    fn pop_due(&mut self, now: Instant) -> Option<Pending> {
        if !self.next_due().is_some_and(|due| due <= now) {
            return None;
        }
        self.pop_front()
    }

    fn pop_front(&mut self) -> Option<Pending> {
        let path = self.order.pop_front()?;
        let entry = self.entries.remove(&path)?;
        Some(Pending { path, op: entry.op })
    }
}

#[derive(Default)]
struct Stats {
    writes: AtomicU64,
    deletes: AtomicU64,
    last_error: Mutex<Option<String>>,
}

impl Stats {
    fn set_error(&self, message: String) {
        if let Ok(mut slot) = self.last_error.lock() {
            *slot = Some(message);
        }
    }

    fn clear_error(&self) {
        if let Ok(mut slot) = self.last_error.lock() {
            *slot = None;
        }
    }
}

/// 写入线程的句柄：可 Clone，全部句柄 drop 后线程写完剩余任务再退出。
#[derive(Clone)]
pub struct StoreWriter {
    tx: Sender<Msg>,
    stats: Arc<Stats>,
}

impl StoreWriter {
    pub fn spawn(delay: Duration) -> StoreWriter {
        let (tx, rx) = mpsc::channel();
        let stats = Arc::new(Stats::default());
        let worker_stats = stats.clone();
        thread::Builder::new()
            .name("getcat-store-writer".into())
            .spawn(move || run(rx, delay, worker_stats))
            .expect("spawn store writer thread");
        StoreWriter { tx, stats }
    }

    /// 投递一次写入；`encode` 在写入线程执行（主线程不做序列化）。
    pub fn write(
        &self,
        path: PathBuf,
        encode: impl FnOnce() -> Result<Vec<u8>, StoreError> + Send + 'static,
    ) {
        self.send(Msg::Op {
            path,
            op: Op::Write {
                encode: Box::new(encode),
                user_perms: false,
            },
        });
    }

    /// Queues an atomic write using the system umask (for external shared workspace files).
    pub fn write_user(
        &self,
        path: PathBuf,
        encode: impl FnOnce() -> Result<Vec<u8>, StoreError> + Send + 'static,
    ) {
        self.send(Msg::Op {
            path,
            op: Op::Write {
                encode: Box::new(encode),
                user_perms: true,
            },
        });
    }

    pub fn delete(&self, path: PathBuf) {
        self.send(Msg::Op {
            path,
            op: Op::Delete,
        });
    }

    /// 强制落盘所有待处理任务；返回是否在 `timeout` 内完成。
    pub fn flush(&self, timeout: Duration) -> bool {
        let (ack_tx, ack_rx) = mpsc::sync_channel(1);
        if self.tx.send(Msg::Flush(ack_tx)).is_err() {
            return false;
        }
        ack_rx.recv_timeout(timeout).is_ok()
    }

    /// 在写入线程上读取一致快照：先落完前面的写入，回调结束前后续写入只排队。
    /// 只能在后台调用；回调不能等待/调用同一写入器的 flush 或另一个快照。
    pub fn read_snapshot<R: Send + 'static>(
        &self,
        read: impl FnOnce() -> R + Send + 'static,
    ) -> Result<R, StoreError> {
        let (tx, rx) = mpsc::sync_channel(1);
        let work = Box::new(move |flushed| {
            let result = if flushed {
                catch_unwind(AssertUnwindSafe(read))
                    .map_err(|_| StoreError::Io(std::io::Error::other("Snapshot task panicked")))
            } else {
                Err(StoreError::Io(std::io::Error::other(
                    "Pending data writes failed",
                )))
            };
            let _ = tx.send(result);
        });
        self.tx
            .send(Msg::ReadSnapshot(work))
            .map_err(|_| StoreError::Io(std::io::Error::other("Writer thread has exited")))?;
        rx.recv()
            .map_err(|_| StoreError::Io(std::io::Error::other("Snapshot task did not finish")))?
    }

    /// 已执行的写入次数（含失败）；合并后的重复写入不计。
    pub fn write_count(&self) -> u64 {
        self.stats.writes.load(Ordering::Relaxed)
    }

    pub fn delete_count(&self) -> u64 {
        self.stats.deletes.load(Ordering::Relaxed)
    }

    /// 最近一次失败的描述；下一次成功后清除。
    pub fn last_error(&self) -> Option<String> {
        self.stats
            .last_error
            .lock()
            .map(|g| g.clone())
            .unwrap_or(None)
    }

    fn send(&self, msg: Msg) {
        if self.tx.send(msg).is_err() {
            warn!("store writer thread is gone; dropping persistence job");
            self.stats.set_error("Writer thread has exited".into());
        }
    }
}

fn run(rx: Receiver<Msg>, delay: Duration, stats: Arc<Stats>) {
    let mut pending = PendingQueue::default();
    loop {
        let wait = pending
            .next_due()
            .map(|due| due.saturating_duration_since(Instant::now()));
        let msg = match wait {
            None => match rx.recv() {
                Ok(msg) => Some(msg),
                Err(_) => break,
            },
            Some(wait) => match rx.recv_timeout(wait) {
                Ok(msg) => Some(msg),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => break,
            },
        };
        match msg {
            Some(Msg::Op { path, op }) => pending.enqueue(path, op, delay),
            Some(Msg::Flush(ack)) => {
                perform_all(&mut pending, &stats);
                let _ = ack.send(());
            }
            Some(Msg::ReadSnapshot(read)) => {
                let flushed = perform_all(&mut pending, &stats);
                read(flushed);
            }
            None => {}
        }
        let now = Instant::now();
        while let Some(job) = pending.pop_due(now) {
            perform(job, &stats);
        }
    }
    // All handles dropped: flush every remaining job before exiting.
    perform_all(&mut pending, &stats);
}

fn perform_all(pending: &mut PendingQueue, stats: &Stats) -> bool {
    let mut success = true;
    while let Some(job) = pending.pop_front() {
        success &= perform(job, stats);
    }
    success
}

/// 执行一个任务；任何 panic 都被捕获并转为错误状态（spec §11）。
fn perform(job: Pending, stats: &Stats) -> bool {
    let path = job.path.clone();
    let result = catch_unwind(AssertUnwindSafe(|| match job.op {
        Op::Write { encode, user_perms } => {
            stats.writes.fetch_add(1, Ordering::Relaxed);
            let bytes = encode()?;
            if user_perms {
                write_atomic_user(&job.path, &bytes).map_err(StoreError::Io)
            } else {
                write_atomic(&job.path, &bytes).map_err(StoreError::Io)
            }
        }
        Op::Delete => {
            stats.deletes.fetch_add(1, Ordering::Relaxed);
            remove_if_exists(&job.path).map_err(StoreError::Io)
        }
    }));
    match result {
        Ok(Ok(())) => {
            debug!(path = %path.display(), "persisted");
            stats.clear_error();
            true
        }
        Ok(Err(err)) => {
            warn!(path = %path.display(), "persistence failed: {err}");
            stats.set_error(format!("{}：{err}", path.display()));
            false
        }
        Err(_) => {
            warn!(path = %path.display(), "persistence job panicked");
            stats.set_error(format!("{}: write task crashed", path.display()));
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::*;

    fn writer(delay: Duration) -> (tempfile::TempDir, StoreWriter) {
        (tempfile::tempdir().unwrap(), StoreWriter::spawn(delay))
    }

    #[test]
    fn writes_to_same_path_are_coalesced_to_the_last_payload() {
        let (dir, w) = writer(Duration::from_millis(300));
        let path = dir.path().join("a.json");
        for i in 0..10 {
            let p = path.clone();
            w.write(p, move || Ok(format!("v{i}").into_bytes()));
        }
        assert!(w.flush(Duration::from_secs(5)));
        assert_eq!(w.write_count(), 1);
        assert_eq!(std::fs::read(&path).unwrap(), b"v9");
    }

    #[test]
    fn flush_forces_pending_writes_before_the_window_elapses() {
        let (dir, w) = writer(Duration::from_secs(60));
        let path = dir.path().join("a.json");
        w.write(path.clone(), || Ok(b"x".to_vec()));
        let started = Instant::now();
        assert!(w.flush(Duration::from_secs(5)));
        assert!(started.elapsed() < Duration::from_secs(5));
        assert_eq!(std::fs::read(&path).unwrap(), b"x");
    }

    #[test]
    fn writes_without_flush_land_after_the_window() {
        let (dir, w) = writer(Duration::from_millis(50));
        let path = dir.path().join("a.json");
        w.write(path.clone(), || Ok(b"x".to_vec()));
        let deadline = Instant::now() + Duration::from_secs(5);
        while !path.exists() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(std::fs::read(&path).unwrap(), b"x");
    }

    #[test]
    fn delete_replaces_pending_write_and_removes_existing_file() {
        let (dir, w) = writer(Duration::from_millis(300));
        let path = dir.path().join("a.json");
        w.write(path.clone(), || Ok(b"x".to_vec()));
        assert!(w.flush(Duration::from_secs(5)));
        assert!(path.exists());
        w.write(path.clone(), || Ok(b"y".to_vec()));
        w.delete(path.clone());
        assert!(w.flush(Duration::from_secs(5)));
        assert!(!path.exists());
        assert_eq!((w.write_count(), w.delete_count()), (1, 1));
    }

    #[test]
    fn different_paths_are_all_written() {
        let (dir, w) = writer(Duration::ZERO);
        for i in 0..5 {
            let p = dir.path().join(format!("{i}.json"));
            w.write(p, move || Ok(vec![b'0' + i as u8]));
        }
        assert!(w.flush(Duration::from_secs(5)));
        assert_eq!(w.write_count(), 5);
        assert_eq!(std::fs::read(dir.path().join("4.json")).unwrap(), b"4");
    }

    #[test]
    fn encode_failure_and_panic_are_recorded_and_cleared_by_next_success() {
        let (dir, w) = writer(Duration::ZERO);
        let path = dir.path().join("a.json");
        w.write(path.clone(), || Err(StoreError::MissingVersion));
        assert!(w.flush(Duration::from_secs(5)));
        assert!(
            w.last_error().unwrap().contains("version"),
            "{:?}",
            w.last_error()
        );
        w.write(path.clone(), || panic!("boom"));
        assert!(w.flush(Duration::from_secs(5)));
        assert!(
            w.last_error().unwrap().contains("crashed"),
            "{:?}",
            w.last_error()
        );
        w.write(path.clone(), || Ok(b"ok".to_vec()));
        assert!(w.flush(Duration::from_secs(5)));
        assert_eq!(w.last_error(), None);
        assert_eq!(std::fs::read(&path).unwrap(), b"ok");
    }

    #[cfg(unix)]
    #[test]
    fn io_failure_is_recorded() {
        let (dir, w) = writer(Duration::ZERO);
        // 目标路径是一个目录：rename 文件到目录上失败
        let path = dir.path().join("a.json");
        std::fs::create_dir(&path).unwrap();
        w.write(path.clone(), || Ok(b"x".to_vec()));
        assert!(w.flush(Duration::from_secs(5)));
        assert!(w.last_error().is_some());
        assert_eq!(w.write_count(), 1);
    }

    #[test]
    fn snapshot_flushes_old_writes_and_holds_new_writes_until_copy_finishes() {
        let (dir, writer) = writer(Duration::from_secs(60));
        let path = dir.path().join("workspace.json");
        writer.write(path.clone(), || Ok(b"before".to_vec()));
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let snapshot_writer = writer.clone();
        let snapshot_path = path.clone();
        let task = thread::spawn(move || {
            snapshot_writer.read_snapshot(move || {
                let before = std::fs::read(&snapshot_path).unwrap();
                entered_tx.send(()).unwrap();
                release_rx.recv_timeout(Duration::from_secs(5)).unwrap();
                assert_eq!(std::fs::read(&snapshot_path).unwrap(), b"before");
                before
            })
        });
        entered_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        writer.write(path.clone(), || Ok(b"after".to_vec()));
        assert_eq!(std::fs::read(&path).unwrap(), b"before");
        release_tx.send(()).unwrap();
        assert_eq!(task.join().unwrap().unwrap(), b"before");
        assert!(writer.flush(Duration::from_secs(5)));
        assert_eq!(std::fs::read(path).unwrap(), b"after");
    }

    #[test]
    fn snapshot_is_rejected_if_any_queued_write_fails() {
        let (dir, writer) = writer(Duration::from_secs(60));
        let bad_path = dir.path().join("directory");
        std::fs::create_dir(&bad_path).unwrap();
        writer.write(bad_path, || Ok(b"cannot replace directory".to_vec()));
        writer.write(dir.path().join("valid.json"), || Ok(b"ok".to_vec()));
        let called = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let in_snapshot = called.clone();
        assert!(
            writer
                .read_snapshot(move || in_snapshot.store(true, Ordering::Relaxed))
                .is_err()
        );
        assert!(!called.load(Ordering::Relaxed));
        assert_eq!(std::fs::read(dir.path().join("valid.json")).unwrap(), b"ok");
    }

    #[test]
    fn snapshot_panic_does_not_kill_the_store_writer() {
        let (dir, writer) = writer(Duration::ZERO);
        assert!(writer.read_snapshot(|| panic!("failed snapshot")).is_err());
        let path = dir.path().join("after.json");
        writer.write(path.clone(), || Ok(b"saved".to_vec()));
        assert!(writer.flush(Duration::from_secs(5)));
        assert_eq!(std::fs::read(path).unwrap(), b"saved");
    }

    #[test]
    fn alternating_write_delete_on_same_path_preserves_last_op_and_original_due() {
        let (dir, w) = writer(Duration::from_millis(200));
        let path = dir.path().join("toggle.json");
        // Write -> Delete -> Write -> Delete -> Write within one coalesce window: only final write executes.
        w.write(path.clone(), || Ok(b"v1".to_vec()));
        w.delete(path.clone());
        w.write(path.clone(), || Ok(b"v2".to_vec()));
        w.delete(path.clone());
        w.write(path.clone(), || Ok(b"v3".to_vec()));
        assert!(w.flush(Duration::from_secs(5)));
        assert_eq!((w.write_count(), w.delete_count()), (1, 0));
        assert_eq!(std::fs::read(&path).unwrap(), b"v3");

        // Now Write -> Delete within one window: only final delete executes.
        w.write(path.clone(), || Ok(b"v4".to_vec()));
        w.delete(path.clone());
        assert!(w.flush(Duration::from_secs(5)));
        assert_eq!((w.write_count(), w.delete_count()), (1, 1));
        assert!(!path.exists());
    }

    #[test]
    fn bulk_distinct_paths_and_coalesced_updates_flush_in_order() {
        let (dir, w) = writer(Duration::from_secs(60));
        let count = 250usize;
        for i in 0..count {
            let p = dir.path().join(format!("item-{i:04}.json"));
            w.write(p.clone(), move || Ok(format!("first-{i}").into_bytes()));
            w.write(p, move || Ok(format!("final-{i}").into_bytes()));
        }
        assert!(w.flush(Duration::from_secs(10)));
        assert_eq!(w.write_count(), count as u64);
        assert_eq!(
            std::fs::read(dir.path().join("item-0000.json")).unwrap(),
            b"final-0"
        );
        assert_eq!(
            std::fs::read(dir.path().join("item-0249.json")).unwrap(),
            b"final-249"
        );
    }
}
