//! 集合运行器状态：所选文件夹、请求列表（会话内的勾选与顺序）、选项、数据文件、运行进度与结果。
//! 真正的循环在 core（`runner::run`），这里只负责快照上下文、把事件搬回主线程、决定要不要写回变量。

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use getcat_core::cookies::{self as core_cookies, CookieRecord, GLOBAL_SCOPE, SharedJar};
use getcat_core::model::{SavedRequest, Ulid, Variable, VariableSets};
use getcat_core::runner::loadtest::{self, LoadTestOptions, LoadTestSummary};
use getcat_core::runner::{
    self, RequestResult, RunEnv, RunEvent, RunItem, RunOptions, RunSummary, merge_variable_changes,
};
use gpui_kit::{AppContext as _, Context, EventEmitter, Task};
use gpui_tokio::Tokio;
use tokio::sync::mpsc;

use crate::bridge;
use crate::state::workspaces::WorkspaceToken;
use crate::state::{collections, cookies, oauth, variables, workspaces};

/// 数据文件上限：再大就不是"测试数据"了，读进内存、逐行建变量表也不划算。
pub const DATA_FILE_MAX_BYTES: u64 = 10 * 1024 * 1024;
/// 迭代次数上限（界面输入框也按它夹）。
pub const MAX_ITERATIONS: u32 = 10_000;
/// 请求间隔上限（毫秒）。
pub const MAX_DELAY_MS: u64 = 600_000;
/// Max concurrent workers allowed in Load Test mode.
pub const MAX_LOAD_CONCURRENCY: u32 = 256;
/// Max duration in seconds allowed in Load Test mode.
pub const MAX_LOAD_DURATION_SECS: u64 = 3600;
/// Max total requests allowed in Load Test mode.
pub const MAX_LOAD_TOTAL_REQUESTS: u64 = 1_000_000;

/// Execution mode of the collection runner drawer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RunnerMode {
    #[default]
    Functional,
    LoadTest,
}

/// Stop condition for Load Test mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LoadStopMode {
    #[default]
    Duration,
    TotalRequests,
}

