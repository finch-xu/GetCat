//! Runtime scheduler state for automatic HTTP request and folder runs.
//!
//! All persistence goes through `Store::write_schedules`; scheduling checks wall-clock time
//! (`now_ms()`) every `<= 15s` so OS sleep/wake never skips due tasks silently. When no tasks
//! are enabled, the scheduler tick task is dropped (zero idle wakeups).

use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use getcat_core::cookies::{GLOBAL_SCOPE, SharedJar};
use getcat_core::folders::Collections;
use getcat_core::folders::effective::compose_with_globals;
use getcat_core::http::{self, HttpResponse};
use getcat_core::model::{
    HistoryEntry, HistoryResponse, KeyValue, RequestKind, RequestSettings, SavedRequest, Ulid,
    VariableSets, now_ms,
};
use getcat_core::ops::{self, OpOutcome};
use getcat_core::pipeline;
use getcat_core::runner::{self, RunEnv, RunEvent, RunOptions};
use getcat_core::schedule::{ScheduleRunRecord, ScheduleTarget, ScheduledTask, next_run_after};
use getcat_core::script;
use gpui_kit::{App, Context, EventEmitter, Task};
use gpui_tokio::Tokio;
use tokio::sync::mpsc;

use crate::bridge;
use crate::state::workspaces::WorkspaceToken;
use crate::state::{collections, oauth, settings, store::store, variables, workspaces};

/// Maximum number of scheduled tasks allowed to execute concurrently.
const MAX_CONCURRENT_SCHEDULES: usize = 3;
/// Maximum sleep chunk for wall-clock polling so OS sleep/wake is detected promptly.
const MAX_TICK_SLEEP: Duration = Duration::from_secs(15);
/// Finer polling interval when a scheduled task is less than a minute away.
const NEAR_TICK_SLEEP: Duration = Duration::from_secs(1);

/// Live execution state for an in-flight scheduled task.
#[derive(Debug, Clone)]
pub struct ActiveScheduleRun {
    pub started: Instant,
    pub done: usize,
    pub total: usize,
    pub current_item: Option<String>,
    pub cancel: Arc<AtomicBool>,
}

/// Progress updates pushed from background folder runs back to the UI thread.
enum RunProgress {
    Started {
        done: usize,
        total: usize,
        name: String,
    },
    Finished {
        done: usize,
        total: usize,
    },
}

/// Outcome emitted to `Workspace` so history, optional variable commits, and failure toasts stay
/// centralized on the main thread.
#[derive(Debug, Clone)]
pub enum SchedulesEvent {
    Changed,
    RunCompleted {
        workspace_token: WorkspaceToken,
        task_id: Ulid,
        task_name: String,
        record: Box<ScheduleRunRecord>,
        history_entries: Vec<HistoryEntry>,
        history_bodies: Vec<(Ulid, Vec<u8>)>,
        var_updates: Option<Box<(VariableSets, VariableSets)>>,
        notify_failure: bool,
    },
}

/// Snapshot passed into the tokio execution task.
struct ExecutionSnapshot {
    task: ScheduledTask,
    collections: Collections,
    saved: Vec<SavedRequest>,
    sets: VariableSets,
    global_headers: Vec<KeyValue>,
    request_settings: RequestSettings,
    save_responses: bool,
    max_body_bytes: usize,
    tokens: Option<getcat_core::auth::oauth2::TokenStore>,
    cancel: Arc<AtomicBool>,
}

struct ExecutionOutcome {
    record: ScheduleRunRecord,
    history_entries: Vec<HistoryEntry>,
    history_bodies: Vec<(Ulid, Vec<u8>)>,
    var_updates: Option<VariableSets>,
}

/// Entity owning all persisted scheduled tasks, next-fire timestamps, active runs, and the
/// background scheduler loop.
pub struct SchedulesState {
    tasks: Vec<ScheduledTask>,
    saved: Rc<Vec<SavedRequest>>,
    next_runs: HashMap<Ulid, i64>,
    active: HashMap<Ulid, ActiveScheduleRun>,
    pub selected: Option<Ulid>,
    /// Optional pre-filled target when opened from a collection tree context menu.
    pub pending_new_target: Option<ScheduleTarget>,
    tick_task: Option<Task<()>>,
    run_tasks: HashMap<Ulid, Task<()>>,
}

