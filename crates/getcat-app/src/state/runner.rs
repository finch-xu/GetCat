//! 集合运行器状态：所选文件夹、请求列表（会话内的勾选与顺序）、选项、数据文件、运行进度与结果。
//! 真正的循环在 core（`runner::run`），这里只负责快照上下文、把事件搬回主线程、决定要不要写回变量。

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use getcat_core::model::{HttpVersionPref, SavedRequest, Ulid, Variable, VariableSets};
use getcat_core::runner::{
    self, RequestResult, RunEnv, RunEvent, RunItem, RunOptions, RunSummary, merge_variable_changes,
};
use gpui_kit::{Context, EventEmitter, Task};
use gpui_tokio::Tokio;
use tokio::sync::mpsc;

use crate::bridge::HttpClient;
use crate::state::{collections, oauth, variables};

/// 数据文件上限：再大就不是"测试数据"了，读进内存、逐行建变量表也不划算。
pub const DATA_FILE_MAX_BYTES: u64 = 10 * 1024 * 1024;
/// 迭代次数上限（界面输入框也按它夹）。
pub const MAX_ITERATIONS: u32 = 10_000;
/// 请求间隔上限（毫秒）。
pub const MAX_DELAY_MS: u64 = 600_000;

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

/// 运行结束（正常结束、取消或出错）时发出，界面据此刷新或提示。
#[derive(Debug, Clone)]
pub struct RunFinished;

pub struct RunnerState {
    pub folder: Option<Ulid>,
    pub rows: Vec<RunnerRow>,
    pub iterations: u32,
    pub delay_ms: u64,
    pub stop_on_failure: bool,
    /// 运行中前置 / 提取写的变量是否在结束时合并回全局（默认不改动用户数据）。
    pub keep_variables: bool,
    pub data: Option<DataFile>,
    pub data_error: Option<String>,
    pub phase: RunPhase,
    pub results: Vec<RequestResult>,
    pub summary: Option<RunSummary>,
    /// 后台运行本身出错（tokio 任务 panic 等）。
    pub error: Option<String>,
    iteration_count: u32,
    started: Option<Instant>,
    cancel: Arc<AtomicBool>,
    task: Option<Task<()>>,
}

impl EventEmitter<RunFinished> for RunnerState {}

impl Default for RunnerState {
    fn default() -> Self {
        Self {
            folder: None,
            rows: Vec::new(),
            iterations: 1,
            delay_ms: 0,
            stop_on_failure: false,
            keep_variables: false,
            data: None,
            data_error: None,
            phase: RunPhase::Idle,
            results: Vec::new(),
            summary: None,
            error: None,
            iteration_count: 1,
            started: None,
            cancel: Arc::new(AtomicBool::new(false)),
            task: None,
        }
    }
}

impl RunnerState {
    pub fn is_running(&self) -> bool {
        matches!(self.phase, RunPhase::Running { .. })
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

    /// 读取并解析数据文件；失败时保留之前的数据、记下错误。
    pub fn load_data_file(&mut self, path: &Path, cx: &mut Context<Self>) {
        match read_data_file(path) {
            Ok(rows) => {
                self.data = Some(DataFile {
                    path: path.to_path_buf(),
                    rows,
                });
                self.data_error = None;
            }
            Err(e) => self.data_error = Some(e),
        }
        cx.notify();
    }

    pub fn clear_data(&mut self, cx: &mut Context<Self>) {
        self.data = None;
        self.data_error = None;
        cx.notify();
    }

    /// 本次运行的迭代次数（有数据文件时 = 行数）。
    pub fn planned_iterations(&self) -> u32 {
        self.options().iteration_count()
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
            http_version: HttpVersionPref::Auto,
        }
    }

    /// 快照集合、变量、client 与令牌，在 tokio 上跑；运行中改环境 / 变量不影响这次运行。
    pub fn start(&mut self, saved: &[SavedRequest], cx: &mut Context<Self>) {
        if self.is_running() {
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
        let opts = self.options();
        let base = variables::variables(cx).clone();
        let Some(clients) = cx.try_global::<HttpClient>().map(|c| c.0.clone()) else {
            return;
        };
        let mut env = RunEnv {
            collections: collections::collections(cx).clone(),
            sets: base.clone(),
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
        self.error = None;
        self.started = Some(Instant::now());

        let (tx, mut rx) = mpsc::unbounded_channel::<RequestResult>();
        let run = Tokio::spawn_result(cx, async move {
            let summary = runner::run(&items, &opts, &mut env, &cancel, move |event| {
                if let RunEvent::Finished(result) = event {
                    let _ = tx.send(result);
                }
            })
            .await;
            Ok((summary, env.sets))
        });
        self.task = Some(cx.spawn(async move |this, cx| {
            while let Some(result) = rx.recv().await {
                let alive = this.update(cx, |s, cx| {
                    s.results.push(result);
                    if let RunPhase::Running { done, .. } = &mut s.phase {
                        *done += 1;
                    }
                    cx.notify();
                });
                if alive.is_err() {
                    return;
                }
            }
            let outcome = run.await;
            let _ = this.update(cx, |s, cx| s.finish(outcome, &base, cx));
        }));
        cx.notify();
    }

    fn finish(
        &mut self,
        outcome: anyhow::Result<(RunSummary, VariableSets)>,
        base: &VariableSets,
        cx: &mut Context<Self>,
    ) {
        match outcome {
            Ok((summary, after)) => {
                // 取消的运行不写回：用户中途停下，多半不想要半截状态
                if self.keep_variables && !summary.cancelled {
                    variables::update(cx, |current| merge_variable_changes(base, &after, current));
                }
                self.results = summary.results.clone();
                self.summary = Some(summary);
            }
            Err(e) => {
                self.error = Some(e.to_string());
                self.summary = Some(self.partial_summary(false));
            }
        }
        self.phase = RunPhase::Done;
        self.task = None;
        cx.emit(RunFinished);
        cx.notify();
    }

    fn partial_summary(&self, cancelled: bool) -> RunSummary {
        RunSummary {
            results: self.results.clone(),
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
        self.task = None;
        self.summary = Some(self.partial_summary(true));
        self.phase = RunPhase::Done;
        cx.emit(RunFinished);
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