#[derive(Debug, Clone)]
pub struct RunnerRow {
    pub item: RunItem,
    pub enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunPhase {
    Idle,
    Running { done: usize, total: usize },
    Done,
}

#[derive(Debug, Clone)]
pub struct DataFile {
    pub path: PathBuf,
    pub rows: Vec<Vec<Variable>>,
}

impl DataFile {
    pub fn name(&self) -> String {
        self.path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default()
    }
}

/// 运行自己的 cookie 罐：作用域固定在开始运行时的环境，中途切环境不影响这次运行。
/// `synced` 是上次合并回应用罐时的内容，用来算增量。
struct RunCookies {
    jar: SharedJar,
    scope: String,
    synced: Vec<CookieRecord>,
    synced_revision: u64,
}

/// 运行结束（正常结束、取消或出错）时发出，界面据此刷新或提示。
#[derive(Debug, Clone)]
pub struct RunFinished;

pub struct RunnerState {
    pub mode: RunnerMode,
    pub folder: Option<Ulid>,
    pub rows: Vec<RunnerRow>,
    /// WebSocket / MCP requests in the folder that the runner leaves out.
    pub skipped_non_http: usize,
    pub iterations: u32,
    pub delay_ms: u64,
    pub stop_on_failure: bool,
    /// 运行中前置 / 提取写的变量是否在结束时合并回全局（默认不改动用户数据）。
    pub keep_variables: bool,
    pub data: Option<DataFile>,
    pub data_error: Option<String>,
    /// True while a selected CSV/JSON data file is being read and parsed off the UI thread.
    pub data_loading: bool,
    data_load_gen: u64,
    data_load_task: Option<Task<()>>,
    /// Load test concurrency (`1..=MAX_LOAD_CONCURRENCY`).
    pub load_concurrency: u32,
    /// Load test stop condition (`Duration` vs `TotalRequests`).
    pub load_stop_mode: LoadStopMode,
    /// Load test wall-clock duration in seconds (when `load_stop_mode == Duration`).
    pub load_duration_secs: u64,
    /// Load test total request count (when `load_stop_mode == TotalRequests`).
    pub load_total_requests: u64,
    pub phase: RunPhase,
    results: Vec<Arc<RequestResult>>,
    pub summary: Option<RunSummary>,
    pub load_summary: Option<LoadTestSummary>,
    /// 后台运行本身出错（tokio 任务 panic 等）。
    pub error: Option<String>,
    /// Name of the request being sent right now (live progress for the sidebar).
    pub current_item: Option<String>,
    /// Zero-based iteration of that request.
    pub current_iteration: u32,
    iteration_count: u32,
    started: Option<Instant>,
    cancel: Arc<AtomicBool>,
    task: Option<Task<()>>,
    cookies: Option<RunCookies>,
    run_token: Option<WorkspaceToken>,
}

impl EventEmitter<RunFinished> for RunnerState {}

impl Default for RunnerState {
    fn default() -> Self {
        Self {
            mode: RunnerMode::default(),
            folder: None,
            rows: Vec::new(),
            skipped_non_http: 0,
            iterations: 1,
            delay_ms: 0,
            stop_on_failure: false,
            keep_variables: false,
            data: None,
            data_error: None,
            data_loading: false,
            data_load_gen: 0,
            data_load_task: None,
            load_concurrency: 10,
            load_stop_mode: LoadStopMode::default(),
            load_duration_secs: 10,
            load_total_requests: 100,
            phase: RunPhase::Idle,
            results: Vec::new(),
            summary: None,
            load_summary: None,
            error: None,
            current_item: None,
            current_iteration: 0,
            iteration_count: 1,
            started: None,
            cancel: Arc::new(AtomicBool::new(false)),
            task: None,
            cookies: None,
            run_token: None,
        }
    }
}

impl RunnerState {
    pub fn is_running(&self) -> bool {
        matches!(self.phase, RunPhase::Running { .. })
    }

    pub fn started_at(&self) -> Option<Instant> {
        self.started
    }

    pub fn iteration_count(&self) -> u32 {
        self.iteration_count
    }

    pub fn results(&self) -> &[Arc<RequestResult>] {
        match &self.summary {
            Some(summary) => &summary.results,
            None => &self.results,
        }
    }

    pub fn passed_count(&self) -> usize {
        self.results().iter().filter(|r| r.passed()).count()
    }

    pub fn failed_count(&self) -> usize {
        self.results().len() - self.passed_count()
    }

    pub fn set_mode(&mut self, mode: RunnerMode, cx: &mut Context<Self>) {
        if self.is_running() || self.mode == mode {
            return;
        }
        self.mode = mode;
        cx.notify();
    }

    pub fn set_load_stop_mode(&mut self, stop_mode: LoadStopMode, cx: &mut Context<Self>) {
        if self.is_running() || self.load_stop_mode == stop_mode {
            return;
        }
        self.load_stop_mode = stop_mode;
        cx.notify();
    }

    pub fn load_test_options(&self) -> LoadTestOptions {
        let concurrency = self.load_concurrency.clamp(1, MAX_LOAD_CONCURRENCY);
        match self.load_stop_mode {
            LoadStopMode::Duration => LoadTestOptions {
                concurrency,
                total_requests: None,
                duration: Some(Duration::from_secs(
                    self.load_duration_secs.clamp(1, MAX_LOAD_DURATION_SECS),
                )),
            },
            LoadStopMode::TotalRequests => LoadTestOptions {
                concurrency,
                total_requests: Some(self.load_total_requests.clamp(1, MAX_LOAD_TOTAL_REQUESTS)),
                duration: None,
            },
        }
    }

    pub fn has_exportable_report(&self) -> bool {
        if self.is_running() {
            return false;
        }
        match self.mode {
            RunnerMode::Functional => self.summary.is_some(),
            RunnerMode::LoadTest => self.load_summary.is_some(),
        }
    }