impl EventEmitter<SchedulesEvent> for SchedulesState {}

impl Default for SchedulesState {
    fn default() -> Self {
        Self {
            tasks: Vec::new(),
            saved: Rc::new(Vec::new()),
            next_runs: HashMap::new(),
            active: HashMap::new(),
            selected: None,
            pending_new_target: None,
            tick_task: None,
            run_tasks: HashMap::new(),
        }
    }
}

fn local_tz() -> jiff::tz::TimeZone {
    jiff::tz::TimeZone::system()
}

impl SchedulesState {
    pub fn from_loaded(
        tasks: Vec<ScheduledTask>,
        saved: Rc<Vec<SavedRequest>>,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut this = Self {
            tasks,
            saved,
            ..Default::default()
        };
        this.recompute_next_runs(now_ms());
        this.sync_ticker(cx);
        this
    }

    pub fn reload(
        &mut self,
        tasks: Vec<ScheduledTask>,
        saved: Rc<Vec<SavedRequest>>,
        cx: &mut Context<Self>,
    ) {
        self.stop_all_active();
        self.tasks = tasks;
        self.saved = saved;
        self.selected = self
            .selected
            .filter(|id| self.tasks.iter().any(|t| t.id == *id));
        self.recompute_next_runs(now_ms());
        self.sync_ticker(cx);
        cx.emit(SchedulesEvent::Changed);
        cx.notify();
    }

    pub fn set_saved(&mut self, saved: Rc<Vec<SavedRequest>>) {
        self.saved = saved;
    }

    pub fn saved(&self) -> &[SavedRequest] {
        &self.saved
    }

    pub fn tasks(&self) -> &[ScheduledTask] {
        &self.tasks
    }

    pub fn task(&self, id: Ulid) -> Option<&ScheduledTask> {
        self.tasks.iter().find(|t| t.id == id)
    }

    pub fn next_run(&self, id: Ulid) -> Option<i64> {
        self.next_runs.get(&id).copied()
    }

    pub fn active_run(&self, id: Ulid) -> Option<&ActiveScheduleRun> {
        self.active.get(&id)
    }

    pub fn is_executing(&self, id: Ulid) -> bool {
        self.active.contains_key(&id)
    }

    pub fn enabled_count(&self) -> usize {
        self.tasks.iter().filter(|t| t.enabled).count()
    }

    pub fn has_recent_failure(&self) -> bool {
        self.tasks
            .iter()
            .filter(|t| t.enabled)
            .any(|t| t.last_run().is_some_and(|r| !r.succeeded))
    }

    pub fn create_task(&mut self, task: ScheduledTask, cx: &mut Context<Self>) -> Ulid {
        let id = task.id;
        self.tasks.push(task);
        self.selected = Some(id);
        self.pending_new_target = None;
        self.after_mutate(cx);
        id
    }

    pub fn update_task(&mut self, updated: ScheduledTask, cx: &mut Context<Self>) {
        if let Some(slot) = self.tasks.iter_mut().find(|t| t.id == updated.id) {
            // Preserve runtime history and run counter when editing config fields.
            let mut next = updated;
            next.recent_runs = std::mem::take(&mut slot.recent_runs);
            next.run_count = slot.run_count;
            next.last_run_at_ms = slot.last_run_at_ms;
            *slot = next;
            self.after_mutate(cx);
        }
    }

    pub fn delete_task(&mut self, id: Ulid, cx: &mut Context<Self>) {
        self.cancel_run(id);
        self.tasks.retain(|t| t.id != id);
        if self.selected == Some(id) {
            self.selected = None;
        }
        self.after_mutate(cx);
    }

    pub fn set_enabled(&mut self, id: Ulid, enabled: bool, cx: &mut Context<Self>) {
        let Some(task) = self.tasks.iter_mut().find(|t| t.id == id) else {
            return;
        };
        if task.enabled == enabled {
            return;
        }
        task.enabled = enabled;
        if !enabled {
            self.cancel_run(id);
        }
        self.after_mutate(cx);
    }