    /// 换文件夹：按侧栏顺序重建列表（全部勾选），清掉上次的结果。运行中不允许换。
    pub fn select_folder(&mut self, folder: Ulid, saved: &[SavedRequest], cx: &mut Context<Self>) {
        if self.is_running() {
            return;
        }
        if self.folder != Some(folder) {
            self.rows.clear();
            self.results.clear();
            self.summary = None;
            self.load_summary = None;
            self.error = None;
            self.phase = RunPhase::Idle;
        }
        self.folder = Some(folder);
        self.sync(saved, cx);
    }

    /// 与当前保存的请求对齐：保留用户调过的顺序和勾选，删掉已不存在的，新请求追加到末尾，草稿换成最新。
    pub fn sync(&mut self, saved: &[SavedRequest], cx: &mut Context<Self>) {
        let Some(folder) = self.folder else {
            return;
        };
        if collections::collections(cx).get(folder).is_none() {
            self.folder = None;
            self.rows.clear();
            cx.notify();
            return;
        }
        let mut fresh = runner::plan_folder(collections::collections(cx), saved, folder);
        self.skipped_non_http =
            runner::skipped_non_http(collections::collections(cx), saved, folder);
        let mut rows = Vec::with_capacity(fresh.len());
        for row in &self.rows {
            if let Some(ix) = fresh.iter().position(|i| i.id == row.item.id) {
                rows.push(RunnerRow {
                    item: fresh.remove(ix),
                    enabled: row.enabled,
                });
            }
        }
        rows.extend(fresh.into_iter().map(|item| RunnerRow {
            item,
            enabled: true,
        }));
        self.rows = rows;
        cx.notify();
    }

    pub fn toggle_row(&mut self, ix: usize, cx: &mut Context<Self>) {
        if self.is_running() {
            return;
        }
        if let Some(row) = self.rows.get_mut(ix) {
            row.enabled = !row.enabled;
            cx.notify();
        }
    }

    /// 上移（`up`）或下移一位；到头了什么都不做。
    pub fn move_row(&mut self, ix: usize, up: bool, cx: &mut Context<Self>) {
        if self.is_running() || ix >= self.rows.len() {
            return;
        }
        let target = if up {
            ix.checked_sub(1)
        } else {
            Some(ix + 1).filter(|t| *t < self.rows.len())
        };
        if let Some(target) = target {
            self.rows.swap(ix, target);
            cx.notify();
        }
    }

    pub fn set_all_enabled(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if self.is_running() {
            return;
        }
        for row in &mut self.rows {
            row.enabled = enabled;
        }
        cx.notify();
    }

    pub fn enabled_count(&self) -> usize {
        self.rows.iter().filter(|r| r.enabled).count()
    }