    /// Pauses every enabled task and cancels any in-flight scheduled execution.
    /// Returns the IDs of tasks that were previously enabled so callers can offer Undo.
    pub fn pause_all_enabled(&mut self, cx: &mut Context<Self>) -> Vec<Ulid> {
        let mut paused = Vec::new();
        for task in &mut self.tasks {
            if task.enabled {
                task.enabled = false;
                paused.push(task.id);
            }
        }
        let had_active = !self.active.is_empty();
        self.stop_all_active();
        if !paused.is_empty() || had_active {
            self.after_mutate(cx);
        }
        paused
    }

    /// Re-enables the given tasks (used for Undo after "Stop all").
    pub fn resume_many(&mut self, ids: &[Ulid], cx: &mut Context<Self>) {
        let mut changed = false;
        for task in &mut self.tasks {
            if ids.contains(&task.id) && !task.enabled {
                task.enabled = true;
                changed = true;
            }
        }
        if changed {
            self.after_mutate(cx);
        }
    }

    pub fn cancel_run(&mut self, id: Ulid) {
        if let Some(active) = self.active.remove(&id) {
            active.cancel.store(true, Ordering::Relaxed);
        }
        self.run_tasks.remove(&id);
    }

    fn stop_all_active(&mut self) {
        for (_, active) in self.active.drain() {
            active.cancel.store(true, Ordering::Relaxed);
        }
        self.run_tasks.clear();
    }

    /// Cancels in-flight scheduled executions and suspends the ticker for a workspace hot-switch
    /// without disabling any task's `enabled` flag or persisting paused state to disk.
    pub fn stop_for_workspace_switch(&mut self, cx: &mut Context<Self>) {
        self.tick_task = None;
        let had_active = !self.active.is_empty();
        self.stop_all_active();
        if had_active {
            cx.emit(SchedulesEvent::Changed);
            cx.notify();
        }
    }

    /// Triggers an immediate execution for `id` (ignores `enabled`, prevents per-task overlap).
    pub fn run_now(&mut self, id: Ulid, cx: &mut Context<Self>) {
        if workspaces::is_switching(cx) || self.active.contains_key(&id) {
            return;
        }
        let Some(task) = self.tasks.iter().find(|t| t.id == id).cloned() else {
            return;
        };
        self.dispatch_task(task, cx);
    }

    fn after_mutate(&mut self, cx: &mut Context<Self>) {
        self.recompute_next_runs(now_ms());
        self.persist(cx);
        self.sync_ticker(cx);
        cx.emit(SchedulesEvent::Changed);
        cx.notify();
    }

    fn persist(&self, cx: &App) {
        if let Some(store) = store(cx) {
            store.write_schedules(self.tasks.clone());
        }
    }

    fn recompute_next_runs(&mut self, now: i64) {
        let tz = local_tz();
        self.next_runs.clear();
        for task in &self.tasks {
            if let Some(next) = next_run_after(task, now, &tz) {
                self.next_runs.insert(task.id, next);
            }
        }
    }

    fn sync_ticker(&mut self, cx: &mut Context<Self>) {
        if self.next_runs.is_empty() {
            self.tick_task = None;
            return;
        }
        if self.tick_task.is_some() {
            return;
        }
        self.tick_task = Some(cx.spawn(async move |this, cx| {
            loop {
                let wait = this
                    .read_with(cx, |this, _| this.next_wait(now_ms()))
                    .unwrap_or(None);
                let Some(wait) = wait else {
                    let _ = this.update(cx, |this, _| {
                        this.tick_task = None;
                    });
                    break;
                };
                cx.background_executor().timer(wait).await;
                let keep = this
                    .update(cx, |this, cx| {
                        this.check_due(now_ms(), cx);
                        !this.next_runs.is_empty()
                    })
                    .unwrap_or(false);
                if !keep {
                    let _ = this.update(cx, |this, _| {
                        this.tick_task = None;
                    });
                    break;
                }
            }
        }));
    }

    fn next_wait(&self, now: i64) -> Option<Duration> {
        let earliest = self.next_runs.values().copied().min()?;
        let delta_ms = earliest.saturating_sub(now);
        if delta_ms <= 0 {
            return Some(Duration::from_millis(200));
        }
        let delta = Duration::from_millis(delta_ms as u64);
        if delta <= Duration::from_secs(60) {
            Some(delta.min(NEAR_TICK_SLEEP))
        } else {
            Some(delta.min(MAX_TICK_SLEEP))
        }
    }

    fn check_due(&mut self, now: i64, cx: &mut Context<Self>) {
        if workspaces::is_switching(cx) {
            return;
        }
        let tz = local_tz();
        let mut due_ids: Vec<Ulid> = self
            .next_runs
            .iter()
            .filter_map(|(id, at)| (*at <= now).then_some(*id))
            .collect();
        due_ids.sort_by_key(|id| self.next_runs.get(id).copied().unwrap_or(i64::MAX));

        for id in due_ids {
            if self.active.len() >= MAX_CONCURRENT_SCHEDULES {
                break;
            }
            if self.active.contains_key(&id) {
                // Skip overlapping trigger while previous execution is still in flight.
                if let Some(task) = self.tasks.iter().find(|t| t.id == id) {
                    if let Some(next) = next_run_after(task, now.saturating_add(1000), &tz) {
                        self.next_runs.insert(id, next);
                    } else {
                        self.next_runs.remove(&id);
                    }
                }
                continue;
            }
            let Some(task) = self.tasks.iter().find(|t| t.id == id && t.enabled).cloned() else {
                self.next_runs.remove(&id);
                continue;
            };
            // Advance schedule optimistically before async dispatch so it won't double-fire.
            if let Some(next) = next_run_after(&task, now.saturating_add(1000), &tz) {
                self.next_runs.insert(id, next);
            } else {
                self.next_runs.remove(&id);
            }
            self.dispatch_task(task, cx);
        }
    }

    fn dispatch_task(&mut self, task: ScheduledTask, cx: &mut Context<Self>) {
        if workspaces::is_switching(cx) {
            return;
        }
        let run_token = workspaces::current_token(cx);
        let task_id = task.id;
        let cancel = Arc::new(AtomicBool::new(false));
        let collections = collections::collections(cx).clone();
        let saved = self.saved.as_ref().clone();
        let base_sets = variables::variables(cx).clone();
        let mut sets = base_sets.clone();
        sets.active_environment = task.environment_id;
        let global_headers = workspaces::global_headers(cx).to_vec();
        let request_settings = workspaces::effective_request_settings(cx);
        let hist = settings::current(cx).history.clamped();
        let save_responses = hist.save_responses;
        let max_body_bytes = (hist.max_body_kb as usize) * 1024;
        let tokens = oauth::tokens(cx);

        self.active.insert(
            task_id,
            ActiveScheduleRun {
                started: Instant::now(),
                done: 0,
                total: usize::from(matches!(task.target, ScheduleTarget::Request { .. })),
                current_item: None,
                cancel: cancel.clone(),
            },
        );
        cx.emit(SchedulesEvent::Changed);
        cx.notify();

        let (progress_tx, mut progress_rx) = mpsc::channel::<RunProgress>(32);
        let snapshot = ExecutionSnapshot {
            task: task.clone(),
            collections,
            saved,
            sets,
            global_headers,
            request_settings,
            save_responses,
            max_body_bytes,
            tokens,
            cancel,
        };

        let bg = Tokio::spawn_result(cx, async move {
            Ok(execute_snapshot(snapshot, progress_tx).await)
        });

        let task_handle = cx.spawn(async move |this, cx| {
            // Drain progress updates until `progress_tx` drops at the end of `execute_snapshot`.
            while let Some(msg) = progress_rx.recv().await {
                let alive = this.update(cx, |this, cx| {
                    if !workspaces::is_token_current(cx, run_token) {
                        return false;
                    }
                    if let Some(active) = this.active.get_mut(&task_id) {
                        match msg {
                            RunProgress::Started { done, total, name } => {
                                active.done = done;
                                active.total = total;
                                active.current_item = Some(name);
                            }
                            RunProgress::Finished { done, total } => {
                                active.done = done;
                                active.total = total;
                            }
                        }
                        cx.emit(SchedulesEvent::Changed);
                        cx.notify();
                    }
                    true
                });
                if !matches!(alive, Ok(true)) {
                    return;
                }
            }

            let result = bg.await;
            let outcome = match result {
                Ok(outcome) => outcome,
                Err(err) => ExecutionOutcome {
                    record: ScheduleRunRecord {
                        id: Ulid::generate(),
                        started_at_ms: now_ms(),
                        finished_at_ms: now_ms(),
                        duration_ms: 0,
                        succeeded: false,
                        status: None,
                        passed: 0,
                        failed: 1,
                        error: Some(err.to_string()),
                        history_id: None,
                    },
                    history_entries: Vec::new(),
                    history_bodies: Vec::new(),
                    var_updates: None,
                },
            };

            let _ = this.update(cx, |this, cx| {
                if !workspaces::is_token_current(cx, run_token) {
                    return;
                }
                this.active.remove(&task_id);
                this.run_tasks.remove(&task_id);
                let (task_name, notify_failure, persist_vars) =
                    if let Some(task) = this.tasks.iter_mut().find(|t| t.id == task_id) {
                        task.record_run(outcome.record.clone());
                        (
                            task.name.clone(),
                            task.notify_on_failure && !outcome.record.succeeded,
                            task.persist_var_changes,
                        )
                    } else {
                        (String::new(), false, false)
                    };
                this.recompute_next_runs(now_ms());
                this.persist(cx);
                this.sync_ticker(cx);
                let var_updates = if persist_vars {
                    outcome
                        .var_updates
                        .map(|after| Box::new((base_sets, after)))
                } else {
                    None
                };
                cx.emit(SchedulesEvent::RunCompleted {
                    workspace_token: run_token,
                    task_id,
                    task_name,
                    record: Box::new(outcome.record),
                    history_entries: outcome.history_entries,
                    history_bodies: outcome.history_bodies,
                    var_updates,
                    notify_failure,
                });
                cx.emit(SchedulesEvent::Changed);
                cx.notify();
            });
        });

        self.run_tasks.insert(task_id, task_handle);
    }
}