    /// Reads and parses a CSV/JSON data file on a background thread; stale reads from earlier
    /// selections or prior workspaces are discarded, and errors preserve any previously loaded
    /// data.
    pub fn load_data_file(&mut self, path: &Path, cx: &mut Context<Self>) {
        self.data_load_gen = self.data_load_gen.wrapping_add(1);
        let load_gen = self.data_load_gen;
        let token = workspaces::current_token(cx);
        let path_buf = path.to_path_buf();
        self.data_loading = true;
        self.data_error = None;
        self.data_load_task = Some(cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    read_data_file(&path_buf).map(|rows| DataFile {
                        path: path_buf,
                        rows,
                    })
                })
                .await;
            let _ = this.update(cx, |s, cx| {
                if s.data_load_gen != load_gen || !workspaces::is_token_current(cx, token) {
                    return;
                }
                s.data_loading = false;
                s.data_load_task = None;
                match result {
                    Ok(data) => {
                        s.data = Some(data);
                        s.data_error = None;
                    }
                    Err(e) => s.data_error = Some(e),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    pub fn clear_data(&mut self, cx: &mut Context<Self>) {
        self.data_load_gen = self.data_load_gen.wrapping_add(1);
        self.data_loading = false;
        self.data_load_task = None;
        self.data = None;
        self.data_error = None;
        cx.notify();
    }

    /// 本次运行的迭代次数（有数据文件时 = 行数）。
    pub fn planned_iterations(&self) -> u32 {
        match &self.data {
            Some(d) if !d.rows.is_empty() => u32::try_from(d.rows.len()).unwrap_or(u32::MAX),
            _ => self.iterations.clamp(1, MAX_ITERATIONS),
        }
    }

    fn options(&self) -> RunOptions {
        RunOptions {
            iterations: self.iterations.clamp(1, MAX_ITERATIONS),
            delay: Duration::from_millis(self.delay_ms.min(MAX_DELAY_MS)),
            stop_on_failure: self.stop_on_failure,
            data: self
                .data
                .as_ref()
                .map(|d| d.rows.clone())
                .unwrap_or_default(),
            ..Default::default()
        }
    }

    /// 快照集合、变量、client 与令牌，在 tokio 上跑；运行中改环境 / 变量不影响这次运行。
    pub fn start(&mut self, saved: &[SavedRequest], cx: &mut Context<Self>) {
        if self.is_running() || self.data_loading || workspaces::is_switching(cx) {
            return;
        }
        self.sync(saved, cx);
        let items: Vec<RunItem> = self
            .rows
            .iter()
            .filter(|r| r.enabled)
            .map(|r| r.item.clone())
            .collect();
        if items.is_empty() {
            return;
        }
        if self.mode == RunnerMode::LoadTest {
            self.start_load_test(items, cx);
            return;
        }
        let run_token = workspaces::current_token(cx);
        self.run_token = Some(run_token);
        let item_names: Vec<String> = items.iter().map(|i| i.name.clone()).collect();
        let opts = self.options();
        let base = variables::variables(cx).clone();
        let scope = base
            .active_environment
            .map(|id| id.to_string())
            .unwrap_or_else(|| GLOBAL_SCOPE.to_string());
        let jar = SharedJar::new(cookies::jar(cx).map(|j| j.snapshot()).unwrap_or_default());
        jar.set_scope(&scope);
        let req_settings = crate::state::workspaces::effective_request_settings(cx);
        let clients = bridge::build_clients(&req_settings, &base, Some(&jar));
        self.cookies = Some(RunCookies {
            synced: jar.list(&scope),
            synced_revision: jar.revision(),
            jar,
            scope,
        });
        let mut env = RunEnv {
            collections: collections::collections(cx).clone(),
            sets: base.clone(),
            global_headers: workspaces::global_headers(cx).to_vec(),
            clients,
            tokens: oauth::tokens(cx),
        };
        let cancel = Arc::new(AtomicBool::new(false));
        self.cancel = cancel.clone();
        self.iteration_count = opts.iteration_count();
        self.phase = RunPhase::Running {
            done: 0,
            total: items.len() * self.iteration_count as usize,
        };
        self.results.clear();
        self.summary = None;
        self.load_summary = None;
        self.error = None;
        self.started = Some(Instant::now());
        self.current_item = None;
        self.current_iteration = 0;

        let (tx, mut rx) = mpsc::unbounded_channel::<RunEvent>();
        let run = Tokio::spawn_result(cx, async move {
            let summary = runner::run(&items, &opts, &mut env, &cancel, move |event| {
                let _ = tx.send(event);
            })
            .await;
            Ok((summary, env.sets))
        });
        self.task = Some(cx.spawn(async move |this, cx| {
            while let Some(first) = rx.recv().await {
                let mut batch = vec![first];
                while let Ok(event) = rx.try_recv() {
                    batch.push(event);
                }
                let alive = this.update(cx, |s, cx| {
                    if !workspaces::is_token_current(cx, run_token)
                        || s.run_token != Some(run_token)
                    {
                        return false;
                    }
                    let mut any_finished = false;
                    for event in batch {
                        match event {
                            RunEvent::Started { iteration, index } => {
                                s.current_iteration = iteration;
                                s.current_item = item_names.get(index).cloned();
                            }
                            RunEvent::Finished(result) => {
                                any_finished = true;
                                s.results.push(result);
                                if let RunPhase::Running { done, .. } = &mut s.phase {
                                    *done += 1;
                                }
                            }
                        }
                    }
                    if any_finished {
                        s.sync_session_state(run_token, cx);
                    }
                    cx.notify();
                    true
                });
                if !matches!(alive, Ok(true)) {
                    return;
                }
            }
            let outcome = run.await;
            let _ = this.update(cx, |s, cx| s.finish(run_token, outcome, &base, cx));
        }));
        cx.notify();
    }

    fn start_load_test(&mut self, items: Vec<RunItem>, cx: &mut Context<Self>) {
        if workspaces::is_switching(cx) {
            return;
        }
        let run_token = workspaces::current_token(cx);
        self.run_token = Some(run_token);
        let opts = self.load_test_options();
        let base = variables::variables(cx).clone();
        let scope = base
            .active_environment
            .map(|id| id.to_string())
            .unwrap_or_else(|| GLOBAL_SCOPE.to_string());
        let jar = SharedJar::new(cookies::jar(cx).map(|j| j.snapshot()).unwrap_or_default());
        jar.set_scope(&scope);
        let req_settings = crate::state::workspaces::effective_request_settings(cx);
        let clients = bridge::build_clients(&req_settings, &base, Some(&jar));
        let env = RunEnv {
            collections: collections::collections(cx).clone(),
            sets: base,
            global_headers: workspaces::global_headers(cx).to_vec(),
            clients,
            tokens: oauth::tokens(cx),
        };
        let cancel = Arc::new(AtomicBool::new(false));
        self.cancel = cancel.clone();
        self.cookies = None;
        self.iteration_count = 1;
        self.phase = RunPhase::Running {
            done: 0,
            total: opts.total_requests.unwrap_or(0) as usize,
        };
        self.results.clear();
        self.summary = None;
        self.load_summary = None;
        self.error = None;
        self.started = Some(Instant::now());
        self.current_item = None;
        self.current_iteration = 0;

        let run = Tokio::spawn_result(cx, async move {
            Ok(loadtest::run_load_test(&items, &opts, &env, cancel).await?)
        });
        self.task = Some(cx.spawn(async move |this, cx| {
            let outcome = run.await;
            let _ = this.update(cx, |s, cx| {
                if !workspaces::is_token_current(cx, run_token) || s.run_token != Some(run_token) {
                    return;
                }
                match outcome {
                    Ok(summary) => s.load_summary = Some(summary),
                    Err(e) => s.error = Some(e.to_string()),
                }
                s.phase = RunPhase::Done;
                s.current_item = None;
                s.task = None;
                s.run_token = None;
                cx.emit(RunFinished);
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// Merges cookies received during a run back into the active workspace's jar and persists
    /// cookie/token changes only when `run_token` still owns the active workspace.
    pub(crate) fn sync_session_state(&mut self, run_token: WorkspaceToken, cx: &mut Context<Self>) {
        if !workspaces::is_token_current(cx, run_token) || self.run_token != Some(run_token) {
            return;
        }
        if let Some(run) = &mut self.cookies {
            let revision = run.jar.revision();
            if revision != run.synced_revision {
                run.synced_revision = revision;
                let after = run.jar.list(&run.scope);
                if after != run.synced
                    && let Some(app_jar) = cookies::jar(cx)
                {
                    core_cookies::apply_scope_changes(&app_jar, &run.scope, &run.synced, &after);
                    run.synced = after;
                }
            }
        }
        cookies::persist_if_changed(cx);
        oauth::persist_if_changed(cx);
    }

    pub(crate) fn finish(
        &mut self,
        run_token: WorkspaceToken,
        outcome: anyhow::Result<(RunSummary, VariableSets)>,
        base: &VariableSets,
        cx: &mut Context<Self>,
    ) {
        if !workspaces::is_token_current(cx, run_token) || self.run_token != Some(run_token) {
            return;
        }
        match outcome {
            Ok((summary, after)) => {
                // Cancelled runs do not write back variables: partial mutations are rarely desired.
                if self.keep_variables && !summary.cancelled {
                    variables::update(cx, |current| merge_variable_changes(base, &after, current));
                }
                self.results.clear();
                self.summary = Some(summary);
            }
            Err(e) => {
                self.error = Some(e.to_string());
                self.summary = Some(self.take_partial_summary(false));
            }
        }
        self.sync_session_state(run_token, cx);
        self.cookies = None;
        self.phase = RunPhase::Done;
        self.current_item = None;
        self.task = None;
        self.run_token = None;
        cx.emit(RunFinished);
        cx.notify();
    }

    fn take_partial_summary(&mut self, cancelled: bool) -> RunSummary {
        RunSummary {
            results: std::mem::take(&mut self.results),
            iterations: self.iteration_count,
            duration_ms: self
                .started
                .map(|t| t.elapsed().as_millis() as u64)
                .unwrap_or(0),
            cancelled,
            stopped: false,
        }
    }

    /// 立即停下：丢弃后台任务（在途请求随之中止），保留已完成的结果，不写回变量。
    pub fn stop(&mut self, cx: &mut Context<Self>) {
        if !self.is_running() {
            return;
        }
        self.cancel.store(true, Ordering::Relaxed);
        if self.mode == RunnerMode::LoadTest {
            // Let workers observe the cancel flag and finish cleanly with partial metrics.
            cx.notify();
            return;
        }
        self.task = None;
        // Cookies/tokens are real server state; settle them into the originating workspace only.
        if let Some(token) = self.run_token {
            self.sync_session_state(token, cx);
        }
        self.cookies = None;
        self.run_token = None;
        self.summary = Some(self.take_partial_summary(true));
        self.phase = RunPhase::Done;
        self.current_item = None;
        cx.emit(RunFinished);
        cx.notify();
    }

    /// Stops any in-flight functional or load-test run before switching away from the active
    /// workspace. Settles cookies into the outgoing workspace while its store is still active,
    /// aborts background tasks immediately, and suppresses cross-workspace notifications.
    pub fn stop_for_workspace_switch(&mut self, cx: &mut Context<Self>) {
        if !self.is_running() {
            return;
        }
        self.cancel.store(true, Ordering::Relaxed);
        self.task = None;
        if self.mode == RunnerMode::Functional
            && let Some(token) = self.run_token
        {
            self.sync_session_state(token, cx);
        }
        self.cookies = None;
        self.run_token = None;
        self.phase = RunPhase::Idle;
        self.current_item = None;
        self.results.clear();
        self.summary = None;
        self.load_summary = None;
        self.error = None;
        cx.notify();
    }

    /// Clears previous-workspace selection, data file, and results after reloading a new workspace.
    pub fn reset_for_workspace(&mut self, saved: &[SavedRequest], cx: &mut Context<Self>) {
        self.cancel.store(true, Ordering::Relaxed);
        self.task = None;
        self.cookies = None;
        self.run_token = None;
        self.folder = None;
        self.rows.clear();
        self.skipped_non_http = 0;
        self.data_load_gen = self.data_load_gen.wrapping_add(1);
        self.data_loading = false;
        self.data_load_task = None;
        self.data = None;
        self.data_error = None;
        self.phase = RunPhase::Idle;
        self.results.clear();
        self.summary = None;
        self.load_summary = None;
        self.error = None;
        self.current_item = None;
        self.current_iteration = 0;
        self.started = None;
        self.sync(saved, cx);
        cx.notify();
    }
}

fn read_data_file(path: &Path) -> Result<Vec<Vec<Variable>>, String> {
    let len = std::fs::metadata(path).map_err(|e| e.to_string())?.len();
    if len > DATA_FILE_MAX_BYTES {
        return Err(format!(
            "file is larger than {} MB",
            DATA_FILE_MAX_BYTES / 1024 / 1024
        ));
    }
    let text = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
    let is_json = path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("json"));
    runner::data::parse(&text, is_json).map_err(|e| e.to_string())
}