async fn execute_snapshot(
    mut snap: ExecutionSnapshot,
    progress_tx: mpsc::Sender<RunProgress>,
) -> ExecutionOutcome {
    let started_at_ms = now_ms();
    let started = Instant::now();
    let original_env = snap.sets.active_environment;
    let env_name = snap.sets.active_env().map(|e| e.name.clone());

    let scope = snap
        .sets
        .active_environment
        .map(|id| id.to_string())
        .unwrap_or_else(|| GLOBAL_SCOPE.to_string());
    let jar = SharedJar::default();
    jar.set_scope(&scope);
    let clients = bridge::build_clients(&snap.request_settings, &snap.sets, Some(&jar));

    match snap.task.target {
        ScheduleTarget::Request { saved_id } => {
            let Some(saved) = snap.saved.iter().find(|r| r.id == saved_id).cloned() else {
                return ExecutionOutcome {
                    record: ScheduleRunRecord {
                        id: Ulid::generate(),
                        started_at_ms,
                        finished_at_ms: now_ms(),
                        duration_ms: started.elapsed().as_millis() as u64,
                        succeeded: false,
                        status: None,
                        passed: 0,
                        failed: 1,
                        error: Some("Target request no longer exists".to_string()),
                        history_id: None,
                    },
                    history_entries: Vec::new(),
                    history_bodies: Vec::new(),
                    var_updates: None,
                };
            };
            if saved.draft.kind != RequestKind::Http {
                return ExecutionOutcome {
                    record: ScheduleRunRecord {
                        id: Ulid::generate(),
                        started_at_ms,
                        finished_at_ms: now_ms(),
                        duration_ms: started.elapsed().as_millis() as u64,
                        succeeded: false,
                        status: None,
                        passed: 0,
                        failed: 1,
                        error: Some("Only HTTP requests are supported in schedules".to_string()),
                        history_id: None,
                    },
                    history_entries: Vec::new(),
                    history_bodies: Vec::new(),
                    var_updates: None,
                };
            }

            let chain = snap.collections.chain(saved.folder);
            let (effective, sources) = compose_with_globals(
                saved.draft.clone(),
                &snap.global_headers,
                &snap.collections.config_chain(saved.folder),
            );
            let pre_scripts = sources.effective_pre_scripts(&effective.pre_script);
            let post_scripts = sources.effective_post_scripts(&effective.post_script);
            let prepared = pipeline::prepare_send_with_scripts(
                effective,
                &pre_scripts,
                &snap.sets,
                &chain,
                original_env,
                &[],
                Some(snap.cancel.clone()),
            );
            let mut draft = prepared.resolved.draft;
            let post_ops = std::mem::take(&mut draft.post_ops);
            let mut var_updates = None;

            if let Some(err) = prepared.pre_script_error {
                let hist_id = Ulid::generate();
                let entry = HistoryEntry {
                    id: hist_id,
                    timestamp: now_ms(),
                    draft: saved.draft,
                    status: None,
                    duration_ms: started.elapsed().as_millis() as u64,
                    body_len: None,
                    error: Some(err.clone()),
                    folder: saved.folder,
                    response: None,
                    saved_id: Some(saved.id),
                    saved_name: Some(saved.name),
                    env_id: original_env,
                    env_name,
                    is_sse: false,
                    schedule_id: Some(snap.task.id),
                    schedule_name: Some(snap.task.name),
                    status_label: None,
                    detail: None,
                };
                return ExecutionOutcome {
                    record: ScheduleRunRecord {
                        id: Ulid::generate(),
                        started_at_ms,
                        finished_at_ms: now_ms(),
                        duration_ms: started.elapsed().as_millis() as u64,
                        succeeded: false,
                        status: None,
                        passed: 0,
                        failed: 1,
                        error: Some(err),
                        history_id: Some(hist_id),
                    },
                    history_entries: vec![entry],
                    history_bodies: Vec::new(),
                    var_updates: None,
                };
            }

            let mut req = match http::prepare(&draft) {
                Ok(r) => r,
                Err(e) => {
                    let err = e.to_string();
                    let hist_id = Ulid::generate();
                    let entry = HistoryEntry {
                        id: hist_id,
                        timestamp: now_ms(),
                        draft: saved.draft,
                        status: None,
                        duration_ms: started.elapsed().as_millis() as u64,
                        body_len: None,
                        error: Some(err.clone()),
                        folder: saved.folder,
                        response: None,
                        saved_id: Some(saved.id),
                        saved_name: Some(saved.name),
                        env_id: original_env,
                        env_name,
                        is_sse: false,
                        schedule_id: Some(snap.task.id),
                        schedule_name: Some(snap.task.name),
                        status_label: None,
                        detail: None,
                    };
                    return ExecutionOutcome {
                        record: ScheduleRunRecord {
                            id: Ulid::generate(),
                            started_at_ms,
                            finished_at_ms: now_ms(),
                            duration_ms: started.elapsed().as_millis() as u64,
                            succeeded: false,
                            status: None,
                            passed: 0,
                            failed: 1,
                            error: Some(err),
                            history_id: Some(hist_id),
                        },
                        history_entries: vec![entry],
                        history_bodies: Vec::new(),
                        var_updates: None,
                    };
                }
            };
            if let Some(next) = prepared.next {
                snap.sets = next;
                var_updates = Some(snap.sets.clone());
            }
            req.tokens = snap.tokens.clone();
            let client = match clients.select(&req.url) {
                Ok(c) => c.get(draft.options.client_key()),
                Err(e) => {
                    let err = e.to_string();
                    let hist_id = Ulid::generate();
                    let entry = HistoryEntry {
                        id: hist_id,
                        timestamp: now_ms(),
                        draft: saved.draft,
                        status: None,
                        duration_ms: started.elapsed().as_millis() as u64,
                        body_len: None,
                        error: Some(err.clone()),
                        folder: saved.folder,
                        response: None,
                        saved_id: Some(saved.id),
                        saved_name: Some(saved.name),
                        env_id: original_env,
                        env_name,
                        is_sse: false,
                        schedule_id: Some(snap.task.id),
                        schedule_name: Some(snap.task.name),
                        status_label: None,
                        detail: None,
                    };
                    return ExecutionOutcome {
                        record: ScheduleRunRecord {
                            id: Ulid::generate(),
                            started_at_ms,
                            finished_at_ms: now_ms(),
                            duration_ms: started.elapsed().as_millis() as u64,
                            succeeded: false,
                            status: None,
                            passed: 0,
                            failed: 1,
                            error: Some(err),
                            history_id: Some(hist_id),
                        },
                        history_entries: vec![entry],
                        history_bodies: Vec::new(),
                        var_updates: None,
                    };
                }
            };

            let _ = progress_tx.try_send(RunProgress::Started {
                done: 0,
                total: 1,
                name: saved.name.clone(),
            });
            let result = http::execute(&client, req, None).await;
            let duration_ms = started.elapsed().as_millis() as u64;
            let hist_id = Ulid::generate();
            match result {
                Ok(HttpResponse { meta, body }) => {
                    let mut report = if post_ops.iter().any(|o| o.enabled) {
                        ops::run_post_ops(&post_ops, &meta, body.memory())
                    } else {
                        ops::PostReport::default()
                    };
                    if !post_scripts.is_empty() {
                        let script_report = script::run_post_scripts(
                            &post_scripts,
                            &meta,
                            body.memory(),
                            &snap.sets,
                            &chain,
                            original_env,
                            &[],
                            Some(snap.cancel.clone()),
                        );
                        report.script_outcomes = script_report.outcomes;
                        report.script_mutations = script_report.mutations;
                    }
                    let extracted =
                        !report.extracted.is_empty() || !report.script_mutations.is_empty();
                    ops::apply_extracted(&mut report, &mut snap.sets, &chain);
                    if extracted {
                        var_updates = Some(snap.sets.clone());
                    }

                    let ops_failed = report
                        .results
                        .iter()
                        .any(|(_, o)| matches!(o, OpOutcome::Failed(_)));
                    let scripts_failed = report
                        .script_outcomes
                        .iter()
                        .any(|s| s.error.is_some() || s.failed_tests() > 0);
                    let succeeded = !ops_failed && !scripts_failed && meta.status < 400;

                    let mut history_bodies = Vec::new();
                    let response = snap.save_responses.then(|| {
                        let bytes = body.head(snap.max_body_bytes);
                        let truncated = (bytes.len() as u64) < body.len();
                        let body_file = !bytes.is_empty();
                        if body_file {
                            history_bodies.push((hist_id, bytes.to_vec()));
                        }
                        HistoryResponse {
                            headers: meta.headers.clone(),
                            content_type: meta.content_type.clone(),
                            body_file,
                            truncated,
                        }
                    });
                    let entry = HistoryEntry {
                        id: hist_id,
                        timestamp: now_ms(),
                        draft: saved.draft,
                        status: Some(meta.status),
                        duration_ms,
                        body_len: Some(meta.body_len),
                        error: None,
                        folder: saved.folder,
                        response,
                        saved_id: Some(saved.id),
                        saved_name: Some(saved.name),
                        env_id: original_env,
                        env_name,
                        is_sse: false,
                        schedule_id: Some(snap.task.id),
                        schedule_name: Some(snap.task.name),
                        status_label: None,
                        detail: None,
                    };
                    ExecutionOutcome {
                        record: ScheduleRunRecord {
                            id: Ulid::generate(),
                            started_at_ms,
                            finished_at_ms: now_ms(),
                            duration_ms,
                            succeeded,
                            status: Some(meta.status),
                            passed: usize::from(succeeded),
                            failed: usize::from(!succeeded),
                            error: if succeeded {
                                None
                            } else {
                                Some(format!("HTTP {}", meta.status))
                            },
                            history_id: Some(hist_id),
                        },
                        history_entries: vec![entry],
                        history_bodies,
                        var_updates,
                    }
                }
                Err(e) => {
                    let err = e.to_string();
                    let entry = HistoryEntry {
                        id: hist_id,
                        timestamp: now_ms(),
                        draft: saved.draft,
                        status: None,
                        duration_ms,
                        body_len: None,
                        error: Some(err.clone()),
                        folder: saved.folder,
                        response: None,
                        saved_id: Some(saved.id),
                        saved_name: Some(saved.name),
                        env_id: original_env,
                        env_name,
                        is_sse: false,
                        schedule_id: Some(snap.task.id),
                        schedule_name: Some(snap.task.name),
                        status_label: None,
                        detail: None,
                    };
                    ExecutionOutcome {
                        record: ScheduleRunRecord {
                            id: Ulid::generate(),
                            started_at_ms,
                            finished_at_ms: now_ms(),
                            duration_ms,
                            succeeded: false,
                            status: None,
                            passed: 0,
                            failed: 1,
                            error: Some(err),
                            history_id: Some(hist_id),
                        },
                        history_entries: vec![entry],
                        history_bodies: Vec::new(),
                        var_updates: None,
                    }
                }
            }
        }
        ScheduleTarget::Folder { folder_id } => {
            let items = runner::plan_folder(&snap.collections, &snap.saved, folder_id);
            let total = items.len();
            if total == 0 {
                return ExecutionOutcome {
                    record: ScheduleRunRecord {
                        id: Ulid::generate(),
                        started_at_ms,
                        finished_at_ms: now_ms(),
                        duration_ms: started.elapsed().as_millis() as u64,
                        succeeded: true,
                        status: None,
                        passed: 0,
                        failed: 0,
                        error: None,
                        history_id: None,
                    },
                    history_entries: Vec::new(),
                    history_bodies: Vec::new(),
                    var_updates: None,
                };
            }
            let opts = RunOptions::default();
            let mut env = RunEnv {
                collections: snap.collections,
                sets: snap.sets,
                global_headers: snap.global_headers,
                clients,
                tokens: snap.tokens,
            };
            let mut done = 0usize;
            let summary = runner::run(&items, &opts, &mut env, &snap.cancel, |ev| match ev {
                RunEvent::Started { index, .. } => {
                    if let Some(item) = items.get(index) {
                        let _ = progress_tx.try_send(RunProgress::Started {
                            done,
                            total,
                            name: item.name.clone(),
                        });
                    }
                }
                RunEvent::Finished(_) => {
                    done += 1;
                    let _ = progress_tx.try_send(RunProgress::Finished { done, total });
                }
            })
            .await;

            let mut entries = Vec::with_capacity(summary.results.len());
            let mut first_history_id = None;
            for res in &summary.results {
                let hist_id = Ulid::generate();
                if first_history_id.is_none() {
                    first_history_id = Some(hist_id);
                }
                let draft = items
                    .iter()
                    .find(|i| i.id == res.id)
                    .map(|i| i.draft.clone())
                    .unwrap_or_default();
                let folder = items.iter().find(|i| i.id == res.id).and_then(|i| i.folder);
                entries.push(HistoryEntry {
                    id: hist_id,
                    timestamp: now_ms(),
                    draft,
                    status: res.status,
                    duration_ms: res.duration_ms,
                    body_len: res.body_len,
                    error: res.error.clone(),
                    folder,
                    response: None,
                    saved_id: Some(res.id),
                    saved_name: Some(res.name.clone()),
                    env_id: original_env,
                    env_name: env_name.clone(),
                    is_sse: false,
                    schedule_id: Some(snap.task.id),
                    schedule_name: Some(snap.task.name.clone()),
                    status_label: None,
                    detail: None,
                });
            }

            let passed = summary.passed();
            let failed = summary.failed();
            let succeeded = failed == 0 && !summary.cancelled;
            let error = if summary.cancelled {
                Some("Cancelled".to_string())
            } else if failed > 0 {
                summary
                    .results
                    .iter()
                    .find_map(|r| r.error.clone())
                    .or_else(|| Some(format!("{failed} request(s) failed")))
            } else {
                None
            };
            ExecutionOutcome {
                record: ScheduleRunRecord {
                    id: Ulid::generate(),
                    started_at_ms,
                    finished_at_ms: now_ms(),
                    duration_ms: summary.duration_ms,
                    succeeded,
                    status: summary.results.last().and_then(|r| r.status),
                    passed,
                    failed,
                    error,
                    history_id: first_history_id,
                },
                history_entries: entries,
                history_bodies: Vec::new(),
                var_updates: Some(env.sets),
            }
        }
    }
}
