//! 顶层工作区：Tab 列表、侧栏、主题、全局动作；负责从磁盘恢复，并把布局变化写回。

// 显式导入而非 `use gpui_kit::*`：本文件含 `#[cfg(test)] mod tests`，通配符会引入
// gpui 重导出的 `#[proc_macro_attribute] test`，与标准库 `#[test]` 同名冲突，
// 导致该属性宏对自身生成的 `#[test]` 反复展开直至递归上限溢出。
use std::cell::{Cell, RefCell};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use getcat_core::export::postman::{self as postman_export, PostmanExport};
use getcat_core::folders::{Collections, Folder, normalize_folder_name};
use getcat_core::history::{
    HistoryEnvFilter, HistoryFilter, HistoryProtocol, HistoryQuery, HistoryRetention,
    HistorySource, HistoryStatusGroup,
};
use getcat_core::import::bundle::{ImportBundle, ImportFormat};
use getcat_core::import::openapi::sync::{self as spec_sync, DiffLine, ParamPlace, SyncPlan};
use getcat_core::model::{
    HistoryEntry, MAX_TAB_ROWS, RequestBadge, RequestDraft, ResponseExample, SavedDockNode,
    SavedRequest, SplitDirection, TabDraft, TabEnvironment, TabId, ThemePref, Ulid, WorkspaceState,
    now_ms,
};
use getcat_core::store::Loaded;
use getcat_core::workspace::git::{
    ConflictSide, GitBranchInfo, GitChangeKind, GitCommitDetail, GitDirInspection, GitEntityDiff,
    GitGraphCommitRow, GitInProgressOp, GitOpError, GitWorkspaceStatus, git_abort_in_progress,
    git_checkout_branch, git_commit_detail, git_commit_workspace, git_continue_in_progress,
    git_create_branch, git_diff_entity, git_discard_entry, git_fetch, git_list_branches,
    git_log_graph, git_pull_rebase, git_push, git_resolve_conflict, git_set_remote_origin,
    git_status_detailed, inspect_git_dir, suggest_commit_message,
};
use getcat_core::workspace::{WorkspaceStorage, WorkspaceSyncConfig};
use gpui_kit::component::{
    ActiveTheme, Disableable, Icon, IconName, IndexPath, Placement, Sizable, TITLE_BAR_HEIGHT,
    Theme, ThemeMode, TitleBar, WindowExt,
    alert::Alert,
    button::{Button, ButtonVariant, ButtonVariants},
    dialog::{DialogAction, DialogButtonProps, DialogClose, DialogFooter},
    dock::{
        DockArea, DockEvent, DockLayout, DockPlacement, DockSkin, InsertTarget, NodeId, PanelId,
        panel_handle,
    },
    h_flex,
    input::{Escape, Input, InputEvent, InputState},
    menu::{DropdownMenu as _, PopupMenuItem},
    popover::PopoverState,
    resizable::{ResizableState, resizable_panel},
    select::{Select, SelectState},
    tooltip::Tooltip,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, AppContext, Axis, Context, Decorations, Entity, FocusHandle, Focusable,
    FontWeight, InteractiveElement, IntoElement, MAX_BUTTONS_PER_SIDE, MouseButton, ParentElement,
    Pixels, Render, Role, ScrollHandle, SharedString, StatefulInteractiveElement, Styled,
    Subscription, Task, UniformListScrollHandle, WeakEntity, WeakFocusHandle, Window, WindowButton,
    WindowButtonLayout, WindowControls, div, point, px, relative,
};
use gpui_updater_core::UpdateStatus;

use crate::brand::APP_NAME;
use crate::i18n::{Locale, tr};
use crate::state::collections;
use crate::state::cookies;
use crate::state::diagnostics::DiagPhase;
use crate::state::dock_sync::{self, PaneInfo};
use crate::state::folder_tree::{self, TreeRow};
use crate::state::mcp::{CallState, McpPhase};
use crate::state::oauth;
use crate::state::palette::{Candidate, PaletteCommand, PaletteGroup, PaletteItem};
use crate::state::request_tab::{
    ActivityPulse, CompletedRequest, ExampleAction, ExampleActionQueue, HistoryOrigin,
    PaneLayoutPulse, RequestTab, SendPulse,
};
use crate::state::response::ResponseState;
use crate::state::runner::RunPhase;
use crate::state::schedules::{SchedulesEvent, SchedulesState};
use crate::state::settings;
use crate::state::store::{banner, store};
use crate::state::update;
use crate::state::variables;
use crate::state::websocket::WsPhase;
use crate::state::workspaces;
use crate::templates::{self, TemplateCategory};
use crate::ui::card_gap_resizable;
use crate::ui::code_sheet::CodeSheet;
use crate::ui::command_palette::{CommandPalette, PALETTE_WIDTH, PaletteEvent};
use crate::ui::compare_sheet::{self, CompareSheet};
use crate::ui::cookies_sheet::CookiesSheet;
use crate::ui::curl_sheet::CurlSheet;
use crate::ui::dock_renderer::GetCatDockRenderer;
use crate::ui::folder_settings_sheet::FolderSettingsSheet;
use crate::ui::git_drawer::{GitDiffViewMode, GitDrawerTab, SelectedGitItem};
use crate::ui::global_headers_sheet::GlobalHeadersSheet;
use crate::ui::import_sheet::ImportSheet;
use crate::ui::mcp_server_sheet::McpServerSheet;
use crate::ui::mock_proxy_sheet::{MockProxySheet, MockProxySheetEvent};
use crate::ui::model_compare_sheet::ModelCompareSheet;
use crate::ui::runner_sheet::{RunnerSheet, RunnerSheetEvent};
use crate::ui::schedules_sheet::{SchedulesSheet, SchedulesSheetEvent, trigger_summary};
use crate::ui::settings_dialog::{SettingsPage, open_settings, open_settings_page};
use crate::ui::tab_strip::{
    TabDragState, next_tab_rows, page_count, render_tab_env_switcher, tabs_per_page,
};
use crate::ui::variables_sheet::{SheetScope, VariablesSheet};
use crate::{
    CloseTab, CopyResponse, DiagnoseActiveTab, DuplicateTab, FindInResponse, NewTab,
    OpenClearHistory, OpenCommandPalette, OpenEnvironments, OpenGlobalHeaders, OpenHistory,
    OpenImportCurl, OpenSettings, OpenTemplates, SaveRequest, SendRequest, ToggleResponsePretty,
    ToggleResponseWrap, ToggleSidebar,
};
#[cfg(target_os = "macos")]
use crate::{CloseWindow, Minimize, ToggleFullScreen, Zoom};

/// 侧栏默认宽度（spec §4.3：两栏主从式分类列上线后加宽，容纳分类列 + 请求列）。
pub const SIDEBAR_DEFAULT_WIDTH: f32 = 360.;
/// 侧栏可拖拽的最小宽度（spec §4.3）。
pub(crate) const SIDEBAR_MIN_WIDTH: f32 = 280.;
/// 侧栏可拖拽的最大宽度（spec §4.3）。
pub(crate) const SIDEBAR_MAX_WIDTH: f32 = 560.;
/// Minimum width reserved for the main editor pane beside a docked sidebar so the URL bar can
/// still show method, ~240 px of URL text, and primary actions without clipping.
pub(crate) const MIN_DOCKED_MAIN_WIDTH: f32 = 480.;

/// Returns `true` when docking the sidebar at `sidebar_width` inside `middle_width` would leave
/// less than [`MIN_DOCKED_MAIN_WIDTH`] for the request editor, so the sidebar should open as an
/// overlay instead.
pub(crate) fn sidebar_uses_overlay(middle_width: f32, sidebar_width: f32) -> bool {
    middle_width > 0. && (middle_width - sidebar_width) < MIN_DOCKED_MAIN_WIDTH
}

/// Computes the rendered width of the overlay sidebar while preserving the user's preferred width
/// for when the window widens again.
pub(crate) fn overlay_sidebar_width(middle_width: f32, preferred: f32) -> f32 {
    let clamped = preferred.clamp(SIDEBAR_MIN_WIDTH, SIDEBAR_MAX_WIDTH);
    if middle_width > 0. {
        clamped.min((middle_width - 24.).max(SIDEBAR_MIN_WIDTH.min(middle_width)))
    } else {
        clamped
    }
}

/// 标签栏箭头一次滚动的距离，约一个标签宽（标签上限 200 px）。
const TAB_SCROLL_STEP: f32 = 180.;

/// Stable notification ID namespaces for OS desktop notifications.
struct ScheduleFailureNotification;
struct RunnerFinishedNotification;
struct LongRequestNotification;

/// 图标栏上的功能；展开的面板显示其中一个的内容。
/// 判别值即图标栏上的下标（rail 的 Button id 用的是 `section as usize`），
/// 所以 `ALL` 的顺序必须与变体声明顺序一致，有测试钉住。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SidebarSection {
    #[default]
    Saved,
    History,
    Templates,
}

/// Which view fills the main right-hand content area.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MainViewMode {
    #[default]
    Requests,
    WorkspaceOverview,
}

impl SidebarSection {
    pub const ALL: [SidebarSection; 3] = [
        SidebarSection::Saved,
        SidebarSection::History,
        SidebarSection::Templates,
    ];
}

/// 右侧图标栏上的功能；点一下从右侧滑出对应的抽屉。
/// 与 [`SidebarSection`] 同款约定：判别值即图标栏上的下标（按钮 id 用的是 `section as usize`），
/// 所以 `ALL` 的顺序必须与变体声明顺序一致，有测试钉住。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ToolSection {
    #[default]
    CodeGen,
    ImportCurl,
    ImportCollection,
    Variables,
    Cookies,
    /// 运行集合抽屉；也能从文件夹右键带着文件夹打开。
    Runner,
    /// Scheduled tasks drawer (also opened from saved request / folder context menus).
    Schedules,
    /// 模型对比抽屉：同一提示并行发给多个已保存的大模型请求。
    ModelCompare,
    /// Local Mock Server & Capture Proxy drawer.
    MockProxy,
    /// 文件夹设置抽屉：从侧栏右键打开，不在图标栏上（不在 `ALL` 里）。
    FolderSettings,
    /// 对比响应抽屉：从历史行右键打开，同样不在图标栏上。
    Compare,
    /// Workspace global headers drawer: opened from Request Headers, Workspace Overview, or ⌘K (not in `ALL`).
    GlobalHeaders,
}

impl ToolSection {
    pub const ALL: [ToolSection; 9] = [
        ToolSection::CodeGen,
        ToolSection::ImportCurl,
        ToolSection::ImportCollection,
        ToolSection::Variables,
        ToolSection::Cookies,
        ToolSection::Runner,
        ToolSection::Schedules,
        ToolSection::ModelCompare,
        ToolSection::MockProxy,
    ];
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum GitBusyOp {
    Refreshing,
    Committing,
    Pulling,
    Pushing,
    CheckingOut,
    Discarding,
    Resolving,
}

/// Returns a localized human-readable name for a paused multi-step Git operation.
pub(crate) fn localized_git_op_name(op: GitInProgressOp) -> SharedString {
    match op {
        GitInProgressOp::Rebase => tr!("git_workspace_ui.op_rebase"),
        GitInProgressOp::Merge => tr!("git_workspace_ui.op_merge"),
        GitInProgressOp::CherryPick => tr!("git_workspace_ui.op_cherry_pick"),
        GitInProgressOp::Revert => tr!("git_workspace_ui.op_revert"),
        GitInProgressOp::None => "git".into(),
    }
}

/// Returns a localized busy status string for the active Git operation.
pub(crate) fn git_busy_label(op: GitBusyOp) -> SharedString {
    match op {
        GitBusyOp::Refreshing => tr!("git_workspace_ui.busy_refreshing"),
        GitBusyOp::Committing => tr!("git_workspace_ui.busy_committing"),
        GitBusyOp::Pulling => tr!("git_workspace_ui.busy_pulling"),
        GitBusyOp::Pushing => tr!("git_workspace_ui.busy_pushing"),
        GitBusyOp::CheckingOut => tr!("git_workspace_ui.busy_checking_out"),
        GitBusyOp::Discarding => tr!("git_workspace_ui.busy_discarding"),
        GitBusyOp::Resolving => tr!("git_workspace_ui.busy_resolving"),
    }
}

/// Formats a structured [`GitOpError`] into a localized user-facing message.
pub(crate) fn format_git_error(err: &GitOpError) -> SharedString {
    match err {
        GitOpError::GitNotFound => tr!("git_workspace_ui.err_git_not_found"),
        GitOpError::NotAGitRepo => tr!("git_workspace_ui.err_not_a_git_repo"),
        GitOpError::EmptyCommitMessage => tr!("collab_tools_ui.git.empty_commit_message"),
        GitOpError::NothingToCommit => tr!("git_workspace_ui.err_nothing_to_commit"),
        GitOpError::MergeConflict(files) => {
            tr!(
                "git_workspace_ui.err_merge_conflict",
                files = files.join(", ")
            )
        }
        GitOpError::InvalidRefName(name) => {
            tr!(
                "git_workspace_ui.err_invalid_ref_name",
                name = name.as_str()
            )
        }
        GitOpError::InvalidPath(path) => {
            tr!("git_workspace_ui.err_invalid_path", path = path.as_str())
        }
        GitOpError::NoRemoteConfigured => tr!("git_workspace_ui.err_no_remote"),
        GitOpError::NoUpstreamBranch(branch) => {
            tr!("git_workspace_ui.err_no_upstream", branch = branch.as_str())
        }
        GitOpError::DetachedHead => tr!("git_workspace_ui.err_detached_head"),
        GitOpError::NoCommitsYet => tr!("git_workspace_ui.err_no_commits_yet"),
        GitOpError::MissingIdentity => tr!("git_workspace_ui.err_missing_identity"),
        GitOpError::NonFastForward => tr!("git_workspace_ui.err_non_fast_forward"),
        GitOpError::AuthFailed(detail) => {
            tr!("git_workspace_ui.err_auth_failed", detail = detail.as_str())
        }
        GitOpError::InProgressOperation(op) => {
            let localized = match op.as_str() {
                "rebase" => localized_git_op_name(GitInProgressOp::Rebase),
                "merge" => localized_git_op_name(GitInProgressOp::Merge),
                "cherry-pick" => localized_git_op_name(GitInProgressOp::CherryPick),
                "revert" => localized_git_op_name(GitInProgressOp::Revert),
                other => other.to_string().into(),
            };
            tr!("git_workspace_ui.err_in_progress_op", op = localized)
        }
        GitOpError::InvalidRemoteUrl(url) => {
            tr!(
                "git_workspace_ui.err_invalid_remote_url",
                url = url.as_str()
            )
        }
        GitOpError::CommandFailed { cmd, stderr } => tr!(
            "git_workspace_ui.err_command_failed",
            cmd = cmd.as_str(),
            detail = stderr.as_str()
        ),
        GitOpError::Io(io_err) => {
            tr!("git_workspace_ui.err_io", detail = io_err.to_string())
        }
    }
}

/// Shared async Git state driving TitleBar capsule, Quick Popover, Left Rail badge, Git Drawer,
/// and Workspace Overview Git Sync card from a single source of truth.
pub(crate) struct OverviewGitState {
    pub(crate) workspace_dir: Option<PathBuf>,
    pub(crate) status: Option<GitWorkspaceStatus>,
    pub(crate) inspection: Option<GitDirInspection>,
    pub(crate) in_progress_op: GitInProgressOp,
    pub(crate) rebase_in_progress: bool,
    pub(crate) branches: Vec<GitBranchInfo>,
    pub(crate) commits: Rc<Vec<GitGraphCommitRow>>,
    pub(crate) busy: Option<GitBusyOp>,
    pub(crate) pending_refresh: bool,
    pub(crate) feedback: Option<Result<SharedString, SharedString>>,
    pub(crate) drawer_tab: GitDrawerTab,
    pub(crate) diff_pane_open: bool,
    pub(crate) diff_view_mode: GitDiffViewMode,
    pub(crate) show_raw_paths: bool,
    pub(crate) graph_scope_only: bool,
    pub(crate) selected_item: Option<SelectedGitItem>,
    pub(crate) entity_diff: Option<Rc<GitEntityDiff>>,
    pub(crate) entity_diff_error: Option<SharedString>,
    pub(crate) commit_detail: Option<Rc<GitCommitDetail>>,
    pub(crate) commit_detail_error: Option<SharedString>,
    pub(crate) commit_input: Entity<InputState>,
    pub(crate) quick_commit_input: Entity<InputState>,
    pub(crate) branch_search_input: Entity<InputState>,
    pub(crate) new_branch_input: Entity<InputState>,
    pub(crate) graph_filter_input: Entity<InputState>,
    pub(crate) remote_origin_input: Entity<InputState>,
    pub(crate) synced_remote_origin: Option<String>,
    pub(crate) remote_origin_needs_sync: bool,
    pub(crate) active_quick_popover: Rc<RefCell<Option<WeakEntity<PopoverState>>>>,
    pub(crate) graph_scroll: UniformListScrollHandle,
    pub(crate) raw_diff_scroll: UniformListScrollHandle,
    task: Option<Task<()>>,
    detail_task: Option<Task<()>>,
}

impl OverviewGitState {
    pub(crate) fn has_active_conflicts(&self) -> bool {
        self.status.as_ref().is_some_and(|s| s.has_conflicts) || self.in_progress_op.is_active()
    }

    pub(crate) fn needs_publish(&self) -> bool {
        self.status
            .as_ref()
            .is_some_and(|s| s.has_remote && !s.has_upstream && !s.is_detached && !s.is_unborn)
    }

    pub(crate) fn can_pull(&self) -> bool {
        self.pull_disabled_reason().is_none()
    }

    pub(crate) fn can_push(&self) -> bool {
        self.push_disabled_reason().is_none()
    }

    pub(crate) fn can_commit_and_push(&self) -> bool {
        self.commit_and_push_disabled_reason().is_none()
    }

    pub(crate) fn pull_disabled_reason(&self) -> Option<SharedString> {
        if self.has_active_conflicts() {
            return Some(tr!("git_workspace_ui.disabled_in_progress"));
        }
        let s = self.status.as_ref()?;
        if !s.has_remote {
            return Some(tr!("git_workspace_ui.disabled_no_remote"));
        }
        if s.is_detached {
            return Some(tr!("git_workspace_ui.disabled_detached_head"));
        }
        None
    }

    pub(crate) fn push_disabled_reason(&self) -> Option<SharedString> {
        if self.has_active_conflicts() {
            return Some(tr!("git_workspace_ui.disabled_in_progress"));
        }
        let s = self.status.as_ref()?;
        if !s.has_remote {
            return Some(tr!("git_workspace_ui.disabled_no_remote"));
        }
        if s.is_detached {
            return Some(tr!("git_workspace_ui.disabled_detached_head"));
        }
        if s.is_unborn {
            return Some(tr!("git_workspace_ui.disabled_unborn_push"));
        }
        None
    }

    pub(crate) fn commit_and_push_disabled_reason(&self) -> Option<SharedString> {
        if self.has_active_conflicts() {
            return Some(tr!("git_workspace_ui.disabled_in_progress"));
        }
        let s = self.status.as_ref()?;
        if !s.has_remote {
            return Some(tr!("git_workspace_ui.disabled_no_remote"));
        }
        if s.is_detached {
            return Some(tr!("git_workspace_ui.disabled_detached_head"));
        }
        None
    }
}

/// Outcome of the unified pre-save guard (read-only gate + shared workspace Leak Guard).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SavePreflight {
    ReadOnlyBlocked,
    LeakWarning(Vec<getcat_core::crypto::leak_guard::LeakFinding>),
    Allow,
}

/// What the History panel shows: running items and history together, or either alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum HistoryViewMode {
    #[default]
    All,
    Running,
    History,
}

/// The "All" view lists this many running items inline; the rest fold into "View all".
pub(crate) const MAX_INLINE_RUNNING: usize = 4;

/// Refresh interval of the elapsed-time readouts in the running list.
const ACTIVITY_TICK: Duration = Duration::from_millis(500);

/// Trailing delay before purging freed allocator pages after closing tabs.
const HEAP_TRIM_DEBOUNCE: Duration = Duration::from_millis(300);

/// One row of the running list: a collection run (shown as a single aggregate) or a tab.
#[derive(Debug, Clone)]
pub(crate) enum RunningActivity {
    Runner {
        folder_label: SharedString,
        done: usize,
        total: usize,
        iteration: u32,
        iterations: u32,
        passed: usize,
        failed: usize,
        current_item: Option<SharedString>,
        started: Option<Instant>,
    },
    Tab {
        id: TabId,
        badge: RequestBadge,
        is_sse: bool,
        title: SharedString,
        started: Option<Instant>,
        detail: SharedString,
    },
    Schedule {
        id: Ulid,
        name: SharedString,
        trigger_summary: SharedString,
        next_run_at_ms: Option<i64>,
        executing: bool,
        started: Option<Instant>,
        done: usize,
        total: usize,
        last_succeeded: Option<bool>,
        last_status: Option<u16>,
    },
}

/// Where [`Workspace::place_tab`] puts a tab in the dock area.
#[derive(Debug, Clone, Copy)]
enum TabPlacement {
    /// At the end of a pane.
    PaneEnd(NodeId),
    /// At a position inside a pane.
    InPane { node: NodeId, ix: usize },
    /// In a new pane beside an existing one.
    Beside { node: NodeId, placement: Placement },
}

pub struct Workspace {
    /// Every open tab, in canonical order: the primary pane's tabs first, then the other panes in
    /// layout order. The dock area owns where each one sits; see [`Self::sync_from_dock`].
    tabs: Vec<Entity<RequestTab>>,
    /// Index into `tabs` of the tab shown by the focused pane.
    active: usize,
    /// The split layout of the main area (panes, order, sizes, zoom).
    dock_area: Entity<DockArea>,
    /// The pane whose tabs the full-width strip at the top shows; other panes draw their own
    /// compact strip.
    primary_node: NodeId,
    /// The pane that actions (send, save, code generation, …) act on.
    focused_node: NodeId,
    sidebar_collapsed: bool,
    /// 面板当前显示的功能（图标栏高亮的那一个）。
    sidebar_section: SidebarSection,
    /// Which view fills the main right-hand area (`Requests` vs `WorkspaceOverview`).
    main_view: MainViewMode,
    /// Vertical scroll state for the Workspace Overview page.
    pub(crate) overview_scroll: ScrollHandle,
    /// Async Git Sync card state in Workspace Overview.
    pub(crate) overview_git: OverviewGitState,
    /// Incremented whenever the user opens Workspace Overview (drives Quality entrance animation).
    pub(crate) overview_open_seq: u64,
    /// 用户拖出来的侧栏宽度；None 用默认值。
    sidebar_width: Option<f32>,
    /// Measured width of the middle workspace region between left and right fixed rails.
    middle_width: Rc<Cell<f32>>,
    /// Focus handle and previous focus target when the sidebar opens as a narrow-window overlay.
    pub(crate) sidebar_overlay_focus: FocusHandle,
    sidebar_overlay_prev_focus: Option<WeakFocusHandle>,
    sidebar_state: Entity<ResizableState>,
    /// 首帧之后把 panel 的尺寸偏好归还为 None（见 [`Self::reset_workspace_panels`]）。
    ///
    /// 首帧 prepaint 会把 `ResizableState` 里占位的 `PANEL_MIN_SIZE` 覆写成
    /// Some(实测宽)；启动即展开时**两个** panel 都会被写上，「任一 panel 为 None
    /// 就不做比例重分配」的保护随之失效，此后窗口宽度一变，侧栏就被按
    /// size/total 的比例缩放。首帧过后 sizes 已是真实值，占位覆写不会再发生，
    /// 归一化一次即可永久恢复保护。
    panels_normalize_pending: bool,
    theme: ThemePref,
    /// 请求 / 响应分栏方向（工作区级，写入 workspace.json）。
    split: SplitDirection,
    /// 已保存请求，按 updated_at 降序；Rc 让侧栏列表的渲染闭包每帧只 clone 指针。
    saved: Rc<Vec<SavedRequest>>,
    /// 侧栏列表的滚动句柄。
    saved_scroll: UniformListScrollHandle,
    /// Search input at the top of the Saved Requests drawer (session-only).
    pub(crate) saved_search: Entity<InputState>,
    /// 侧栏「已保存」树里展开着的文件夹；写入 workspace.json。
    expanded_folders: HashSet<Ulid>,
    /// Multi-selected saved request IDs for batch move/delete in the sidebar (session-only).
    selected_requests: BTreeSet<Ulid>,
    /// Tabs pinned by the user (persisted in workspace.json; skipped by Cmd/Ctrl+W).
    pinned_tabs: HashSet<TabId>,
    /// Cached flattened rows of the saved-request tree; invalidated whenever `saved`,
    /// `expanded_folders`, or `CollectionsHandle` changes.
    visible_tree_rows: Rc<Vec<TreeRow>>,
    /// 请求历史记录，最新在前，上限见设置「保留条数」；Rc + Arc 让侧栏列表与写入线程零深拷贝共享。
    history: Rc<Vec<Arc<HistoryEntry>>>,
    /// 历史列表的虚拟滚动句柄。
    history_scroll: UniformListScrollHandle,
    /// 历史面板顶部的搜索框；内容只是会话状态，不落盘。
    pub(crate) history_search: Entity<InputState>,
    history_query: HistoryQuery,
    /// Structured filters picked in the filter bar (combined with `history_query`).
    history_filter: HistoryFilter,
    history_filters_open: bool,
    history_view: HistoryViewMode,
    running_scroll: ScrollHandle,
    /// Vertical scroll state for the sidebar Templates drawer.
    templates_scroll: ScrollHandle,
    /// Search input at the top of the Templates drawer (session-only).
    pub(crate) templates_search: Entity<InputState>,
    /// Active category chip filter in the Templates drawer (`None` = All).
    templates_category: Option<TemplateCategory>,
    /// Collapsed category headers in the Templates drawer.
    collapsed_template_categories: HashSet<TemplateCategory>,
    /// Drives the elapsed-time readouts while the History panel shows running items.
    activity_tick_task: Option<Task<()>>,
    activity_ticking: bool,
    /// Tracks whether the collection runner was running on the previous observation so
    /// workspace-level notifications can skip per-request runner updates when History is hidden.
    runner_was_running: bool,
    /// 按 `history_query` 过滤后的列表；查询为空时与 `history` 共用同一个 Rc。
    /// 只在历史或查询变化时重算，侧栏每帧（光标闪烁也算）只 clone 指针。
    visible_history: Rc<Vec<usize>>,
    /// Last snapshot written by `persist_workspace`, used to skip redundant writes when
    /// `DockEvent::LayoutChanged` echoes a layout edit we just synced.
    last_persisted_workspace: RefCell<Option<WorkspaceState>>,
    /// 去抖中的「按新上限截断」；设置再变就替换（drop 即取消）。
    history_limit_task: Option<Task<()>>,
    /// Debounced background heap trim scheduled after tabs are closed.
    heap_trim_task: Option<Task<()>>,
    /// 标签栏的横向滚动句柄：单行模式下左右箭头与「激活项滚入视口」都靠它。
    tab_scroll: ScrollHandle,
    /// 标签栏行数：1 = 单行横向滚动，`MAX_TAB_ROWS` = 多行分页。写入 workspace.json。
    tab_rows: u8,
    /// 多行模式当前页；纯会话状态，不落盘（重启后从激活标签重新算就够了）。
    tab_page: usize,
    /// 标签区在上一帧量到的可用宽度，分页用它算每行装几个。
    ///
    /// `Cell` 而不是普通字段：这是在 prepaint 里写的，走 `&mut self` 会让每帧的
    /// 布局测量都触发一次重绘（gpui-component 的 TabBar 出于同样理由用 `Rc<RefCell>`）。
    strip_width: Rc<Cell<f32>>,
    pub(crate) tab_drag: TabDragState,
    pub(crate) focus_handle: FocusHandle,
    /// 全局更新器状态的副本（观察到变化时同步），状态栏提示与「关于」页据此渲染。
    update_status: UpdateStatus,
    /// 「生成代码」抽屉的正文。**必须是独立实体**：它由 `Sheet` 的 builder 在
    /// `Workspace::render` 内部渲染，做成 Workspace 上的 render 方法会二次借用本实体而 panic
    /// （详见 [`crate::ui::code_sheet`] 的模块注释）。抽屉是窗口级单例，首次打开时按需创建。
    pub(crate) code_sheet: Option<Entity<CodeSheet>>,
    /// 「导入 cURL」抽屉的正文。与 `code_sheet` 同样的约束：必须是独立实体，首次打开时创建。
    pub(crate) curl_sheet: Option<Entity<CurlSheet>>,
    pub(crate) import_sheet: Option<Entity<ImportSheet>>,
    /// 「变量」抽屉的正文。同上：必须是独立实体，首次打开时创建。
    pub(crate) variables_sheet: Option<Entity<VariablesSheet>>,
    pub(crate) folder_settings_sheet: Option<Entity<FolderSettingsSheet>>,
    pub(crate) global_headers_sheet: Option<Entity<GlobalHeadersSheet>>,
    pub(crate) cookies_sheet: Option<Entity<CookiesSheet>>,
    pub(crate) compare_sheet: Option<Entity<CompareSheet>>,
    pub(crate) runner_sheet: Option<Entity<RunnerSheet>>,
    pub(crate) schedules: Entity<SchedulesState>,
    pub(crate) schedules_sheet: Option<Entity<SchedulesSheet>>,
    pub(crate) last_paused_schedules: Vec<Ulid>,
    pub(crate) model_compare_sheet: Option<Entity<ModelCompareSheet>>,
    pub(crate) mock_proxy_sheet: Option<Entity<MockProxySheet>>,
    pub(crate) palette: Option<Entity<CommandPalette>>,
    /// 命令面板是否开着（对话框没法从测试窗口里查询，自己记）。
    palette_open: bool,
    /// 历史行「标记以对比」记下的条目；会话状态，不落盘。
    pub(crate) compare_mark: Option<Ulid>,
    /// 当前打开着的是哪个抽屉。由 Workspace 自己渲染在右侧图标栏的左侧边，
    /// 右侧栏始终可见并据此高亮当前打开的功能图标。
    open_tool: Option<ToolSection>,
    /// 工具抽屉的焦点句柄（承接 Esc 关闭，打开时记下之前的焦点，关闭后还原）。
    pub(crate) tool_drawer_focus: FocusHandle,
    tool_drawer_prev_focus: Option<WeakFocusHandle>,
    /// Last tool section shown in the drawer, kept while exiting so the close
    /// animation can finish rendering the drawer contents before unmount.
    last_open_tool: Option<ToolSection>,
    /// Whether the left-anchored MCP Server setup drawer is open.
    mcp_server_open: bool,
    pub(crate) mcp_server_sheet: Option<Entity<McpServerSheet>>,
    pub(crate) mcp_server_drawer_focus: FocusHandle,
    mcp_server_drawer_prev_focus: Option<WeakFocusHandle>,
    /// Whether the left-anchored Git Source Control drawer is open.
    git_drawer_open: bool,
    pub(crate) git_drawer_focus: FocusHandle,
    git_drawer_prev_focus: Option<WeakFocusHandle>,
    /// Cached result of `getcat-cli` detection, populated lazily when opening the MCP drawer
    /// so startup and `render_sidebar_rail` never do disk I/O.
    mcp_cli_detected: Option<bool>,
    /// 标题行原地改名用的输入框（窗口里同时只会编辑一个标题，全局一份）。
    pub(crate) title_editor: Entity<InputState>,
    /// 正在改名的是哪个 Tab；None = 标题行在展示状态。提交 / 取消都先清掉它，
    /// 随后到来的失焦事件因此不会再提交一次。
    pub(crate) editing_title: Option<TabId>,
    _subs: Vec<Subscription>,
}

/// Snapshot of a single primary-strip tab passed from `Workspace` into `tab_strip` rendering.
pub(crate) struct PrimaryTabSnapshot {
    pub(crate) id: TabId,
    pub(crate) panel_id: PanelId,
    pub(crate) badge: RequestBadge,
    pub(crate) title: SharedString,
    pub(crate) title_is_url: bool,
    pub(crate) tooltip: SharedString,
    pub(crate) dirty: bool,
    pub(crate) pinned: bool,
    pub(crate) from_history: bool,
}

impl Workspace {
    /// 空工作区：一个新 Tab。生产路径一律走 `restore(loaded)`（无数据时 `Loaded` 本身就是空的），
    /// 因此只有测试用得到它；不加 `#[cfg(test)]` 会在 bin crate 里触发 dead_code。
    #[cfg(test)]
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self::restore(Loaded::default(), window, cx)
    }

    /// 从启动读取的结果重建：按 workspace.json 的顺序恢复 Tab，没有草稿则新建一个空 Tab。
    pub fn restore(loaded: Loaded, window: &mut Window, cx: &mut Context<Self>) -> Self {
        // `errors` 已经在 `disk::load_file` / `load_dir` 里 `warn!` 过一次；这里不重复记录，
        // 只是保留字段供 UI 将来展示（目前只用于测试断言 `loaded.errors.is_empty()`）。
        let Loaded {
            workspace: state,
            workspace_meta: _,
            workspace_overrides: _,
            local_overrides: _,
            // 设置在开窗前已由 main 取走安装；这里不再用
            settings: _,
            // 变量由全局句柄管理，这里不用
            variables: _,
            // 文件夹树同理，由全局句柄管理（main 里已安装并完成旧分类迁移）
            collections: _,
            // Cookie 罐同理，main 里已灌入全局罐
            cookies: _,
            oauth_tokens: _,
            schedules: loaded_schedules,
            history,
            drafts,
            requests,
            errors: _,
        } = loaded;
        let mut saved = requests;
        sort_saved(&mut saved);
        // 截断要写回：否则启动清理按截断后的列表删了正文，history.json 里却还留着那些条目
        let mut history: Vec<Arc<HistoryEntry>> = history.into_iter().map(Arc::new).collect();
        let history_limit = settings::current(cx).history.clamped().max_entries;
        if history.len() > history_limit {
            history.truncate(history_limit);
            if let Some(store) = store(cx) {
                store.write_history_shared(history.clone());
            }
        }
        let state = state.unwrap_or_default();
        let saved = Rc::new(saved);
        crate::state::var_lsp::sync_saved_requests(cx, &saved);
        let split = state.split;

        // Tabs first: the dock area needs them to build its initial layout.
        let (drafts, active) = order_drafts(&state, drafts);
        let mut tab_list: Vec<Entity<RequestTab>> = drafts
            .into_iter()
            .map(|d| {
                let saved_request = d.saved_id.and_then(|id| saved.iter().find(|r| r.id == id));
                let saved_name: Option<SharedString> =
                    saved_request.map(|r| SharedString::from(r.name.clone()));
                // 已保存的以请求文件为准；未保存的用草稿里记下的上下文文件夹（从历史重开 / 复制而来）
                let saved_folder = match saved_request {
                    Some(r) => r.folder,
                    None => d.folder,
                };
                let saved_examples = saved_request
                    .map(|r| r.examples.clone())
                    .unwrap_or_default();
                let still_saved = saved_name.is_some();
                cx.new(|cx| {
                    let mut tab = RequestTab::new(d.id, window, cx);
                    tab.load_draft(&d.draft, window, cx);
                    tab.split = split;
                    // 对应的已保存请求文件已不存在（被手工删除）：退化为有改动的未保存 Tab
                    tab.saved_id = d.saved_id.filter(|_| still_saved);
                    tab.saved_name = saved_name;
                    tab.saved_folder = saved_folder;
                    tab.saved_examples = saved_examples;
                    tab.dirty = d.dirty || (d.saved_id.is_some() && !still_saved);
                    tab.environment = d.environment;
                    tab.auth
                        .update(cx, |auth, _| auth.set_environment(d.environment));
                    tab
                })
            })
            .collect();
        if tab_list.is_empty() {
            tab_list.push(Self::make_blank_tab(split, window, cx));
        }
        let valid: Vec<TabId> = tab_list.iter().map(|t| t.read(cx).id).collect();
        let active_id = active.or_else(|| valid.first().copied());
        let by_id: HashMap<TabId, Entity<RequestTab>> = tab_list
            .iter()
            .map(|t| (t.read(cx).id, t.clone()))
            .collect();
        // A missing layout (older files) is a single pane in `tab_order`.
        let saved_layout = state
            .dock_layout
            .clone()
            .and_then(|layout| layout.reconcile(&valid))
            .unwrap_or_else(|| SavedDockNode::single(valid.clone(), active_id));

        let weak_ws = cx.entity().downgrade();
        let mut skin = None;
        let dock_area = cx.new(|cx| {
            let inner = DockSkin::new(cx);
            skin = Some(inner.clone());
            DockArea::new("workspace", Some(1), window, cx)
                .with_renderer(Rc::new(GetCatDockRenderer::new(inner, weak_ws)))
        });
        if let Some(skin) = skin {
            // Panes sit apart as cards, so dividers only show while hovered or dragged; the
            // dock collapse buttons have no role here.
            skin.set_split_divider_line_visible(false, cx);
            skin.set_toggle_button_visible(false, cx);
        }
        let layout = dock_sync::dock_layout_from_saved(&saved_layout, &by_id, cx);
        dock_area.update(cx, |area, cx| area.set_center(layout, window, cx));
        let (primary_node, focused_node) = {
            let panes = dock_area
                .read(cx)
                .layout(DockPlacement::Center)
                .map(dock_sync::panes)
                .unwrap_or_default();
            let holding = |tab_id: Option<TabId>| {
                let pid = PanelId::from(by_id.get(&tab_id?)?.entity_id());
                panes
                    .iter()
                    .find(|p| p.panels.contains(&pid))
                    .map(|p| p.node)
            };
            let primary = holding(dock_sync::primary_tab_of(&saved_layout))
                .or_else(|| panes.first().map(|p| p.node));
            (primary, holding(active_id).or(primary))
        };
        let (Some(primary_node), Some(focused_node)) = (primary_node, focused_node) else {
            // The dock area was just given at least one tab, so it has a pane.
            unreachable!("dock layout without panes");
        };

        let valid_set: HashSet<TabId> = valid.iter().copied().collect();
        let pinned_tabs: HashSet<TabId> = state
            .pinned_tabs
            .iter()
            .copied()
            .filter(|id| valid_set.contains(id))
            .collect();
        let overview_git = OverviewGitState {
            workspace_dir: None,
            status: None,
            inspection: None,
            in_progress_op: GitInProgressOp::None,
            rebase_in_progress: false,
            branches: Vec::new(),
            commits: Rc::new(Vec::new()),
            busy: None,
            pending_refresh: false,
            feedback: None,
            drawer_tab: GitDrawerTab::Changes,
            diff_pane_open: true,
            diff_view_mode: GitDiffViewMode::Semantic,
            show_raw_paths: false,
            graph_scope_only: true,
            selected_item: None,
            entity_diff: None,
            entity_diff_error: None,
            commit_detail: None,
            commit_detail_error: None,
            commit_input: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(tr!("collab_tools_ui.git.commit_placeholder"))
            }),
            quick_commit_input: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(tr!("git_workspace_ui.popover_quick_commit_placeholder"))
            }),
            branch_search_input: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(tr!("git_workspace_ui.popover_branch_search"))
            }),
            new_branch_input: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(tr!("git_workspace_ui.popover_new_branch_placeholder"))
            }),
            graph_filter_input: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(tr!("git_workspace_ui.graph_search_placeholder"))
            }),
            remote_origin_input: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(tr!("git_workspace_ui.branches_origin_placeholder"))
            }),
            synced_remote_origin: None,
            remote_origin_needs_sync: false,
            active_quick_popover: Rc::new(RefCell::new(None)),
            graph_scroll: UniformListScrollHandle::new(),
            raw_diff_scroll: UniformListScrollHandle::new(),
            task: None,
            detail_task: None,
        };

        let mut ws = Self {
            tabs: tab_list,
            active: 0,
            dock_area,
            primary_node,
            focused_node,
            sidebar_collapsed: state.sidebar_collapsed,
            sidebar_section: SidebarSection::default(),
            main_view: MainViewMode::Requests,
            overview_scroll: ScrollHandle::new(),
            overview_git,
            overview_open_seq: 0,
            sidebar_width: state.sidebar_width,
            middle_width: Rc::new(Cell::new(0.)),
            sidebar_overlay_focus: cx.focus_handle(),
            sidebar_overlay_prev_focus: None,
            sidebar_state: cx.new(|_| ResizableState::default()),
            panels_normalize_pending: true,
            theme: state.theme,
            split: state.split,
            saved: saved.clone(),
            saved_scroll: UniformListScrollHandle::new(),
            saved_search: cx.new(|cx| {
                InputState::new(window, cx).placeholder(tr!("sidebar.saved.search_placeholder"))
            }),
            expanded_folders: state.expanded_folders.iter().copied().collect(),
            selected_requests: BTreeSet::new(),
            pinned_tabs,
            visible_tree_rows: Rc::new(Vec::new()),
            visible_history: Rc::new(Vec::new()),
            last_persisted_workspace: RefCell::new(None),
            history: Rc::new(history),
            history_scroll: UniformListScrollHandle::new(),
            history_search: cx.new(|cx| {
                InputState::new(window, cx).placeholder(tr!("sidebar.history.search_placeholder"))
            }),
            history_query: HistoryQuery::default(),
            history_filter: HistoryFilter::default(),
            history_filters_open: false,
            history_view: HistoryViewMode::default(),
            running_scroll: ScrollHandle::new(),
            templates_scroll: ScrollHandle::new(),
            templates_search: cx.new(|cx| {
                InputState::new(window, cx).placeholder(tr!("sidebar.templates.search_placeholder"))
            }),
            templates_category: None,
            collapsed_template_categories: HashSet::new(),
            activity_tick_task: None,
            activity_ticking: false,
            runner_was_running: false,
            history_limit_task: None,
            heap_trim_task: None,
            tab_scroll: ScrollHandle::new(),
            tab_rows: state.tab_rows.clamp(1, MAX_TAB_ROWS),
            tab_page: 0,
            strip_width: Rc::new(Cell::new(0.)),
            tab_drag: TabDragState::default(),
            focus_handle: cx.focus_handle(),
            update_status: update::status(cx),
            code_sheet: None,
            curl_sheet: None,
            import_sheet: None,
            variables_sheet: None,
            folder_settings_sheet: None,
            global_headers_sheet: None,
            cookies_sheet: None,
            compare_sheet: None,
            runner_sheet: None,
            schedules: cx
                .new(|cx| SchedulesState::from_loaded(loaded_schedules, saved.clone(), cx)),
            schedules_sheet: None,
            last_paused_schedules: Vec::new(),
            model_compare_sheet: None,
            mock_proxy_sheet: None,
            palette: None,
            palette_open: false,
            compare_mark: None,
            open_tool: None,
            tool_drawer_focus: cx.focus_handle(),
            tool_drawer_prev_focus: None,
            last_open_tool: None,
            mcp_server_open: false,
            mcp_server_sheet: None,
            mcp_server_drawer_focus: cx.focus_handle(),
            mcp_server_drawer_prev_focus: None,
            git_drawer_open: false,
            git_drawer_focus: cx.focus_handle(),
            git_drawer_prev_focus: None,
            mcp_cli_detected: None,
            title_editor: cx.new(|cx| InputState::new(window, cx)),
            editing_title: None,
            _subs: Vec::new(),
        };

        // 标题行改名：回车或失焦提交（Esc 取消走 `render_title`里的 action，不经过这里）
        let title_editor = ws.title_editor.clone();
        ws._subs.push(cx.subscribe_in(
            &title_editor,
            window,
            |this, _, event: &InputEvent, _, cx| {
                if matches!(event, InputEvent::PressEnter { .. } | InputEvent::Blur) {
                    this.commit_title_edit(cx);
                }
            },
        ));

        ws.rebuild_tree_rows(cx);
        ws.refilter_history();
        let schedules_entity = ws.schedules.clone();
        ws._subs.push(cx.subscribe_in(
            &schedules_entity,
            window,
            |this, _, event: &SchedulesEvent, window, cx| match event {
                SchedulesEvent::Changed => {
                    this.sync_activity_ticker(cx);
                    cx.notify();
                }
                SchedulesEvent::RunCompleted {
                    workspace_token,
                    task_id,
                    task_name,
                    record,
                    history_entries,
                    history_bodies,
                    var_updates,
                    notify_failure,
                    ..
                } => {
                    if !workspaces::is_token_current(cx, *workspace_token) {
                        return;
                    }
                    if let Some(store) = store(cx) {
                        for (id, bytes) in history_bodies {
                            store.write_history_body(*id, bytes.clone());
                        }
                    }
                    for entry in history_entries {
                        this.record_history(entry.clone(), cx);
                    }
                    if let Some(boxed) = var_updates {
                        let (before, after) = boxed.as_ref();
                        let mut after_mut = after.clone();
                        variables::update(cx, |current| {
                            getcat_core::runner::merge_variable_changes(
                                current,
                                before,
                                &mut after_mut,
                            );
                        });
                    }
                    if *notify_failure {
                        let detail = record
                            .error
                            .clone()
                            .or_else(|| record.status.map(|s| format!("HTTP {s}")))
                            .unwrap_or_else(|| "error".to_string());
                        let task_id = *task_id;
                        let weak = cx.entity().downgrade();
                        let sent_system = crate::state::notifications::push_background_system::<
                            ScheduleFailureNotification,
                        >(
                            task_id.to_string(),
                            tr!(
                                "notifications.schedule_failed_title",
                                name = task_name.clone()
                            ),
                            detail.clone().into(),
                            move |window, cx| {
                                if let Some(ws) = weak.upgrade() {
                                    ws.update(cx, |ws, cx| {
                                        ws.open_schedules(Some(task_id), window, cx);
                                    });
                                }
                            },
                            window,
                            cx,
                        );
                        if !sent_system {
                            window.push_notification(
                                gpui_kit::component::notification::Notification::error(tr!(
                                    "schedules.run_failed_toast",
                                    name = task_name.clone(),
                                    detail = detail
                                )),
                                cx,
                            );
                        }
                    }
                    this.sync_activity_ticker(cx);
                    cx.notify();
                }
            },
        ));
        ws.prune_history_bodies(cx);
        // 「保留条数」调小后生效。要去抖：数字框每按一个键就写一次设置（输入 500 时会先经过
        // 被夹到 10 的「5」），立刻截断会把历史永久删掉
        ws._subs
            .push(cx.observe_global::<settings::SettingsHandle>(|this, cx| {
                this.schedule_history_limit(cx)
            }));
        let history_search = ws.history_search.clone();
        ws._subs.push(cx.subscribe_in(
            &history_search,
            window,
            |this, input, event: &InputEvent, _, cx| {
                if matches!(event, InputEvent::Change) {
                    let text = input.read(cx).value().to_string();
                    this.apply_history_filter(&text, cx);
                }
            },
        ));
        let saved_search = ws.saved_search.clone();
        ws._subs.push(cx.subscribe_in(
            &saved_search,
            window,
            |this, _, event: &InputEvent, _, cx| {
                if matches!(event, InputEvent::Change) {
                    this.rebuild_tree_rows(cx);
                    this.saved_scroll
                        .scroll_to_item(0, gpui_kit::ScrollStrategy::Top);
                    cx.notify();
                }
            },
        ));
        let templates_search = ws.templates_search.clone();
        ws._subs.push(cx.subscribe_in(
            &templates_search,
            window,
            |this, _, event: &InputEvent, _, cx| {
                if matches!(event, InputEvent::Change) {
                    this.templates_scroll.set_offset(point(px(0.), px(0.)));
                    cx.notify();
                }
            },
        ));
        ws._subs
            .push(cx.observe_global_in::<Locale>(window, |this, window, cx| {
                this.history_search.update(cx, |s, cx| {
                    s.set_placeholder(tr!("sidebar.history.search_placeholder"), window, cx)
                });
                this.templates_search.update(cx, |s, cx| {
                    s.set_placeholder(tr!("sidebar.templates.search_placeholder"), window, cx)
                });
                this.saved_search.update(cx, |s, cx| {
                    s.set_placeholder(tr!("sidebar.saved.search_placeholder"), window, cx)
                });
                this.overview_git.commit_input.update(cx, |s, cx| {
                    s.set_placeholder(tr!("collab_tools_ui.git.commit_placeholder"), window, cx)
                });
                this.overview_git.quick_commit_input.update(cx, |s, cx| {
                    s.set_placeholder(
                        tr!("git_workspace_ui.popover_quick_commit_placeholder"),
                        window,
                        cx,
                    )
                });
                this.overview_git.branch_search_input.update(cx, |s, cx| {
                    s.set_placeholder(tr!("git_workspace_ui.popover_branch_search"), window, cx)
                });
                this.overview_git.new_branch_input.update(cx, |s, cx| {
                    s.set_placeholder(
                        tr!("git_workspace_ui.popover_new_branch_placeholder"),
                        window,
                        cx,
                    )
                });
                this.overview_git.graph_filter_input.update(cx, |s, cx| {
                    s.set_placeholder(tr!("git_workspace_ui.graph_search_placeholder"), window, cx)
                });
                this.overview_git.remote_origin_input.update(cx, |s, cx| {
                    s.set_placeholder(
                        tr!("git_workspace_ui.branches_origin_placeholder"),
                        window,
                        cx,
                    )
                });
            }));

        for input in [
            ws.overview_git.branch_search_input.clone(),
            ws.overview_git.graph_filter_input.clone(),
        ] {
            ws._subs
                .push(cx.subscribe(&input, |_, _, ev: &InputEvent, cx| {
                    if matches!(ev, InputEvent::Change) {
                        cx.notify();
                    }
                }));
        }
        let commit_input = ws.overview_git.commit_input.clone();
        ws._subs.push(cx.subscribe_in(
            &commit_input,
            window,
            |this, _, ev: &InputEvent, window, cx| match ev {
                InputEvent::Change => cx.notify(),
                InputEvent::PressEnter {
                    secondary: false, ..
                } => {
                    let has_entries = this
                        .overview_git
                        .status
                        .as_ref()
                        .is_some_and(|s| !s.entries.is_empty());
                    if has_entries && !this.overview_git.has_active_conflicts() {
                        this.git_commit_with_options(false, false, window, cx);
                    }
                }
                _ => {}
            },
        ));
        let quick_commit_input = ws.overview_git.quick_commit_input.clone();
        ws._subs.push(cx.subscribe_in(
            &quick_commit_input,
            window,
            |this, _, ev: &InputEvent, window, cx| match ev {
                InputEvent::Change => cx.notify(),
                InputEvent::PressEnter {
                    secondary: false, ..
                } => {
                    let has_entries = this
                        .overview_git
                        .status
                        .as_ref()
                        .is_some_and(|s| !s.entries.is_empty());
                    if has_entries && !this.overview_git.has_active_conflicts() {
                        this.git_commit_with_options(true, false, window, cx);
                    }
                }
                _ => {}
            },
        ));
        let remote_origin_input = ws.overview_git.remote_origin_input.clone();
        ws._subs.push(cx.subscribe(
            &remote_origin_input,
            |this, _, ev: &InputEvent, cx| match ev {
                InputEvent::Change => cx.notify(),
                InputEvent::PressEnter {
                    secondary: false, ..
                } => {
                    this.git_save_remote_origin_action(cx);
                }
                _ => {}
            },
        ));
        let new_branch_input = ws.overview_git.new_branch_input.clone();
        ws._subs.push(cx.subscribe_in(
            &new_branch_input,
            window,
            |this, _, ev: &InputEvent, window, cx| match ev {
                InputEvent::Change => cx.notify(),
                InputEvent::PressEnter {
                    secondary: false, ..
                } => {
                    this.git_create_branch_from_input(None, window, cx);
                }
                _ => {}
            },
        ));
        if ws.active_git_workspace_dir(cx).is_some() {
            ws.refresh_overview_git_status(cx);
        }

        // Anything starting or stopping (requests, sessions, diagnostics) refreshes the running list.
        ws._subs
            .push(cx.observe_global::<ActivityPulse>(|this, cx| {
                this.sync_activity_ticker(cx);
                cx.notify();
            }));
        // 任意 Tab 发出请求 → 重绘图标栏，让 logo 晃一下（见 `ui::sidebar::render_logo`）
        ws._subs
            .push(cx.observe_global::<SendPulse>(|_, cx| cx.notify()));
        // Re-render workspace chrome (e.g. tool-rail split indicator) when a tab crosses narrow threshold.
        ws._subs
            .push(cx.observe_global::<PaneLayoutPulse>(|_, cx| cx.notify()));
        // 任意 Tab 完成请求（成功或非取消失败）→ 追加进历史记录并落盘。
        // 必须用 `try_global` 只读借出 + `RefCell::borrow_mut` 排空；不能用 `default_global` /
        // `global_mut`，否则 GPUI 会把全局再次标脏，导致 `observe_global` 无限自触发。
        ws._subs.push(
            cx.observe_global_in::<CompletedRequest>(window, |this, window, cx| {
                let entries: Vec<HistoryEntry> = cx
                    .try_global::<CompletedRequest>()
                    .map(|queue| queue.0.borrow_mut().drain(..).collect())
                    .unwrap_or_default();
                if workspaces::is_switching(cx) {
                    return;
                }
                let threshold_ms =
                    crate::state::notifications::LONG_REQUEST_NOTIFY_THRESHOLD.as_millis() as u64;
                for entry in entries {
                    if entry.schedule_id.is_none() && entry.duration_ms >= threshold_ms {
                        let entry_id = entry.id;
                        let name = entry
                            .saved_name
                            .clone()
                            .filter(|s| !s.trim().is_empty())
                            .unwrap_or_else(|| {
                                let target = entry.display_target();
                                if target.trim().is_empty() {
                                    entry.draft.method.as_str().to_string()
                                } else {
                                    format!("{} {}", entry.draft.method.as_str(), target)
                                }
                            });
                        let title = if entry.is_error() {
                            tr!("notifications.request_failed_title", name = name)
                        } else {
                            tr!("notifications.request_done_title", name = name)
                        };
                        let duration = crate::ui::format_duration(
                            std::time::Duration::from_millis(entry.duration_ms),
                        );
                        let body = match (&entry.error, entry.status) {
                            (Some(err), _) => tr!(
                                "notifications.request_failed_body",
                                detail = err.clone(),
                                duration = duration
                            ),
                            (None, Some(code)) => tr!(
                                "notifications.request_done_body",
                                status = code.to_string(),
                                duration = duration
                            ),
                            (None, None) => tr!(
                                "notifications.request_done_body",
                                status = entry
                                    .status_label
                                    .clone()
                                    .unwrap_or_else(|| "OK".to_string()),
                                duration = duration
                            ),
                        };
                        let weak = cx.entity().downgrade();
                        crate::state::notifications::push_background_system::<
                            LongRequestNotification,
                        >(
                            entry_id.to_string(),
                            title,
                            body,
                            move |window, cx| {
                                if let Some(ws) = weak.upgrade() {
                                    ws.update(cx, |ws, cx| {
                                        ws.open_history_entry(entry_id, window, cx);
                                    });
                                }
                            },
                            window,
                            cx,
                        );
                    }
                    this.record_history(entry, cx);
                }
                // 响应里的 Set-Cookie 已在 tokio 线程上进了罐，这里顺手落盘
                cookies::persist_if_changed(cx);
                oauth::persist_if_changed(cx);
            }),
        );
        // Saved response example mutations & example-vs-current diffs queued by RequestTab.
        ws._subs.push(
            cx.observe_global_in::<ExampleActionQueue>(window, |this, window, cx| {
                let actions: Vec<ExampleAction> = cx
                    .try_global::<ExampleActionQueue>()
                    .map(|queue| queue.0.borrow_mut().drain(..).collect())
                    .unwrap_or_default();
                if workspaces::is_switching(cx) {
                    return;
                }
                for action in actions {
                    match action {
                        ExampleAction::Save { saved_id, example } => {
                            this.save_response_example(saved_id, example, cx);
                        }
                        ExampleAction::Delete {
                            saved_id,
                            example_id,
                        } => {
                            this.delete_response_example(saved_id, example_id, cx);
                        }
                        ExampleAction::CompareWithCurrent { example } => {
                            this.compare_example_with_current(example, window, cx);
                        }
                    }
                }
            }),
        );
        // 更新器状态变化 → 刷新状态栏提示；设置对话框层在本实体的 render 里，同一次 notify 也刷新「关于」页
        if let Some(updater) = update::updater(cx) {
            ws._subs.push(cx.observe(&updater, |this, updater, cx| {
                this.update_status = updater.read(cx).status().clone();
                cx.notify();
            }));
        }
        // 变量表可能在别处被改（前置 / 后置操作写回、抽屉里切换 / 删除环境）：
        // 标签栏的环境切换器直接读全局，不订阅就画面滞后到下一次任意重绘。
        ws._subs.push(
            cx.observe_global_in::<variables::VariablesHandle>(window, |_this, _window, cx| {
                cx.notify()
            }),
        );
        // 文件夹树同理：侧栏、URL 栏的文件夹路径都直接读全局
        ws._subs
            .push(cx.observe_global_in::<collections::CollectionsHandle>(
                window,
                |this, _window, cx| {
                    this.rebuild_tree_rows(cx);
                    cx.notify();
                },
            ));
        // Refresh codegen and request previews when workspace metadata (including global headers) changes.
        ws._subs
            .push(cx.observe_global_in::<workspaces::WorkspacesHandle>(
                window,
                |this, window, cx| {
                    if this.open_tool == Some(ToolSection::CodeGen) {
                        this.refresh_code_sheet(window, cx);
                    }
                    cx.notify();
                },
            ));

        // The dock area reports every edit; the tab order, active tab and persisted layout follow.
        let dock_area = ws.dock_area.clone();
        ws._subs.push(cx.subscribe_in(
            &dock_area,
            window,
            |this, _, event: &DockEvent, window, cx| {
                if matches!(event, DockEvent::LayoutChanged) {
                    this.sync_from_dock(window, cx);
                }
            },
        ));
        // `tabs` came out in dock order already; the active tab is the focused pane's.
        let infos = ws.center_panes(cx);
        ws.tabs = {
            let mut by_panel: HashMap<PanelId, Entity<RequestTab>> = ws
                .tabs
                .iter()
                .map(|t| (PanelId::from(t.entity_id()), t.clone()))
                .collect();
            let mut ordered = Vec::with_capacity(by_panel.len());
            for pane in infos
                .iter()
                .filter(|p| p.node == primary_node)
                .chain(infos.iter().filter(|p| p.node != primary_node))
            {
                for pid in &pane.panels {
                    if let Some(tab) = by_panel.remove(pid) {
                        ordered.push(tab);
                    }
                }
            }
            ordered
        };
        ws.active = infos
            .iter()
            .find(|p| p.node == focused_node)
            .and_then(PaneInfo::active_panel)
            .and_then(|pid| {
                ws.tabs
                    .iter()
                    .position(|t| PanelId::from(t.entity_id()) == pid)
            })
            .unwrap_or(0);
        ws.active_tab().update(cx, |t, cx| t.focus_url(window, cx));

        // 恢复出来的激活标签可能在很靠后的位置：光设 `active` 是不够的，标签栏还得滚 / 翻过去。
        // 但这两件事都要等布局算完才做得准，所以推迟到首帧之后（见函数注释）；只有一个标签时无需额外重绘。
        if ws.tabs.len() > 1 {
            Self::reveal_active_tab_after_first_frame(window, cx);
        }

        apply_theme(ws.theme, Some(window), cx);
        // 跟随系统：系统外观变化时重新同步（固定明 / 暗时忽略）
        let weak = cx.entity().downgrade();
        ws._subs
            .push(window.observe_window_appearance(move |window, cx| {
                if let Some(ws) = weak.upgrade()
                    && ws.read(cx).theme == ThemePref::System
                {
                    apply_theme(ThemePref::System, Some(window), cx);
                }
            }));
        let weak_a11y = cx.entity().downgrade();
        ws._subs.push(
            cx.observe_global_in::<crate::accessibility::SystemAccessibility>(
                window,
                move |_, window, cx| {
                    if let Some(ws) = weak_a11y.upgrade()
                        && ws.read(cx).theme == ThemePref::System
                    {
                        apply_theme(ThemePref::System, Some(window), cx);
                    }
                },
            ),
        );
        ws
    }

    /// 当前 Tab。`tabs` 永不为空（关掉最后一个会立刻新建）；`active` 若越界则夹到末尾而不是 panic。
    pub fn active_tab(&self) -> Entity<RequestTab> {
        let ix = self.active.min(self.tabs.len().saturating_sub(1));
        self.tabs[ix].clone()
    }

    #[cfg(test)]
    pub fn tab_count(&self) -> usize {
        self.tabs.len()
    }

    #[cfg(test)]
    pub fn tab_at(&self, ix: usize) -> Entity<RequestTab> {
        self.tabs[ix].clone()
    }

    pub fn sidebar_collapsed(&self) -> bool {
        self.sidebar_collapsed
    }

    pub fn sidebar_section(&self) -> SidebarSection {
        self.sidebar_section
    }

    pub fn main_view(&self) -> MainViewMode {
        self.main_view
    }

    /// Returns `true` when the workspace shows the unobstructed main Requests view with the left
    /// sidebar panel and all slide-over drawers collapsed (matching the initial startup state).
    pub fn is_clean_main_view(&self) -> bool {
        self.main_view == MainViewMode::Requests
            && self.sidebar_collapsed
            && !self.git_drawer_open
            && !self.mcp_server_open
            && self.open_tool.is_none()
    }

    /// Resets the window to the clean initial Requests interface: closes any open slide-over
    /// drawers, collapses the left sidebar panel (overlay or docked), switches `main_view` back to
    /// `MainViewMode::Requests`, and ensures keyboard focus stays inside the main workspace.
    pub fn return_to_main_view(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut changed = false;

        if self.open_tool.is_some() {
            self.close_tool_sheet(window, cx);
            changed = true;
        }
        if self.git_drawer_open {
            self.close_git_drawer(window, cx);
            changed = true;
        }
        if self.mcp_server_open {
            self.close_mcp_server_drawer(window, cx);
            changed = true;
        }

        if !self.sidebar_collapsed {
            if self.sidebar_uses_overlay() {
                self.close_sidebar_overlay(window, cx);
            } else {
                let sidebar_input_focused = [
                    &self.saved_search,
                    &self.history_search,
                    &self.templates_search,
                ]
                .into_iter()
                .any(|input| input.read(cx).focus_handle(cx).is_focused(window));
                self.sidebar_collapsed = true;
                self.sidebar_overlay_prev_focus = None;
                if sidebar_input_focused {
                    self.focus_handle.focus(window, cx);
                }
                self.sync_activity_ticker(cx);
                self.persist_workspace(cx);
            }
            changed = true;
        }

        if self.main_view != MainViewMode::Requests {
            self.main_view = MainViewMode::Requests;
            self.focus_handle.focus(window, cx);
            changed = true;
        } else if !window
            .focused(cx)
            .is_some_and(|h| h.is_rendered(window) && self.focus_handle.contains(&h, window))
        {
            self.focus_handle.focus(window, cx);
        }

        if changed {
            cx.notify();
        }
    }

    /// Toggles between the main Requests workspace and the Workspace Overview page without
    /// altering open request tabs or dock splits.
    #[cfg(test)]
    pub fn toggle_workspace_overview(&mut self, cx: &mut Context<Self>) {
        if self.main_view == MainViewMode::WorkspaceOverview {
            self.show_requests_view(cx);
        } else {
            self.open_workspace_overview(cx);
        }
    }

    /// Window-aware variant of [`Self::toggle_workspace_overview`] for the left-rail button:
    /// dismisses any covering slide-over drawers first so Workspace Overview is never opened
    /// behind an opaque drawer backdrop.
    pub fn toggle_workspace_overview_in(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let had_covering_drawer = self.open_tool.is_some()
            || self.git_drawer_open
            || self.mcp_server_open
            || (!self.sidebar_collapsed && self.sidebar_uses_overlay());
        if self.open_tool.is_some() {
            self.close_tool_sheet(window, cx);
        }
        if self.git_drawer_open {
            self.close_git_drawer(window, cx);
        }
        if self.mcp_server_open {
            self.close_mcp_server_drawer(window, cx);
        }
        self.collapse_sidebar_if_overlay(window, cx);

        if self.main_view != MainViewMode::WorkspaceOverview {
            self.open_workspace_overview(cx);
        } else if !had_covering_drawer {
            self.show_requests_view(cx);
        }
    }

    pub fn open_workspace_overview(&mut self, cx: &mut Context<Self>) {
        if self.main_view != MainViewMode::WorkspaceOverview {
            self.main_view = MainViewMode::WorkspaceOverview;
            self.overview_open_seq = self.overview_open_seq.wrapping_add(1);
            self.overview_scroll.set_offset(point(px(0.), px(0.)));
            if self.active_git_workspace_dir(cx).is_some() {
                self.refresh_overview_git_status(cx);
            }
            cx.notify();
        }
    }

    pub fn show_requests_view(&mut self, cx: &mut Context<Self>) {
        if self.main_view != MainViewMode::Requests {
            self.main_view = MainViewMode::Requests;
            cx.notify();
        }
    }

    /// Expands the Saved sidebar tree and reveals `folder_id` (plus its ancestors).
    pub fn reveal_folder_in_sidebar(&mut self, folder_id: Ulid, cx: &mut Context<Self>) {
        let chain = collections::collections(cx).chain(Some(folder_id));
        self.expanded_folders.extend(chain);
        self.sidebar_section = SidebarSection::Saved;
        self.sidebar_collapsed = false;
        self.reset_workspace_panels(cx);
        self.rebuild_tree_rows(cx);
        self.sync_activity_ticker(cx);
        self.persist_workspace(cx);
        cx.notify();
    }

    /// Opens the Workspaces management dialog directly on a specific subpage for the active workspace.
    pub fn open_workspaces_dialog_page(
        &mut self,
        tab: crate::ui::workspace_dialog::WorkspaceDialogTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        crate::ui::workspace_dialog::open_workspaces_dialog(cx.entity(), tab, window, cx);
    }

    /// Effective preferred sidebar width (clamped to valid drag bounds).
    pub(crate) fn preferred_sidebar_width(&self) -> f32 {
        self.sidebar_width
            .unwrap_or(SIDEBAR_DEFAULT_WIDTH)
            .clamp(SIDEBAR_MIN_WIDTH, SIDEBAR_MAX_WIDTH)
    }

    /// True when the workspace middle area is too narrow to dock the sidebar beside the URL bar.
    pub(crate) fn sidebar_uses_overlay(&self) -> bool {
        sidebar_uses_overlay(self.middle_width.get(), self.preferred_sidebar_width())
    }

    pub(crate) fn sidebar_overlay_width(&self) -> f32 {
        overlay_sidebar_width(self.middle_width.get(), self.preferred_sidebar_width())
    }

    /// 图标栏点击：点当前展开的功能 → 收起；点别的（或收起状态下点任一个）→ 展开并切到它。
    pub fn open_sidebar_section(&mut self, section: SidebarSection, cx: &mut Context<Self>) {
        if !self.sidebar_collapsed && self.sidebar_section == section {
            self.sidebar_collapsed = true;
        } else {
            self.sidebar_section = section;
            self.sidebar_collapsed = false;
            self.reset_workspace_panels(cx);
        }
        self.sync_activity_ticker(cx);
        self.persist_workspace(cx);
        cx.notify();
    }

    /// Window-aware variant of [`Self::open_sidebar_section`]: captures and restores focus when
    /// the sidebar opens or closes as a narrow-window overlay.
    pub fn open_sidebar_section_in(
        &mut self,
        section: SidebarSection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let closing = !self.sidebar_collapsed && self.sidebar_section == section;
        if closing {
            if self.sidebar_uses_overlay() {
                self.close_sidebar_overlay(window, cx);
                return;
            }
            self.sidebar_collapsed = true;
        } else {
            let was_collapsed = self.sidebar_collapsed;
            self.sidebar_section = section;
            self.sidebar_collapsed = false;
            if self.sidebar_uses_overlay() {
                if was_collapsed {
                    self.capture_sidebar_overlay_focus(window, cx);
                }
                self.sidebar_overlay_focus.focus(window, cx);
            } else {
                self.reset_workspace_panels(cx);
            }
        }
        self.sync_activity_ticker(cx);
        self.persist_workspace(cx);
        cx.notify();
    }

    fn capture_sidebar_overlay_focus(&mut self, window: &Window, cx: &App) {
        self.sidebar_overlay_prev_focus = window
            .focused(cx)
            .filter(|h| {
                h.is_rendered(window)
                    && self.focus_handle.contains(h, window)
                    && !self.sidebar_overlay_focus.contains(h, window)
            })
            .map(|h| h.downgrade());
    }

    /// Closes the narrow-window overlay sidebar and restores focus to the control that was
    /// focused before the overlay opened.
    pub fn close_sidebar_overlay(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.sidebar_collapsed {
            self.sidebar_collapsed = true;
            let restored = self
                .sidebar_overlay_prev_focus
                .take()
                .and_then(|weak| weak.upgrade())
                .filter(|h| h.is_rendered(window) && self.focus_handle.contains(h, window));
            if let Some(prev) = restored {
                prev.focus(window, cx);
            } else {
                self.focus_handle.focus(window, cx);
            }
            self.sync_activity_ticker(cx);
            self.persist_workspace(cx);
            cx.notify();
        }
    }

    /// Auto-collapses the sidebar when an item is opened while in narrow-window overlay mode so
    /// the user immediately sees the active request URL bar and content.
    fn collapse_sidebar_if_overlay(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.sidebar_collapsed && self.sidebar_uses_overlay() {
            self.sidebar_collapsed = true;
            self.sidebar_overlay_prev_focus = None;
            self.sync_activity_ticker(cx);
            self.persist_workspace(cx);
            // Move focus off the dismissed overlay so keyboard shortcuts keep working in the tab.
            if window
                .focused(cx)
                .is_some_and(|h| self.sidebar_overlay_focus.contains(&h, window))
            {
                self.focus_handle.focus(window, cx);
            }
            cx.notify();
        }
    }

    pub fn open_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        open_settings(cx.entity(), window, cx);
    }

    /// 打开设置并停在指定页（状态栏的更新提示 → 「关于」）。
    pub fn open_settings_page(
        &mut self,
        page: SettingsPage,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        open_settings_page(cx.entity(), page, window, cx);
    }

    #[cfg(test)]
    pub fn sidebar_width(&self) -> Option<f32> {
        self.sidebar_width
    }

    /// 测试用：`ResizableState` 记下的各 panel 宽度，用来钉住侧栏不会被比例重分配压窄。
    #[cfg(test)]
    pub fn sidebar_panel_sizes(&self, cx: &App) -> Vec<f32> {
        self.sidebar_state
            .read(cx)
            .sizes()
            .iter()
            .copied()
            .map(f32::from)
            .collect()
    }

    pub fn update_status(&self) -> &UpdateStatus {
        &self.update_status
    }

    pub fn theme(&self) -> ThemePref {
        self.theme
    }

    /// A fresh empty tab that lives in no pane yet. Its draft is written right away so a restart
    /// finds it in `tab_order`.
    fn make_blank_tab(
        split: SplitDirection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<RequestTab> {
        let tab = cx.new(|cx| {
            let mut tab = RequestTab::new(Ulid::generate(), window, cx);
            tab.split = split;
            tab
        });
        tab.update(cx, |t, cx| t.save_draft_now(cx));
        tab
    }

    /// Builds a new tab pre-populated with `draft` and configured via `configure`, writing its
    /// draft snapshot once (without spawning a debounce timer or writing an empty draft first).
    fn make_tab_with_draft(
        split: SplitDirection,
        draft: &RequestDraft,
        configure: impl FnOnce(&mut RequestTab, &mut Window, &mut Context<RequestTab>),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<RequestTab> {
        let tab = cx.new(|cx| {
            let mut tab = RequestTab::new(Ulid::generate(), window, cx);
            tab.split = split;
            tab.load_draft(draft, window, cx);
            configure(&mut tab, window, cx);
            tab
        });
        tab.update(cx, |t, cx| t.save_draft_now(cx));
        tab
    }

    /// Opens a new tab pre-populated with `draft` at the end of the focused pane, focusing its
    /// URL input and revealing it in the tab strip.
    fn open_tab_with_draft(
        &mut self,
        draft: &RequestDraft,
        configure: impl FnOnce(&mut RequestTab, &mut Window, &mut Context<RequestTab>),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let tab = Self::make_tab_with_draft(self.split, draft, configure, window, cx);
        self.place_tab(
            tab.clone(),
            TabPlacement::PaneEnd(self.focused_node),
            window,
            cx,
        );
        tab.update(cx, |t, cx| t.focus_url(window, cx));
        self.reveal_active_tab(cx);
        cx.notify();
    }

    /// Every pane of the main area in layout order (left / top first).
    pub(crate) fn center_panes(&self, cx: &App) -> Vec<PaneInfo> {
        self.dock_area
            .read(cx)
            .layout(DockPlacement::Center)
            .map(dock_sync::panes)
            .unwrap_or_default()
    }

    /// The pane holding `tab`, and the tab's position inside it.
    fn pane_of_tab(&self, tab: &Entity<RequestTab>, cx: &App) -> Option<(PaneInfo, usize)> {
        let pid = PanelId::from(tab.entity_id());
        self.center_panes(cx).into_iter().find_map(|pane| {
            let ix = pane.panels.iter().position(|p| *p == pid)?;
            Some((pane, ix))
        })
    }

    pub(crate) fn primary_node(&self) -> NodeId {
        self.primary_node
    }

    pub(crate) fn focused_node(&self) -> NodeId {
        self.focused_node
    }

    /// Whether the main area holds more than one pane.
    pub(crate) fn is_split(&self, cx: &App) -> bool {
        self.center_panes(cx).len() > 1
    }

    #[cfg(test)]
    pub fn pane_count(&self, cx: &App) -> usize {
        self.center_panes(cx).len()
    }

    /// The tabs shown in the full-width primary strip, in strip order.
    pub(crate) fn primary_tabs(&self, cx: &App) -> Vec<Entity<RequestTab>> {
        let Some(pane) = self
            .center_panes(cx)
            .into_iter()
            .find(|p| p.node == self.primary_node)
        else {
            return Vec::new();
        };
        pane.panels
            .iter()
            .filter_map(|pid| {
                self.tabs
                    .iter()
                    .find(|t| PanelId::from(t.entity_id()) == *pid)
                    .cloned()
            })
            .collect()
    }

    /// Position of the primary strip's selected tab within the strip.
    pub(crate) fn primary_selected_ix(&self, cx: &App) -> usize {
        self.center_panes(cx)
            .into_iter()
            .find(|p| p.node == self.primary_node)
            .map(|p| p.active_ix.min(p.panels.len().saturating_sub(1)))
            .unwrap_or(0)
    }

    /// Brings the workspace's own bookkeeping (tab order, active tab, focused / primary pane,
    /// persisted layout) back in line with the dock area. Idempotent: events from the dock area
    /// arrive after the edit that caused them, so it is safe to call both explicitly and from
    /// the `LayoutChanged` subscription.
    pub(crate) fn sync_from_dock(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let infos = self.center_panes(cx);
        let prev_primary = self.primary_node;
        let prev_focused = self.focused_node;
        let prev_active = self.active;
        let prev_tab_page = self.tab_page;
        if !infos.iter().any(|p| p.node == self.primary_node)
            && let Some(first) = infos.first()
        {
            self.primary_node = first.node;
        }
        if !infos.iter().any(|p| p.node == self.focused_node) {
            self.focused_node = self.primary_node;
        }

        // Canonical order: the primary pane's tabs first, then the other panes in layout order.
        let mut by_panel: HashMap<PanelId, Entity<RequestTab>> = self
            .tabs
            .iter()
            .map(|t| (PanelId::from(t.entity_id()), t.clone()))
            .collect();
        let primary = self.primary_node;
        let mut ordered = Vec::with_capacity(by_panel.len());
        for pane in infos
            .iter()
            .filter(|p| p.node == primary)
            .chain(infos.iter().filter(|p| p.node != primary))
        {
            for pid in &pane.panels {
                if let Some(tab) = by_panel.remove(pid) {
                    ordered.push(tab);
                }
            }
        }
        let closed_any = !by_panel.is_empty();
        // Tabs the dock no longer holds were closed: closing a tab deletes its draft.
        for (_, gone) in by_panel {
            let gone_id = gone.read(cx).id;
            self.pinned_tabs.remove(&gone_id);
            if let Some(store) = store(cx) {
                store.delete_draft(gone_id);
            }
        }
        if closed_any {
            self.schedule_heap_trim(cx);
        }
        let tabs_changed = ordered.len() != self.tabs.len()
            || ordered
                .iter()
                .zip(self.tabs.iter())
                .any(|(a, b)| a.entity_id() != b.entity_id());
        self.tabs = ordered;
        if self.tabs.is_empty() {
            // The workspace never shows an empty window: closing the last tab opens a new one.
            self.new_tab(window, cx);
            return;
        }

        let active_panel = infos
            .iter()
            .find(|p| p.node == self.focused_node)
            .and_then(PaneInfo::active_panel);
        self.active = active_panel
            .and_then(|pid| {
                self.tabs
                    .iter()
                    .position(|t| PanelId::from(t.entity_id()) == pid)
            })
            .unwrap_or(0);

        let primary_tab_count = infos
            .iter()
            .find(|p| p.node == self.primary_node)
            .map_or(0, |p| p.panels.len());
        let per_page = tabs_per_page(self.strip_width.get(), self.tab_rows);
        let pages = page_count(primary_tab_count, per_page);
        self.tab_page = self.tab_page.min(pages.saturating_sub(1));
        let changed = closed_any
            || tabs_changed
            || self.primary_node != prev_primary
            || self.focused_node != prev_focused
            || self.active != prev_active
            || self.tab_page != prev_tab_page;
        let persisted = self.persist_workspace(cx);
        if changed || persisted {
            self.sync_activity_ticker(cx);
            cx.notify();
        }
    }

    /// Puts `tab` into the dock area where `at` says, focuses the pane that now holds it and
    /// makes it the active tab.
    fn place_tab(
        &mut self,
        tab: Entity<RequestTab>,
        at: TabPlacement,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.main_view = MainViewMode::Requests;
        let pid = PanelId::from(tab.entity_id());
        self.tabs.push(tab.clone());
        // `add_panel_view` always lands in the first pane; move from there when needed.
        let first = self
            .dock_area
            .read(cx)
            .layout(DockPlacement::Center)
            .and_then(|tree| dock_sync::left_top_pane(tree.root()));
        self.dock_area.update(cx, |area, cx| {
            area.add_panel_view(
                panel_handle(tab.clone()),
                DockPlacement::Center,
                None,
                window,
                cx,
            );
            let target = match at {
                TabPlacement::PaneEnd(node) if Some(node) == first => None,
                TabPlacement::PaneEnd(node) => Some(InsertTarget::Tabs {
                    node,
                    ix: None,
                    activate: true,
                }),
                TabPlacement::InPane { node, ix } => Some(InsertTarget::Tabs {
                    node,
                    ix: Some(ix),
                    activate: true,
                }),
                TabPlacement::Beside { node, placement } => Some(InsertTarget::Split {
                    node,
                    placement,
                    size: None,
                }),
            };
            if let Some(target) = target {
                area.move_panel(pid, target, window, cx);
            }
        });
        if let Some(node) = self
            .dock_area
            .read(cx)
            .layout(DockPlacement::Center)
            .and_then(|tree| tree.find_panel_node(pid))
        {
            self.focused_node = node;
        }
        self.sync_from_dock(window, cx);
    }

    /// Opens a new empty tab in the pane that has focus.
    pub fn new_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.new_tab_in_pane(self.focused_node, window, cx);
    }

    /// Opens a new empty tab at the end of pane `node`.
    pub fn new_tab_in_pane(&mut self, node: NodeId, window: &mut Window, cx: &mut Context<Self>) {
        let tab = Self::make_blank_tab(self.split, window, cx);
        self.place_tab(tab.clone(), TabPlacement::PaneEnd(node), window, cx);
        tab.update(cx, |t, cx| t.focus_url(window, cx));
        self.reveal_active_tab(cx);
        cx.notify();
    }

    /// 复制当前 Tab：把已填内容原样开一份新的，插在源 Tab 右侧。
    ///
    /// 走 `draft()` 快照而不是 clone —— `RequestTab` 持有 `InputState` / `KvTable`
    /// 等实体，clone 只会让两个 Tab 共享同一份状态、跟着一起改。
    ///
    /// 副本永远是「未保存 + 有改动」：不继承 `saved_id`，否则两个 Tab 指向同一条
    /// 已保存请求，谁先按保存谁覆盖对方。
    ///
    /// 快照口径与「保存」一致：`draft()` 只取当前 Body 模式对应的内容，
    /// 停在 none 时 raw 编辑器里的草稿文字不会被带过去。
    pub fn duplicate_active(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.duplicate_tab(self.active, window, cx);
    }

    /// An unsaved copy of `source`'s request (draft, body format, inherited folder and
    /// environment), not yet placed in any pane.
    fn duplicate_entity(
        &mut self,
        source: &Entity<RequestTab>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<RequestTab> {
        let (draft, raw_format, folder, environment) = {
            let t = source.read(cx);
            (t.draft(cx), t.raw_format, t.saved_folder, t.environment)
        };
        Self::make_tab_with_draft(
            self.split,
            &draft,
            |t, _, cx| {
                // load_draft 只在 body 是 raw 时才设格式；停在别的模式时同步一下，
                // 用户切回 raw 才会看到和源 Tab 一样的格式
                t.raw_format = raw_format;
                t.saved_id = None;
                // 副本依旧按源请求所在文件夹继承配置（相对 URL、继承鉴权才发得出去）
                t.saved_folder = folder;
                // The copy keeps the source's environment, so the same request can be compared
                // against another environment right next to it.
                t.environment = environment;
                t.auth
                    .update(cx, |auth, _| auth.set_environment(environment));
                // load_draft 走的是不发事件的程序化写入，不会置脏，这里手动标记
                t.dirty = true;
            },
            window,
            cx,
        )
    }

    /// 复制指定 Tab；`duplicate_active` 与标签右键菜单都走这里。
    pub fn duplicate_tab(&mut self, source_ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(source) = self.tabs.get(source_ix).cloned() else {
            return;
        };
        let Some((pane, ix)) = self.pane_of_tab(&source, cx) else {
            return;
        };
        let tab = self.duplicate_entity(&source, window, cx);
        // 副本插在源 Tab 右边才符合「复制」的直觉
        self.place_tab(
            tab,
            TabPlacement::InPane {
                node: pane.node,
                ix: ix + 1,
            },
            window,
            cx,
        );
        self.reveal_active_tab(cx);
        cx.notify();
    }

    /// Copies a tab into a new pane beside its own: compare the same request side by side
    /// (for example against another environment).
    pub fn duplicate_tab_to_split(
        &mut self,
        id: TabId,
        placement: Placement,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(source) = self.tab_by_id(id, cx) else {
            return;
        };
        let Some((pane, _)) = self.pane_of_tab(&source, cx) else {
            return;
        };
        let tab = self.duplicate_entity(&source, window, cx);
        self.place_tab(
            tab,
            TabPlacement::Beside {
                node: pane.node,
                placement,
            },
            window,
            cx,
        );
        self.reveal_active_tab(cx);
        cx.notify();
    }

    /// Whether [`Self::split_tab`] has anything to do for `id` (its pane holds other tabs).
    pub(crate) fn can_split_tab(&self, id: TabId, cx: &App) -> bool {
        self.tab_by_id(id, cx)
            .and_then(|tab| self.pane_of_tab(&tab, cx))
            .is_some_and(|(pane, _)| pane.panels.len() > 1)
    }

    /// Moves a tab into a new pane beside the one it is in. Does nothing for the only tab of
    /// its pane (there would be nothing left to split from).
    pub fn split_tab(
        &mut self,
        id: TabId,
        placement: Placement,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.tab_by_id(id, cx) else {
            return;
        };
        let Some((pane, _)) = self.pane_of_tab(&tab, cx) else {
            return;
        };
        if pane.panels.len() < 2 {
            return;
        }
        let pid = PanelId::from(tab.entity_id());
        self.dock_area.update(cx, |area, cx| {
            area.move_panel(
                pid,
                InsertTarget::Split {
                    node: pane.node,
                    placement,
                    size: None,
                },
                window,
                cx,
            );
        });
        if let Some(node) = self
            .dock_area
            .read(cx)
            .layout(DockPlacement::Center)
            .and_then(|tree| tree.find_panel_node(pid))
        {
            self.focused_node = node;
        }
        self.sync_from_dock(window, cx);
        self.reveal_active_tab(cx);
    }

    pub(crate) fn tab_by_id(&self, id: TabId, cx: &App) -> Option<Entity<RequestTab>> {
        self.tabs.iter().find(|t| t.read(cx).id == id).cloned()
    }

    /// Open a new Network Diagnostics tab next to the active tab, pre-filled with its URL and
    /// folder inheritance so the user can immediately click Start to diagnose connectivity.
    pub fn open_diagnostics_for_active(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_diagnostics_for_tab(self.active, window, cx);
    }

    pub fn open_diagnostics_for_tab(
        &mut self,
        source_ix: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(source) = self.tabs.get(source_ix).cloned() else {
            return;
        };
        let Some((pane, ix)) = self.pane_of_tab(&source, cx) else {
            return;
        };
        let (url, folder, environment) = {
            let t = source.read(cx);
            (t.draft(cx).url, t.saved_folder, t.environment)
        };

        let draft = getcat_core::model::RequestDraft {
            url,
            kind: getcat_core::model::RequestKind::Diagnostics,
            ..Default::default()
        };

        let tab = Self::make_tab_with_draft(
            self.split,
            &draft,
            |t, window, cx| {
                t.saved_id = None;
                t.saved_folder = folder;
                t.environment = environment;
                t.auth
                    .update(cx, |auth, _| auth.set_environment(environment));
                t.dirty = true;
                t.focus_url(window, cx);
            },
            window,
            cx,
        );
        // Position the new diagnostics tab immediately to the right of the source tab.
        self.place_tab(
            tab,
            TabPlacement::InPane {
                node: pane.node,
                ix: ix + 1,
            },
            window,
            cx,
        );
        self.reveal_active_tab(cx);
        cx.notify();
    }

    pub fn is_tab_pinned(&self, id: TabId) -> bool {
        self.pinned_tabs.contains(&id)
    }

    pub fn pin_tab(&mut self, id: TabId, cx: &mut Context<Self>) {
        if self.tab_index(id, cx).is_none() {
            return;
        }
        if self.pinned_tabs.insert(id) {
            self.persist_workspace(cx);
            cx.notify();
        }
    }

    pub fn unpin_tab(&mut self, id: TabId, cx: &mut Context<Self>) {
        if self.pinned_tabs.remove(&id) {
            self.persist_workspace(cx);
            cx.notify();
        }
    }

    pub fn toggle_pin_tab(&mut self, id: TabId, cx: &mut Context<Self>) {
        if self.is_tab_pinned(id) {
            self.unpin_tab(id, cx);
        } else {
            self.pin_tab(id, cx);
        }
    }

    /// Closes the active tab (⌘W / Ctrl+W), skipping pinned tabs until they are unpinned.
    pub fn close_active_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let ix = self.active;
        let Some(tab) = self.tabs.get(ix) else {
            return;
        };
        let id = tab.read(cx).id;
        if self.is_tab_pinned(id) {
            return;
        }
        self.close_tab(ix, window, cx);
    }

    pub fn close_tab(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get(ix).cloned() else {
            return;
        };
        // Only closing the selected tab may move the strip: closing a tab on another page
        // must not yank the viewport back to the active tab while the user is cleaning up.
        let closed_primary_active = self
            .primary_tabs(cx)
            .get(self.primary_selected_ix(cx))
            .is_some_and(|t| *t == tab);
        // 关闭 Tab = 删草稿文件（spec §9.3）：`sync_from_dock` 发现它已不在面板里时删除；
        // 关最后一个时先删再新建
        self.dock_area
            .update(cx, |area, cx| area.remove_panel(tab, window, cx));
        self.sync_from_dock(window, cx);
        if closed_primary_active {
            self.reveal_active_tab(cx);
        }
    }

    /// Scrolls / pages the strip back to the active tab (clicking the page indicator).
    pub fn reveal_active_tab_now(&mut self, cx: &mut Context<Self>) {
        self.reveal_active_tab(cx);
        cx.notify();
    }

    /// 关闭除 `keep` 之外的所有 Tab。
    ///
    /// 每个都要删草稿文件，语义与 [`Self::close_tab`] 一致。
    pub fn close_other_tabs(&mut self, keep: usize, window: &mut Window, cx: &mut Context<Self>) {
        if keep >= self.tabs.len() || self.tabs.len() == 1 {
            return;
        }
        let keeper = self.tabs[keep].clone();
        if let Some((pane, _)) = self.pane_of_tab(&keeper, cx) {
            self.focused_node = pane.node;
        }
        let others: Vec<Entity<RequestTab>> = self
            .tabs
            .iter()
            .filter(|t| **t != keeper && !self.pinned_tabs.contains(&t.read(cx).id))
            .cloned()
            .collect();
        self.dock_area.update(cx, |area, cx| {
            for tab in others {
                area.remove_panel(tab, window, cx);
            }
        });
        self.sync_from_dock(window, cx);
        self.reveal_active_tab(cx);
    }

    /// 关闭所有 Tab。工作区不留空窗——照 [`Self::close_tab`] 关最后一个时的做法补一个新的。
    pub fn close_all_tabs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.pinned_tabs.clear();
        for tab in std::mem::take(&mut self.tabs) {
            if let Some(store) = store(cx) {
                store.delete_draft(tab.read(cx).id);
            }
        }
        let tab = Self::make_blank_tab(self.split, window, cx);
        self.tabs.push(tab.clone());
        let layout = DockLayout::tabs().panel_view(panel_handle(tab.clone()), cx);
        self.dock_area
            .update(cx, |area, cx| area.set_center(layout, window, cx));
        if let Some(node) = self
            .dock_area
            .read(cx)
            .layout(DockPlacement::Center)
            .and_then(|tree| dock_sync::left_top_pane(tree.root()))
        {
            self.primary_node = node;
            self.focused_node = node;
        }
        tab.update(cx, |t, cx| t.focus_url(window, cx));
        self.sync_from_dock(window, cx);
        self.schedule_heap_trim(cx);
        self.reveal_active_tab(cx);
    }

    /// Schedules a debounced background allocator purge after closing tabs so freed Rust and
    /// tree-sitter C-heap pages are returned to the OS without blocking the UI thread.
    fn schedule_heap_trim(&mut self, cx: &mut Context<Self>) {
        if cfg!(test) || !crate::mem::HAS_HEAP_TRIM {
            return;
        }
        self.heap_trim_task = Some(cx.spawn(async move |_, cx| {
            cx.background_executor().timer(HEAP_TRIM_DEBOUNCE).await;
            cx.background_spawn(async { crate::mem::trim_heap() }).await;
        }));
    }

    /// Makes tab `ix` the active one: shows it in its pane, focuses that pane and, when another
    /// pane is zoomed, leaves the zoom so the tab is actually visible.
    pub fn activate(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let was_overview = self.main_view != MainViewMode::Requests;
        self.main_view = MainViewMode::Requests;
        let Some(tab) = self.tabs.get(ix).cloned() else {
            if was_overview {
                cx.notify();
            }
            return;
        };
        let Some((pane, _)) = self.pane_of_tab(&tab, cx) else {
            if was_overview {
                cx.notify();
            }
            return;
        };
        if ix == self.active && pane.node == self.focused_node {
            if was_overview {
                cx.notify();
            }
            return;
        }
        let pid = PanelId::from(tab.entity_id());
        self.dock_area.update(cx, |area, cx| {
            if area
                .zoomed_group()
                .is_some_and(|zoomed| zoomed != pane.node)
            {
                area.set_zoomed_out(window, cx);
            }
            area.select_panel(pid, window, cx);
        });
        self.focused_node = pane.node;
        self.sync_from_dock(window, cx);
        self.reveal_active_tab(cx);
    }

    /// Gives pane `node` the keyboard / action focus (clicking inside it does this).
    pub(crate) fn focus_pane(&mut self, node: NodeId, window: &mut Window, cx: &mut Context<Self>) {
        if self.focused_node == node {
            return;
        }
        self.focused_node = node;
        self.sync_from_dock(window, cx);
        if self.open_tool == Some(ToolSection::CodeGen) {
            self.refresh_code_sheet(window, cx);
        }
    }

    pub(crate) fn tab_index(&self, id: TabId, cx: &App) -> Option<usize> {
        self.tabs.iter().position(|tab| tab.read(cx).id == id)
    }

    /// 拖动只搬实体，当前请求、编辑器和响应仍然属于原来的标签。
    ///
    /// Both tabs belong to the primary strip; the dragged tab takes the target's position.
    pub(crate) fn move_tab(
        &mut self,
        source: TabId,
        target: TabId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (Some(source_tab), Some(target_tab)) =
            (self.tab_by_id(source, cx), self.tab_by_id(target, cx))
        else {
            return;
        };
        let Some((pane, _)) = self.pane_of_tab(&source_tab, cx) else {
            return;
        };
        let Some(to) = pane
            .panels
            .iter()
            .position(|p| *p == PanelId::from(target_tab.entity_id()))
        else {
            return;
        };
        let active = self.active_tab();
        let source_pid = PanelId::from(source_tab.entity_id());
        let active_pid = PanelId::from(active.entity_id());
        self.dock_area.update(cx, |area, cx| {
            area.move_panel(
                source_pid,
                InsertTarget::Tabs {
                    node: pane.node,
                    ix: Some(to),
                    activate: false,
                },
                window,
                cx,
            );
            // Moving another tab around must not change which tab is selected.
            area.select_panel(active_pid, window, cx);
        });
        // 不 reveal_active_tab：拖其他标签时不能把视口拉回当前请求。
        self.sync_from_dock(window, cx);
    }

    /// A tab dragged out of another pane (or reordered) lands in the primary strip.
    pub(crate) fn drop_panel_on_primary(
        &mut self,
        panel: PanelId,
        ix: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let node = self.primary_node;
        self.dock_area.update(cx, |area, cx| {
            area.move_panel(
                panel,
                InsertTarget::Tabs {
                    node,
                    ix,
                    activate: true,
                },
                window,
                cx,
            );
        });
        self.focused_node = node;
        self.sync_from_dock(window, cx);
        self.reveal_active_tab(cx);
    }

    /// 让激活的标签露出来。标签多到装不下时，不这么做就会出现「新建了标签却看不见」。
    ///
    /// 单行滚动、多行翻页——两种模式各有各的「露出来」。The primary strip only shows the
    /// primary pane's tabs, so it is that pane's selected tab that gets revealed.
    fn reveal_active_tab(&mut self, cx: &App) {
        let ix = self.primary_selected_ix(cx);
        if self.tab_rows > 1 {
            let per_page = tabs_per_page(self.strip_width.get(), self.tab_rows);
            self.tab_page = ix / per_page.max(1);
        } else {
            self.tab_scroll.scroll_to_item(ix);
        }
    }

    /// 等首帧画完再 reveal 一次。恢复现场（[`Self::restore`]）专用。
    ///
    /// [`Self::reveal_active_tab`] 的两条路都要读布局结果，而 `restore` 跑在首帧之前：
    ///
    /// - 多行靠 `strip_width`，它由标签栏的 `on_prepaint` 回填，此刻还是 0，
    ///   `tabs_per_page` 退化成行数本身，页码算歪；
    /// - 单行靠 `ScrollHandle::scroll_to_item`，它只记一个待办项，真正滚动的
    ///   `scroll_to_active_item` 跑在 div 的 prepaint 里（zed e0931d5
    ///   `crates/gpui/src/elements/div.rs:1908`），而它**早于**同一次 prepaint 里给滚动句柄
    ///   写 `overflow` / `bounds` 的那两行（2337 / 2367）。首帧时 `overflow` 还是默认的
    ///   `Visible`，滚动分支整段跳过；可 `child_bounds` 已经在这次 prepaint 里填好了，
    ///   待办项于是被当成「已处理」清掉——请求就这么蒸发，且不会自动重试。
    ///
    /// 所以要嵌两层 `on_next_frame`：帧回调跑在 `window.draw` **之前**
    /// （zed e0931d5 `crates/gpui/src/window.rs:1592`），而 `restore` 本身发生在首帧之前，
    /// 第一层回调触发时依旧什么都没画。同样的理由见
    /// [`RequestTab::find_in_response`](crate::state::request_tab::RequestTab::find_in_response)。
    fn reveal_active_tab_after_first_frame(window: &mut Window, cx: &mut Context<Self>) {
        fn reveal(ws: &WeakEntity<Workspace>, cx: &mut App) {
            let Some(ws) = ws.upgrade() else { return };
            ws.update(cx, |ws, cx| {
                ws.reveal_active_tab(cx);
                cx.notify();
            });
        }

        let ws = cx.entity().downgrade();
        window.on_next_frame(move |window, _| {
            let settled = ws.clone();
            // 第二帧：布局已经量到，滚 / 翻过去
            window.on_next_frame(move |window, cx| {
                reveal(&ws, cx);
                // 第三帧再校一次。单行刚溢出时滚动箭头是下一帧才出现的（`show_arrows` 要等
                // `max_offset` 有值），标签区会因此窄掉箭头那一截，而 gpui 算滚动偏移用的是
                // **上一帧**写进滚动句柄的 `bounds`——第一次算出来的偏移正好短这么点，
                // 激活标签的右边缘会被压在箭头底下。`reveal_active_tab` 是幂等的
                // （已经完整可见就什么都不动），补这一次只补差额，不会来回跳。
                window.on_next_frame(move |_, cx| reveal(&settled, cx));
            });
        });
    }

    /// 左右按钮：单行时横向滚一步，多行时翻一页。`dir` 为 -1 往左 / 上一页，+1 反之。
    pub fn step_tabs(&mut self, dir: i32, cx: &mut Context<Self>) {
        if self.tab_rows > 1 {
            let per_page = tabs_per_page(self.strip_width.get(), self.tab_rows);
            let pages = page_count(self.primary_tabs(cx).len(), per_page);
            let next = self.tab_page as i32 + dir;
            self.tab_page = next.clamp(0, pages as i32 - 1) as usize;
        } else {
            // gpui 的约定是向右滚时 `offset.x` 变负
            let max = self.tab_scroll.max_offset().x;
            let x =
                (self.tab_scroll.offset().x - px(TAB_SCROLL_STEP) * dir as f32).clamp(-max, px(0.));
            self.tab_scroll.set_offset(point(x, px(0.)));
        }
        cx.notify();
    }

    /// 单行 ⇄ 多行。切过去时把当前标签所在那页翻出来，免得切完发现选中的标签不见了。
    pub fn toggle_tab_rows(&mut self, cx: &mut Context<Self>) {
        self.tab_rows = next_tab_rows(self.tab_rows);
        self.reveal_active_tab(cx);
        self.persist_workspace(cx);
        cx.notify();
    }

    pub fn tab_rows(&self) -> u8 {
        self.tab_rows
    }

    pub fn tab_page(&self) -> usize {
        self.tab_page
    }

    #[cfg(test)]
    pub fn active_index(&self) -> usize {
        self.active
    }

    pub(crate) fn tab_scroll(&self) -> &ScrollHandle {
        &self.tab_scroll
    }

    /// 标签区上一帧量到的可用宽度。
    pub fn strip_width(&self) -> f32 {
        self.strip_width.get()
    }

    /// 供标签栏在 prepaint 里回填可用宽度的句柄。
    pub(crate) fn strip_width_cell(&self) -> Rc<Cell<f32>> {
        self.strip_width.clone()
    }

    /// 渲染标签栏需要的每个 Tab 的信息。
    ///
    /// Only the primary pane's tabs: the strip at the top shows them, every other pane draws its
    /// own compact strip.
    #[cfg(test)]
    pub(crate) fn tabs_meta(&self, cx: &App) -> Vec<(TabId, RequestBadge, SharedString, bool)> {
        self.primary_tabs(cx)
            .iter()
            .map(|t| {
                let t = t.read(cx);
                (t.id, t.badge(cx), t.title(cx), t.dirty)
            })
            .collect()
    }

    /// Single-pass snapshot for the primary tab strip: `(tabs, selected_ix, is_split)`, where each
    /// tab carries its `PanelId` and URL/tooltip metadata to avoid per-tab lookups during render.
    pub(crate) fn primary_strip_snapshot(
        &self,
        cx: &App,
    ) -> (Vec<PrimaryTabSnapshot>, usize, bool) {
        let panes = self.center_panes(cx);
        let is_split = panes.len() > 1;
        let Some(pane) = panes.into_iter().find(|p| p.node == self.primary_node) else {
            return (Vec::new(), 0, is_split);
        };
        let selected_ix = pane.active_ix.min(pane.panels.len().saturating_sub(1));
        let by_panel: HashMap<PanelId, &Entity<RequestTab>> = self
            .tabs
            .iter()
            .map(|t| (PanelId::from(t.entity_id()), t))
            .collect();
        let tabs = pane
            .panels
            .iter()
            .filter_map(|pid| {
                let tab = by_panel.get(pid)?;
                let t = tab.read(cx);
                Some(PrimaryTabSnapshot {
                    id: t.id,
                    panel_id: *pid,
                    badge: t.badge(cx),
                    title: t.title(cx),
                    title_is_url: t.is_url_derived_title(cx),
                    tooltip: t.tab_tooltip(cx),
                    dirty: t.dirty,
                    pinned: self.pinned_tabs.contains(&t.id),
                    from_history: t.history_origin.is_some(),
                })
            })
            .collect();
        (tabs, selected_ix, is_split)
    }

    /// 退出 / 关窗前：每个 Tab 立即投递草稿快照（跳过去抖）。
    pub fn flush_drafts(&self, cx: &mut Context<Self>) {
        for tab in &self.tabs {
            tab.update(cx, |t, cx| t.save_draft_now(cx));
        }
    }

    /// 当前布局的快照（spec §9.1 工作区状态）。
    pub(crate) fn workspace_state(&self, cx: &App) -> WorkspaceState {
        let dock_layout = self.export_dock_layout(cx);
        WorkspaceState {
            tab_order: self.tabs.iter().map(|t| t.read(cx).id).collect(),
            active: self.tabs.get(self.active).map(|t| t.read(cx).id),
            sidebar_width: self.sidebar_width,
            sidebar_collapsed: self.sidebar_collapsed,
            theme: self.theme,
            split: self.split,
            tab_rows: self.tab_rows,
            expanded_folders: {
                let mut ids: Vec<Ulid> = self.expanded_folders.iter().copied().collect();
                ids.sort();
                ids
            },
            dock_layout,
            active_environment: variables::variables(cx).active_environment,
            pinned_tabs: self
                .tabs
                .iter()
                .map(|t| t.read(cx).id)
                .filter(|id| self.pinned_tabs.contains(id))
                .collect(),
        }
    }

    /// The pane layout in its persisted form; `None` while there is a single pane (the flat
    /// `tab_order` / `active` already describe it).
    fn export_dock_layout(&self, cx: &App) -> Option<SavedDockNode> {
        let state = self.dock_area.read(cx).dump(cx).center;
        let primary_tab = self.primary_tabs(cx).first().map(|t| t.read(cx).id);
        let valid: Vec<TabId> = self.tabs.iter().map(|t| t.read(cx).id).collect();
        dock_sync::saved_from_state(&state, primary_tab)
            .and_then(|node| node.reconcile(&valid))
            .filter(|node| node.pane_count() > 1)
    }

    /// 布局 / 顺序改动 → 写 workspace.json（写入线程合并 500 ms 内的多次改动）。
    pub(crate) fn persist_workspace(&self, cx: &App) -> bool {
        let state = self.workspace_state(cx);
        let mut last = self.last_persisted_workspace.borrow_mut();
        if last.as_ref() == Some(&state) {
            return false;
        }
        if let Some(store) = store(cx) {
            store.write_workspace(state.clone());
        }
        *last = Some(state);
        true
    }

    pub fn toggle_sidebar(&mut self, cx: &mut Context<Self>) {
        self.sidebar_collapsed = !self.sidebar_collapsed;
        if !self.sidebar_collapsed && !self.sidebar_uses_overlay() {
            self.reset_workspace_panels(cx);
        }
        self.sync_activity_ticker(cx);
        self.persist_workspace(cx);
        cx.notify();
    }

    pub fn toggle_sidebar_in(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.sidebar_collapsed {
            if self.sidebar_uses_overlay() {
                self.close_sidebar_overlay(window, cx);
            } else {
                self.toggle_sidebar(cx);
            }
        } else {
            self.sidebar_collapsed = false;
            if self.sidebar_uses_overlay() {
                self.capture_sidebar_overlay_focus(window, cx);
                self.sidebar_overlay_focus.focus(window, cx);
            } else {
                self.reset_workspace_panels(cx);
            }
            self.sync_activity_ticker(cx);
            self.persist_workspace(cx);
            cx.notify();
        }
    }

    pub fn set_theme(&mut self, pref: ThemePref, window: &mut Window, cx: &mut Context<Self>) {
        self.set_theme_with(pref, Some(window), cx);
    }

    /// 没有 Window 可用的调用点（设置对话框的字段回调只拿到 `&mut App`）。
    pub fn set_theme_global(&mut self, pref: ThemePref, cx: &mut Context<Self>) {
        self.set_theme_with(pref, None, cx);
    }

    fn set_theme_with(
        &mut self,
        pref: ThemePref,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        if self.theme == pref {
            return;
        }
        self.theme = pref;
        apply_theme(pref, window, cx);
        self.persist_workspace(cx);
        cx.notify();
    }

    /// 侧栏按钮：系统 → 浅色 → 深色 → 系统。
    pub fn cycle_theme(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.set_theme(self.theme.next(), window, cx);
    }

    /// 指定响应区的位置（右侧 / 下方）：作用于所有 Tab，并写入 workspace.json。
    /// Tab 栏那组按钮是两段式的，点当前那一段应当没有任何动静，所以这里直接
    /// 指定方向而不是翻转，并在方向没变时提前返回，避免多余的落盘与重绘。
    pub fn set_split(&mut self, split: SplitDirection, cx: &mut Context<Self>) {
        if self.split == split {
            return;
        }
        self.split = split;
        for tab in &self.tabs {
            tab.update(cx, |t, cx| {
                t.split = split;
                cx.notify();
            });
        }
        self.persist_workspace(cx);
        cx.notify();
    }

    pub fn split(&self) -> SplitDirection {
        self.split
    }

    /// 拖拽分隔条松手：记录侧栏宽度并写回，然后把 panel 交还给 `sidebar_width` 驱动。
    fn on_sidebar_resized(&mut self, state: &Entity<ResizableState>, cx: &mut Context<Self>) {
        let Some(width) = state.read(cx).sizes().first().copied().map(f32::from) else {
            return;
        };
        if self.sidebar_width != Some(width) {
            self.sidebar_width = Some(width);
            self.persist_workspace(cx);
        }
        // 拖拽把 panel 的 size 写成了 Some(...)，从此它盖过 `initial_size`。宽度已经记进
        // `sidebar_width` 了，这里立刻还原成 None，维持下面那条不变量。
        self.reset_workspace_panels(cx);
    }

    /// 把侧栏 panel 的尺寸交还给 [`Self::sidebar_width`]——它才是侧栏宽度的唯一权威，
    /// `ResizableState` 只负责拖拽交互本身。
    ///
    /// 这里直接 `clear()` 清空旧槽位，而不是逐个 `reset_panel`：
    /// 自 `gpui-base` 1.0 起，`sync_panel_visibility` 在隐藏面板重新显示时会立即调用
    /// `shrink_to_container`；若保留先前量出来的主工作区宽度（占满容器）和隐藏侧栏的占位
    /// `PANEL_MIN_SIZE`，两项之和超过容器宽，`shrink_to_container` 会在 `initial_size` 和
    /// `.fixed()` 生效前就把侧栏 `size` 覆写成缩窄后的 `PANEL_MIN_SIZE`（再被 `size_range`
    /// 夹到 `SIDEBAR_MIN_WIDTH`）。清空后下一帧重新按 `initial_size`（`sidebar_width`）
    /// 与 `.fixed()` 初始化即可保持精确宽度。
    fn reset_workspace_panels(&self, cx: &mut App) {
        if self.sidebar_state.read(cx).sizes().is_empty() {
            return;
        }
        self.sidebar_state.update(cx, |state, _| {
            state.clear();
        });
    }

    /// 侧栏列表读取用。
    pub(crate) fn saved(&self) -> &[SavedRequest] {
        &self.saved
    }

    /// 渲染闭包用：每帧只 clone 一个 Rc。
    pub(crate) fn saved_rc(&self) -> Rc<Vec<SavedRequest>> {
        self.saved.clone()
    }

    pub(crate) fn saved_scroll(&self) -> &UniformListScrollHandle {
        &self.saved_scroll
    }

    pub fn saved_query(&self, cx: &App) -> String {
        self.saved_search.read(cx).value().to_string()
    }

    pub fn clear_saved_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.saved_search
            .update(cx, |s, cx| s.set_value("", window, cx));
        self.rebuild_tree_rows(cx);
        self.saved_scroll
            .scroll_to_item(0, gpui_kit::ScrollStrategy::Top);
        cx.notify();
    }

    /// Recomputes the cached flattened tree rows from `Collections`, `saved`, `expanded_folders`,
    /// and the active `saved_search` query.
    fn rebuild_tree_rows(&mut self, cx: &App) {
        self.visible_tree_rows = Rc::new(folder_tree::filtered_visible_rows(
            collections::collections(cx),
            &self.saved,
            &self.expanded_folders,
            &self.saved_query(cx),
        ));
    }

    /// 侧栏「已保存」树当前的可见行。
    pub(crate) fn tree_rows_rc(&self) -> Rc<Vec<TreeRow>> {
        self.visible_tree_rows.clone()
    }

    #[cfg(test)]
    pub(crate) fn tree_rows(&self, _cx: &App) -> &[TreeRow] {
        &self.visible_tree_rows
    }

    #[cfg(test)]
    pub fn is_folder_expanded(&self, id: Ulid) -> bool {
        self.expanded_folders.contains(&id)
    }

    /// 展开 / 折叠一个文件夹（写入 workspace.json）。
    pub fn toggle_folder(&mut self, id: Ulid, cx: &mut Context<Self>) {
        if !self.expanded_folders.remove(&id) {
            self.expanded_folders.insert(id);
        }
        self.rebuild_tree_rows(cx);
        self.persist_workspace(cx);
        cx.notify();
    }

    /// 展开一个请求的全部祖先文件夹，让它在树里可见。
    pub fn reveal_saved(&mut self, id: Ulid, cx: &mut Context<Self>) {
        let Some(folder) = self
            .saved
            .iter()
            .find(|r| r.id == id)
            .and_then(|r| r.folder)
        else {
            return;
        };
        let chain = collections::chain(cx, Some(folder));
        let before = self.expanded_folders.len();
        self.expanded_folders.extend(chain);
        if self.expanded_folders.len() != before {
            self.rebuild_tree_rows(cx);
            self.persist_workspace(cx);
            cx.notify();
        }
    }

    /// 历史记录读取用（最新在前）。
    pub(crate) fn history(&self) -> &[Arc<HistoryEntry>] {
        &self.history
    }

    pub(crate) fn history_rc(&self) -> Rc<Vec<Arc<HistoryEntry>>> {
        self.history.clone()
    }

    pub(crate) fn history_scroll(&self) -> &UniformListScrollHandle {
        &self.history_scroll
    }

    pub(crate) fn templates_scroll(&self) -> &ScrollHandle {
        &self.templates_scroll
    }

    pub fn templates_query(&self, cx: &App) -> String {
        self.templates_search.read(cx).value().to_string()
    }

    pub fn templates_category(&self) -> Option<TemplateCategory> {
        self.templates_category
    }

    /// Selects a category chip filter in the Templates drawer; clicking the active chip clears it.
    pub fn set_templates_category(
        &mut self,
        category: Option<TemplateCategory>,
        cx: &mut Context<Self>,
    ) {
        let next = match (self.templates_category, category) {
            (Some(cur), Some(picked)) if cur == picked => None,
            (_, other) => other,
        };
        if self.templates_category != next {
            self.templates_category = next;
            self.templates_scroll.set_offset(point(px(0.), px(0.)));
            cx.notify();
        }
    }

    pub fn clear_templates_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.templates_category = None;
        self.templates_search
            .update(cx, |s, cx| s.set_value("", window, cx));
        self.templates_scroll.set_offset(point(px(0.), px(0.)));
        cx.notify();
    }

    pub fn is_template_category_collapsed(&self, category: TemplateCategory) -> bool {
        self.collapsed_template_categories.contains(&category)
    }

    pub fn toggle_template_category(&mut self, category: TemplateCategory, cx: &mut Context<Self>) {
        if !self.collapsed_template_categories.remove(&category) {
            self.collapsed_template_categories.insert(category);
        }
        cx.notify();
    }

    /// 侧栏实际显示的历史（经搜索框过滤，存下标避免每次按键深拷贝条目）。
    pub(crate) fn visible_history_indices(&self) -> Rc<Vec<usize>> {
        self.visible_history.clone()
    }

    #[cfg(test)]
    pub(crate) fn visible_history(&self) -> Vec<&HistoryEntry> {
        self.visible_history
            .iter()
            .map(|&ix| self.history[ix].as_ref())
            .collect()
    }

    /// 以代码方式设置搜索框内容（`set_value` 不发 Change 事件，所以这里直接重算）。
    #[cfg(test)]
    pub fn set_history_filter(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.history_search
            .update(cx, |s, cx| s.set_value(text.to_string(), window, cx));
        self.apply_history_filter(text, cx);
    }

    fn apply_history_filter(&mut self, text: &str, cx: &mut Context<Self>) {
        let query = HistoryQuery::parse(text);
        if query != self.history_query {
            self.history_query = query;
            self.refilter_history();
            cx.notify();
        }
    }

    fn refilter_history(&mut self) {
        self.visible_history = if self.history_query.is_empty() && self.history_filter.is_empty() {
            Rc::new((0..self.history.len()).collect())
        } else {
            let now = now_ms();
            Rc::new(
                self.history
                    .iter()
                    .enumerate()
                    .filter(|(_, h)| {
                        self.history_query.matches(h, now) && self.history_filter.matches(h)
                    })
                    .map(|(ix, _)| ix)
                    .collect(),
            )
        };
    }

    /// Prepends a completed request entry to history, evicting tail entries beyond the configured
    /// limit without deep-cloning existing `HistoryEntry` / `RequestDraft` records.
    pub fn record_history(&mut self, entry: HistoryEntry, cx: &mut Context<Self>) {
        let limit = history_limit(cx);
        let mut next = Vec::with_capacity((self.history.len() + 1).min(limit.max(1)));
        let evicted_start = if limit == 0 {
            0
        } else {
            next.push(Arc::new(entry));
            let keep_old = limit - 1;
            next.extend(self.history.iter().take(keep_old).cloned());
            keep_old.min(self.history.len())
        };
        if let Some(store) = store(cx) {
            for gone in &self.history[evicted_start..] {
                if gone.response.as_ref().is_some_and(|r| r.body_file) {
                    store.delete_history_body(gone.id);
                }
            }
            store.write_history_shared(next.clone());
        }
        self.history = Rc::new(next);
        self.refilter_history();
        cx.notify();
    }

    /// 设置变化后：超出上限就在停手 [`HISTORY_LIMIT_DEBOUNCE`] 后截断（到时重新读设置）；
    /// 没超出就取消已排上的截断。
    fn schedule_history_limit(&mut self, cx: &mut Context<Self>) {
        if self.history.len() <= history_limit(cx) {
            self.history_limit_task = None;
            return;
        }
        self.history_limit_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(HISTORY_LIMIT_DEBOUNCE).await;
            let _ = this.update(cx, |this, cx| {
                this.history_limit_task = None;
                this.enforce_history_limit(cx);
            });
        }));
    }

    /// 设置里的「保留条数」变小后截断。
    fn enforce_history_limit(&mut self, cx: &mut Context<Self>) {
        let limit = history_limit(cx);
        if self.history.len() > limit {
            let next: Vec<Arc<HistoryEntry>> = self.history.iter().take(limit).cloned().collect();
            self.replace_history(next, cx);
        }
    }

    /// 历史列表的唯一批量写入口：按上限截断、删掉不再被引用的正文文件、重算过滤、异步落盘。
    fn replace_history(&mut self, mut next: Vec<Arc<HistoryEntry>>, cx: &mut Context<Self>) {
        next.truncate(history_limit(cx));
        if let Some(store) = store(cx) {
            let kept: HashSet<Ulid> = next.iter().map(|h| h.id).collect();
            for gone in self.history.iter().filter(|h| !kept.contains(&h.id)) {
                if gone.response.as_ref().is_some_and(|r| r.body_file) {
                    store.delete_history_body(gone.id);
                }
            }
            store.write_history_shared(next.clone());
        }
        self.history = Rc::new(next);
        self.refilter_history();
        cx.notify();
    }

    /// 启动时在后台清掉没有历史条目引用的正文文件。
    fn prune_history_bodies(&self, cx: &mut Context<Self>) {
        let Some(store) = store(cx).cloned() else {
            return;
        };
        let keep: HashSet<Ulid> = self
            .history
            .iter()
            .filter(|h| h.response.as_ref().is_some_and(|r| r.body_file))
            .map(|h| h.id)
            .collect();
        let cutoff = u64::try_from(now_ms()).unwrap_or(0);
        cx.background_spawn(async move {
            store.prune_history_bodies(&keep, cutoff);
        })
        .detach();
    }

    /// 打开历史记录条目：开一个新 Tab 并载入当时的请求快照（不破坏已有 Tab）。
    pub fn open_history_entry(&mut self, id: Ulid, window: &mut Window, cx: &mut Context<Self>) {
        let Some(entry) = self.history.iter().find(|h| h.id == id).cloned() else {
            return;
        };
        let folder = entry
            .folder
            .filter(|id| collections::collections(cx).get(*id).is_some());
        let origin = HistoryOrigin {
            timestamp_ms: entry.timestamp,
            status: entry.status,
            status_label: entry.status_label.clone(),
        };
        self.open_tab_with_draft(
            &entry.draft,
            |t, _, _| {
                t.saved_id = None;
                t.saved_folder = folder;
                t.history_origin = Some(origin);
                t.dirty = true;
            },
            window,
            cx,
        );
        self.collapse_sidebar_if_overlay(window, cx);
    }

    /// 「保存到集合」的第一步：把历史条目开成新标签，返回这个标签（条目不存在时 None）。
    pub(crate) fn open_history_for_save(
        &mut self,
        id: Ulid,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Entity<RequestTab>> {
        if !self.history.iter().any(|h| h.id == id) {
            return None;
        }
        self.open_history_entry(id, window, cx);
        Some(self.active_tab())
    }

    /// 历史行右键「保存到集合…」：开新标签并直接弹保存对话框。
    pub fn save_history_entry(&mut self, id: Ulid, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(tab) = self.open_history_for_save(id, window, cx) {
            self.prompt_save_name(tab, window, cx);
        }
    }

    /// ⌘K：快照候选项并打开面板（已开着就关掉）。
    pub fn open_command_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.palette_open {
            self.close_palette(window, cx);
            return;
        }
        if window.has_active_dialog(cx) {
            return;
        }
        let candidates = self.palette_candidates(cx);
        let palette = self.ensure_palette(window, cx);
        palette.update(cx, |p, cx| p.reset(candidates, window, cx));
        self.palette_open = true;
        let ws = cx.entity().downgrade();
        let content = palette.clone();
        window.open_dialog(cx, move |dialog, _, _| {
            let ws = ws.clone();
            dialog
                .w(px(PALETTE_WIDTH))
                .close_button(false)
                .p_2()
                .on_close(move |_, _, cx| {
                    if let Some(ws) = ws.upgrade() {
                        ws.update(cx, |ws, _| ws.palette_open = false);
                    }
                })
                .child(content.clone())
        });
        palette.update(cx, |p, cx| p.focus(window, cx));
    }

    fn close_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if std::mem::take(&mut self.palette_open) {
            window.close_dialog(cx);
        }
    }

    /// 面板候选项：命令、已保存请求（副标题是文件夹路径）、文件夹、环境、历史（最新在前）。
    pub(crate) fn palette_candidates(&self, cx: &App) -> Vec<Candidate> {
        let mut out: Vec<Candidate> = PaletteCommand::ALL
            .iter()
            .map(|c| Candidate {
                item: PaletteItem::Command(*c),
                group: PaletteGroup::Commands,
                title: c.title(),
                subtitle: None,
                badge: None,
            })
            .collect();
        let folder_paths: std::collections::HashMap<Ulid, String> =
            folder_tree::folder_options(collections::collections(cx))
                .into_iter()
                .collect();
        out.extend(self.saved.iter().map(|r| {
            Candidate {
                item: PaletteItem::Saved(r.id),
                group: PaletteGroup::Saved,
                title: r.name.clone().into(),
                subtitle: r
                    .folder
                    .and_then(|f| folder_paths.get(&f).cloned())
                    .map(Into::into),
                badge: Some(r.draft.badge()),
            }
        }));
        out.extend(folder_paths.iter().map(|(id, path)| Candidate {
            item: PaletteItem::Folder(*id),
            group: PaletteGroup::Folders,
            title: path.clone().into(),
            subtitle: None,
            badge: None,
        }));
        let sets = variables::variables(cx);
        out.push(Candidate {
            item: PaletteItem::Environment(None),
            group: PaletteGroup::Environments,
            title: tr!("palette.no_environment"),
            subtitle: None,
            badge: None,
        });
        out.extend(sets.environments.iter().map(|e| Candidate {
            item: PaletteItem::Environment(Some(e.id)),
            group: PaletteGroup::Environments,
            title: tr!("palette.environment", name = e.name.clone()),
            subtitle: (sets.active_environment == Some(e.id)).then(|| tr!("palette.active")),
            badge: None,
        }));
        out.extend(self.history.iter().map(|h| {
            let target = h.display_target();
            let status_text: SharedString = h
                .status
                .map(|s| s.to_string().into())
                .or_else(|| h.status_label.clone().map(SharedString::from))
                .unwrap_or_else(|| tr!("sidebar.history.failed"));
            let subtitle: SharedString = match &h.detail {
                Some(d) => format!("{status_text} · {d}").into(),
                None => status_text,
            };
            Candidate {
                item: PaletteItem::History(h.id),
                group: PaletteGroup::History,
                title: if target.is_empty() {
                    tr!("palette.untitled")
                } else {
                    target.into()
                },
                subtitle: Some(subtitle),
                badge: Some(h.draft.badge()),
            }
        }));
        out.extend(templates::all().iter().map(|t| Candidate {
            item: PaletteItem::Template(t.id),
            group: PaletteGroup::Templates,
            title: t.display_name(),
            subtitle: Some(format!("{} · {}", t.category.label(), t.description()).into()),
            badge: Some(t.badge),
        }));
        out
    }

    /// 执行面板里选中的一项。
    pub fn run_palette_item(
        &mut self,
        item: PaletteItem,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match item {
            PaletteItem::Command(c) => match c {
                PaletteCommand::NewTab => self.new_tab(window, cx),
                PaletteCommand::Save => self.save_active(window, cx),
                PaletteCommand::Send => {
                    self.active_tab().update(cx, |tab, cx| tab.send(window, cx))
                }
                PaletteCommand::Settings => self.open_settings(window, cx),
                PaletteCommand::ToggleTheme => self.cycle_theme(window, cx),
                PaletteCommand::ToggleSidebar => self.toggle_sidebar(cx),
                PaletteCommand::ImportCurl => self.open_curl_sheet(window, cx),
                PaletteCommand::ImportCollection => self.open_import_sheet(window, cx),
                PaletteCommand::Variables => {
                    self.open_variables_sheet(SheetScope::Global, None, window, cx)
                }
                PaletteCommand::Cookies => self.open_cookies_sheet(window, cx),
                PaletteCommand::GlobalHeaders => self.open_global_headers(window, cx),
                PaletteCommand::CodeGen => self.open_code_sheet(window, cx),
                PaletteCommand::McpServer => self.open_mcp_server_drawer(window, cx),
                PaletteCommand::OpenHistory => self.open_history_panel(cx),
                PaletteCommand::ClearHistory => self.open_clear_history_dialog(window, cx),
            },
            PaletteItem::Saved(id) => self.open_saved(id, window, cx),
            PaletteItem::Folder(id) => self.reveal_folder(id, cx),
            PaletteItem::Environment(id) => self.select_environment(id, window, cx),
            PaletteItem::History(id) => self.open_history_entry(id, window, cx),
            PaletteItem::Template(id) => self.open_template(id, window, cx),
        }
    }

    /// 在侧栏「已保存」里展开到这个文件夹（含它自己）。
    fn reveal_folder(&mut self, id: Ulid, cx: &mut Context<Self>) {
        if collections::collections(cx).get(id).is_none() {
            return;
        }
        self.sidebar_section = SidebarSection::Saved;
        self.sidebar_collapsed = false;
        self.expanded_folders
            .extend(collections::chain(cx, Some(id)));
        self.rebuild_tree_rows(cx);
        self.persist_workspace(cx);
        cx.notify();
    }

    /// 历史行「与当前响应对比」：左边历史条目，右边当前标签的响应。
    pub fn compare_history_with_current(
        &mut self,
        id: Ulid,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.start_compare(CompareSource::History(id), CompareSource::Current, cx);
        self.open_compare_sheet(window, cx);
    }

    /// 历史行「标记以对比」。
    pub fn mark_history_for_compare(&mut self, id: Ulid, cx: &mut Context<Self>) {
        self.compare_mark = Some(id);
        cx.notify();
    }

    /// 历史行「与已标记对比」：较早的一条放左边。
    pub fn compare_history_with_marked(
        &mut self,
        id: Ulid,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(mark) = self.compare_mark else {
            return;
        };
        let time = |id: Ulid| {
            self.history
                .iter()
                .find(|h| h.id == id)
                .map(|h| h.timestamp)
        };
        let (left, right) = if time(mark) <= time(id) {
            (mark, id)
        } else {
            (id, mark)
        };
        self.start_compare(
            CompareSource::History(left),
            CompareSource::History(right),
            cx,
        );
        self.open_compare_sheet(window, cx);
    }

    /// Compares a saved [`ResponseExample`] (left) against the active tab's current response (right)
    /// using the shared [`CompareSheet`].
    pub fn compare_example_with_current(
        &mut self,
        example: ResponseExample,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let sheet = self.ensure_compare_sheet(cx);
        let right = match self.compare_side(CompareSource::Current, cx) {
            Ok(side) => side,
            Err(err) => {
                sheet.update(cx, |s, cx| s.fail(err, cx));
                self.open_compare_sheet(window, cx);
                return;
            }
        };
        let status_label = if example.status_text.is_empty() {
            example.status.to_string()
        } else {
            format!("{} {}", example.status, example.status_text)
        };
        let left_title = tr!(
            "docs_auth_ui.example_compare_title",
            name = example.name,
            status = status_label
        );
        let generation = sheet.update(cx, |s, cx| {
            s.begin((left_title, None), (right.0, right.1), cx)
        });
        let left_body = example.body;
        let right_text = match right.2 {
            SideText::Ready(text) => text,
            SideText::History(_) => String::new(),
        };
        let task = cx
            .background_spawn(async move { compare_sheet::compute(Ok(left_body), Ok(right_text)) });
        cx.spawn(async move |_, cx| {
            let result = task.await;
            sheet.update(cx, |s, cx| s.finish(generation, result, cx));
        })
        .detach();
        self.open_compare_sheet(window, cx);
    }

    /// Appends a [`ResponseExample`] to a saved request, persists via Store, and syncs open tabs.
    pub fn save_response_example(
        &mut self,
        saved_id: Ulid,
        example: ResponseExample,
        cx: &mut Context<Self>,
    ) {
        let Some(mut request) = self.saved.iter().find(|r| r.id == saved_id).cloned() else {
            return;
        };
        if !request.examples.iter().any(|e| e.id == example.id) {
            request.examples.push(example);
        }
        request.updated_at = now_ms();
        let examples = request.examples.clone();
        self.upsert_saved(request, cx);
        for tab in &self.tabs {
            if tab.read(cx).saved_id == Some(saved_id) {
                let synced = examples.clone();
                tab.update(cx, |t, cx| {
                    t.saved_examples = synced;
                    cx.notify();
                });
            }
        }
        cx.notify();
    }

    /// Removes a [`ResponseExample`] from a saved request, persists via Store, and syncs open tabs.
    pub fn delete_response_example(
        &mut self,
        saved_id: Ulid,
        example_id: Ulid,
        cx: &mut Context<Self>,
    ) {
        let Some(mut request) = self.saved.iter().find(|r| r.id == saved_id).cloned() else {
            return;
        };
        let before = request.examples.len();
        request.examples.retain(|e| e.id != example_id);
        if request.examples.len() == before {
            return;
        }
        request.updated_at = now_ms();
        let examples = request.examples.clone();
        self.upsert_saved(request, cx);
        for tab in &self.tabs {
            if tab.read(cx).saved_id == Some(saved_id) {
                let synced = examples.clone();
                tab.update(cx, |t, cx| {
                    t.saved_examples = synced;
                    cx.notify();
                });
            }
        }
        cx.notify();
    }

    /// 两侧取正文（历史正文在后台读）→ 后台 diff → 结果交给抽屉。不碰窗口，测试直接调。
    pub(crate) fn start_compare(
        &mut self,
        left: CompareSource,
        right: CompareSource,
        cx: &mut Context<Self>,
    ) {
        let sides = [self.compare_side(left, cx), self.compare_side(right, cx)];
        let sheet = self.ensure_compare_sheet(cx);
        let [l, r] = sides;
        let (l, r) = match (l, r) {
            (Ok(l), Ok(r)) => (l, r),
            (Err(e), _) | (_, Err(e)) => {
                sheet.update(cx, |s, cx| s.fail(e, cx));
                return;
            }
        };
        let generation = sheet.update(cx, |s, cx| s.begin((l.0, l.1), (r.0, r.1), cx));
        let store = store(cx).cloned();
        let task = cx.background_spawn(async move {
            let read = |side: SideText| match side {
                SideText::Ready(text) => Ok(text),
                SideText::History(id) => store
                    .as_ref()
                    .ok_or_else(|| tr!("compare.no_body"))
                    .and_then(|s| s.read_history_body(id).map_err(|_| tr!("compare.no_body")))
                    .map(|bytes| String::from_utf8_lossy(&bytes).into_owned()),
            };
            compare_sheet::compute(read(l.2), read(r.2))
        });
        cx.spawn(async move |_, cx| {
            let result = task.await;
            sheet.update(cx, |s, cx| s.finish(generation, result, cx));
        })
        .detach();
    }

    fn compare_side(
        &self,
        source: CompareSource,
        cx: &App,
    ) -> Result<(SharedString, Option<SharedString>, SideText), SharedString> {
        match source {
            CompareSource::History(id) => {
                let entry = self
                    .history
                    .iter()
                    .find(|h| h.id == id)
                    .ok_or_else(|| tr!("compare.no_body"))?;
                if !entry.response.as_ref().is_some_and(|r| r.body_file) {
                    return Err(tr!("compare.no_body"));
                }
                let status = entry
                    .status
                    .map(|s| s.to_string())
                    .or_else(|| entry.status_label.clone())
                    .unwrap_or_default();
                let title = tr!(
                    "compare.history_title",
                    method = entry.draft.badge().label(),
                    url = entry.display_target(),
                    status = status
                );
                let note = entry
                    .response
                    .as_ref()
                    .is_some_and(|r| r.truncated)
                    .then(|| tr!("compare.truncated_note"));
                Ok((title, note, SideText::History(id)))
            }
            CompareSource::Current => {
                let tab = self.active_tab().read(cx);
                let ResponseState::Done { body, view, .. } = &tab.response else {
                    return Err(tr!("compare.no_current"));
                };
                if !view.kind.is_text() {
                    return Err(tr!("compare.no_current"));
                }
                let Some(bytes) = body.memory() else {
                    return Err(tr!(
                        "compare.too_large",
                        limit = crate::ui::format_bytes(getcat_core::diff::MAX_DIFF_BYTES as u64)
                    ));
                };
                let draft = tab.draft(cx);
                let title = tr!(
                    "compare.current_title",
                    method = draft.method.as_str(),
                    url = draft.url,
                    status = view.meta.status.to_string()
                );
                Ok((
                    title,
                    None,
                    SideText::Ready(String::from_utf8_lossy(bytes).into_owned()),
                ))
            }
        }
    }

    pub(crate) fn open_compare_sheet(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.ensure_compare_sheet(cx);
        self.show_tool_drawer(ToolSection::Compare, window, cx);
    }

    /// 删除单条历史记录。
    pub fn delete_history_entry(&mut self, id: Ulid, cx: &mut Context<Self>) {
        let before = self.history.len();
        let next: Vec<Arc<HistoryEntry>> = self
            .history
            .iter()
            .filter(|h| h.id != id)
            .cloned()
            .collect();
        if next.len() == before {
            return;
        }
        self.replace_history(next, cx);
    }

    // ---- History panel: running items, view mode and structured filters ----

    pub(crate) fn history_view(&self) -> HistoryViewMode {
        self.history_view
    }

    pub(crate) fn history_filter(&self) -> &HistoryFilter {
        &self.history_filter
    }

    pub(crate) fn history_filters_open(&self) -> bool {
        self.history_filters_open
    }

    pub(crate) fn running_scroll(&self) -> &ScrollHandle {
        &self.running_scroll
    }

    pub fn set_history_view(&mut self, view: HistoryViewMode, cx: &mut Context<Self>) {
        if self.history_view != view {
            self.history_view = view;
            cx.notify();
        }
    }

    pub fn toggle_history_filters(&mut self, cx: &mut Context<Self>) {
        self.history_filters_open = !self.history_filters_open;
        cx.notify();
    }

    fn update_history_filter(
        &mut self,
        change: impl FnOnce(&mut HistoryFilter),
        cx: &mut Context<Self>,
    ) {
        let before = self.history_filter.clone();
        change(&mut self.history_filter);
        if self.history_filter != before {
            self.refilter_history();
            cx.notify();
        }
    }

    pub fn set_history_protocol_filter(
        &mut self,
        protocol: Option<HistoryProtocol>,
        cx: &mut Context<Self>,
    ) {
        self.update_history_filter(|f| f.protocol = protocol, cx);
    }

    pub fn set_history_env_filter(&mut self, env: HistoryEnvFilter, cx: &mut Context<Self>) {
        self.update_history_filter(|f| f.env = env, cx);
    }

    pub fn set_history_source_filter(
        &mut self,
        source: Option<HistorySource>,
        cx: &mut Context<Self>,
    ) {
        self.update_history_filter(|f| f.source = source, cx);
    }

    pub fn set_history_status_filter(
        &mut self,
        status: Option<HistoryStatusGroup>,
        cx: &mut Context<Self>,
    ) {
        self.update_history_filter(|f| f.status = status, cx);
    }

    pub fn reset_history_filters(&mut self, cx: &mut Context<Self>) {
        self.update_history_filter(|f| *f = HistoryFilter::default(), cx);
    }

    pub fn clear_history_filters_and_search(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.history_search
            .update(cx, |s, cx| s.set_value("", window, cx));
        self.history_query = HistoryQuery::default();
        self.history_filter = HistoryFilter::default();
        self.refilter_history();
        self.history_scroll
            .scroll_to_item(0, gpui_kit::ScrollStrategy::Top);
        cx.notify();
    }

    /// Environment names offered by the filter bar: those seen in the history plus the current
    /// environments, sorted and de-duplicated.
    pub(crate) fn history_env_options(&self, cx: &App) -> Vec<String> {
        let mut names: Vec<String> = self
            .history
            .iter()
            .filter_map(|h| h.env_name.clone())
            .chain(
                variables::variables(cx)
                    .environments
                    .iter()
                    .map(|e| e.name.clone()),
            )
            .collect();
        names.sort_by_key(|n| n.to_lowercase());
        names.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
        names
    }

    /// Everything that is running right now: the collection run (one aggregate row) first, then
    /// every tab with a request in flight, an open WebSocket / MCP session or a diagnostics run.
    pub(crate) fn running_activities(&self, cx: &App) -> Vec<RunningActivity> {
        let mut out = Vec::new();
        if let Some(runner_sheet) = &self.runner_sheet {
            let runner = runner_sheet.read(cx).state.read(cx);
            if let RunPhase::Running { done, total } = runner.phase {
                out.push(RunningActivity::Runner {
                    folder_label: runner
                        .folder
                        .map(|id| collections::collections(cx).path_label(id))
                        .unwrap_or_default()
                        .into(),
                    done,
                    total,
                    iteration: runner.current_iteration,
                    iterations: runner.iteration_count(),
                    passed: runner.passed_count(),
                    failed: runner.failed_count(),
                    current_item: runner.current_item.clone().map(SharedString::from),
                    started: runner.started_at(),
                });
            }
        }
        for tab in &self.tabs {
            let t = tab.read(cx);
            let running = match t.kind {
                getcat_core::model::RequestKind::Http => match &t.response {
                    ResponseState::InFlight {
                        started,
                        received,
                        live,
                        ..
                    } => {
                        let mut detail = crate::ui::format_bytes(*received);
                        if let Some(live) = live {
                            detail = tr!("sidebar.history.sse_events", count = live.event_count)
                                .to_string();
                        }
                        Some((Some(*started), SharedString::from(detail), live.is_some()))
                    }
                    _ => None,
                },
                getcat_core::model::RequestKind::WebSocket if t.ws.is_active() => {
                    let detail = match &t.ws.phase {
                        WsPhase::Connecting => tr!("sidebar.history.status_connecting"),
                        WsPhase::Closing => tr!("sidebar.history.status_closing"),
                        _ => {
                            let stats = t.ws.stats();
                            SharedString::from(format!(
                                "\u{2191}{} \u{2193}{}",
                                stats.sent, stats.received
                            ))
                        }
                    };
                    Some((t.ws.started_at, detail, false))
                }
                getcat_core::model::RequestKind::Mcp => t.mcp.as_ref().and_then(|mcp| {
                    let mcp = mcp.read(cx);
                    mcp.is_active().then(|| {
                        let detail = if matches!(mcp.call, CallState::Running) {
                            tr!("sidebar.history.status_calling")
                        } else if matches!(mcp.phase, McpPhase::Connecting) {
                            tr!("sidebar.history.status_connecting")
                        } else {
                            tr!("sidebar.history.status_connected")
                        };
                        (mcp.connected_at, detail, false)
                    })
                }),
                getcat_core::model::RequestKind::Diagnostics => match t.diag.phase {
                    DiagPhase::Running { started } => Some((
                        Some(started),
                        tr!("sidebar.history.status_diagnosing"),
                        false,
                    )),
                    _ => None,
                },
                getcat_core::model::RequestKind::StunTurn => match t.stun_turn_state.phase {
                    crate::state::stun_turn::StunTurnPhase::Running { started } => Some((
                        Some(started),
                        tr!("sidebar.history.status_diagnosing"),
                        false,
                    )),
                    _ => None,
                },
                getcat_core::model::RequestKind::WebRtc => {
                    if t.webrtc_state.phase.is_active() {
                        let detail = if matches!(
                            t.webrtc_state.phase,
                            crate::state::webrtc::WebRtcPhase::Connected
                        ) {
                            tr!("sidebar.history.status_connected")
                        } else {
                            tr!("sidebar.history.status_connecting")
                        };
                        Some((t.webrtc_state.started_at, detail, false))
                    } else {
                        None
                    }
                }
                _ => None,
            };
            if let Some((started, detail, is_sse)) = running {
                out.push(RunningActivity::Tab {
                    id: t.id,
                    badge: t.badge(cx),
                    is_sse,
                    title: t.title(cx),
                    started,
                    detail,
                });
            }
        }
        // Scheduled tasks: executing ones sit immediately after Runner (before active tabs);
        // waiting enabled ones sit at the bottom sorted by soonest next_run_at_ms.
        let sched = self.schedules.read(cx);
        let mut executing_scheds = Vec::new();
        let mut waiting_scheds = Vec::new();
        for task in sched.tasks() {
            let active = sched.active_run(task.id);
            if !task.enabled && active.is_none() {
                continue;
            }
            let last = task.last_run();
            let row = RunningActivity::Schedule {
                id: task.id,
                name: task.name.clone().into(),
                trigger_summary: trigger_summary(&task.trigger),
                next_run_at_ms: sched.next_run(task.id),
                executing: active.is_some(),
                started: active.map(|a| a.started),
                done: active.map_or(0, |a| a.done),
                total: active.map_or(0, |a| a.total),
                last_succeeded: last.map(|r| r.succeeded),
                last_status: last.and_then(|r| r.status),
            };
            if active.is_some() {
                executing_scheds.push(row);
            } else {
                waiting_scheds.push(row);
            }
        }
        waiting_scheds.sort_by_key(|a| match a {
            RunningActivity::Schedule { next_run_at_ms, .. } => next_run_at_ms.unwrap_or(i64::MAX),
            _ => i64::MAX,
        });
        let runner_prefix = usize::from(
            out.first()
                .is_some_and(|a| matches!(a, RunningActivity::Runner { .. })),
        );
        for (i, item) in executing_scheds.into_iter().enumerate() {
            out.insert(runner_prefix + i, item);
        }
        out.extend(waiting_scheds);
        out
    }

    pub(crate) fn running_activity_count(&self, cx: &App) -> usize {
        self.running_activities(cx).len()
    }

    /// Starts or stops the elapsed-time ticker: it only runs while the History panel is visible
    /// and something is running, so an idle app never wakes up for it.
    fn sync_activity_ticker(&mut self, cx: &mut Context<Self>) {
        let wanted = self.activity_ticker_wanted(cx);
        if !wanted {
            self.activity_tick_task = None;
            self.activity_ticking = false;
            return;
        }
        if self.activity_ticking {
            return;
        }
        self.activity_ticking = true;
        self.activity_tick_task = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(ACTIVITY_TICK).await;
                let keep = this
                    .update(cx, |this, cx| {
                        let keep = this.activity_ticker_wanted(cx);
                        if !keep {
                            this.activity_ticking = false;
                        }
                        // Redraw once more on the way out so a finished item leaves the list.
                        cx.notify();
                        keep
                    })
                    .unwrap_or(false);
                if !keep {
                    break;
                }
            }
        }));
    }

    fn activity_ticker_wanted(&self, cx: &App) -> bool {
        !self.sidebar_collapsed
            && self.sidebar_section == SidebarSection::History
            && self.running_activity_count(cx) > 0
    }

    /// Opens (or, when already showing, closes) the History panel.
    pub fn open_history_panel(&mut self, cx: &mut Context<Self>) {
        self.open_sidebar_section(SidebarSection::History, cx);
    }

    pub fn open_history_panel_in(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_sidebar_section_in(SidebarSection::History, window, cx);
    }

    /// Activates the tab behind a running row.
    pub fn focus_running_tab(&mut self, id: TabId, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(ix) = self.tab_index(id, cx) {
            self.activate(ix, window, cx);
            self.collapse_sidebar_if_overlay(window, cx);
        }
    }

    /// Cancels the request, disconnects the session or stops the diagnostics of tab `id`.
    pub fn stop_running_tab(&mut self, id: TabId, cx: &mut Context<Self>) {
        let Some(tab) = self.tab_by_id(id, cx) else {
            return;
        };
        tab.update(cx, |t, cx| {
            if t.response.is_in_flight() {
                t.cancel(cx);
            }
            if t.ws.is_active() {
                t.ws_disconnect(cx);
            }
            if let Some(mcp) = &t.mcp
                && mcp.read(cx).is_active()
            {
                mcp.update(cx, |m, cx| m.reset(cx));
            }
            if t.diag.phase.is_running() {
                t.diag_stop(cx);
            }
        });
    }

    /// Stops the collection run, every running tab, and pauses enabled scheduled tasks.
    pub fn stop_all_running(&mut self, cx: &mut Context<Self>) {
        if let Some(sheet) = &self.runner_sheet {
            let runner = sheet.read(cx).state.clone();
            runner.update(cx, |r, cx| r.stop(cx));
        }
        let ids: Vec<TabId> = self
            .running_activities(cx)
            .into_iter()
            .filter_map(|a| match a {
                RunningActivity::Tab { id, .. } => Some(id),
                RunningActivity::Runner { .. } | RunningActivity::Schedule { .. } => None,
            })
            .collect();
        for id in ids {
            self.stop_running_tab(id, cx);
        }
        let paused = self.schedules.update(cx, |s, cx| s.pause_all_enabled(cx));
        if !paused.is_empty() {
            self.last_paused_schedules = paused;
        }
        cx.notify();
    }

    pub fn pause_schedule(&mut self, id: Ulid, cx: &mut Context<Self>) {
        self.schedules
            .update(cx, |s, cx| s.set_enabled(id, false, cx));
        self.last_paused_schedules = vec![id];
        cx.notify();
    }

    pub fn resume_paused_schedules(&mut self, cx: &mut Context<Self>) {
        let ids = std::mem::take(&mut self.last_paused_schedules);
        if !ids.is_empty() {
            self.schedules.update(cx, |s, cx| s.resume_many(&ids, cx));
            cx.notify();
        }
    }

    /// Stops the collection run only.
    pub fn stop_runner(&mut self, cx: &mut Context<Self>) {
        if let Some(sheet) = &self.runner_sheet {
            let runner = sheet.read(cx).state.clone();
            runner.update(cx, |r, cx| r.stop(cx));
        }
    }

    /// 清空全部历史记录。
    pub fn clear_history(&mut self, cx: &mut Context<Self>) {
        self.clear_history_by_retention(HistoryRetention::All, cx);
    }

    /// Removes the history entries `retention` selects (older than N days, or everything).
    pub fn clear_history_by_retention(
        &mut self,
        retention: HistoryRetention,
        cx: &mut Context<Self>,
    ) {
        let next = retention.retain_shared(&self.history, now_ms());
        if next.len() == self.history.len() {
            return;
        }
        self.replace_history(next, cx);
    }

    /// Asks which part of the history to clear: everything, or entries older than a week /
    /// a month / three months. Each option shows how many entries it would remove.
    pub fn open_clear_history_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.history.is_empty() {
            return;
        }
        let history = self.history.clone();
        let now = now_ms();
        let initial = HistoryRetention::ALL
            .into_iter()
            .find(|r| r.removal_count(&history, now) > 0)
            .unwrap_or(HistoryRetention::All);
        let selected: Entity<HistoryRetention> = cx.new(|_| initial);
        let weak = cx.entity().downgrade();
        window.open_dialog(cx, move |dialog, _, cx| {
            let removable = selected.read(cx).removal_count(&history, now);
            let selected_for_ok = selected.clone();
            let selected_for_rows = selected.clone();
            let history_for_rows = history.clone();
            let weak = weak.clone();
            dialog
                .title(tr!("dialog.clear_history.title"))
                .content(move |content, _, cx| {
                    content
                        .child(
                            div()
                                .text_sm()
                                .text_color(cx.theme().muted_foreground)
                                .child(tr!("dialog.clear_history.description")),
                        )
                        .child(clear_history_options(
                            &selected_for_rows,
                            &history_for_rows,
                            now,
                            cx,
                        ))
                })
                .footer(
                    DialogFooter::new()
                        .child(
                            DialogClose::new().child(
                                Button::new("cancel-clear-history")
                                    .outline()
                                    .label(tr!("common.cancel")),
                            ),
                        )
                        .child(
                            DialogAction::new().child(
                                Button::new("ok-clear-history")
                                    .danger()
                                    .disabled(removable == 0)
                                    .label(tr!("dialog.clear_history.confirm")),
                            ),
                        ),
                )
                .on_ok(move |_, _, cx| {
                    let retention = *selected_for_ok.read(cx);
                    if let Some(ws) = weak.upgrade() {
                        ws.update(cx, |ws, cx| ws.clear_history_by_retention(retention, cx));
                    }
                    true
                })
        });
    }

    /// 组织操作共用：`retag` 返回 None = 这条不动，Some(f) = 把所在文件夹设为 f。
    /// 只重写真正变化的文件；**不碰 `updated_at`**（spec §3，组织操作不算内容修改）。
    fn retag_saved(
        &mut self,
        mut retag: impl FnMut(&SavedRequest) -> Option<Option<Ulid>>,
        cx: &mut Context<Self>,
    ) {
        let list = Rc::make_mut(&mut self.saved);
        let mut changed = Vec::new();
        for request in list.iter_mut() {
            if let Some(new_folder) = retag(request)
                && request.folder != new_folder
            {
                request.folder = new_folder;
                changed.push(request.clone());
            }
        }
        if changed.is_empty() {
            return;
        }
        for request in &changed {
            for tab in &self.tabs {
                if tab.read(cx).saved_id == Some(request.id) {
                    let folder = request.folder;
                    tab.update(cx, |t, cx| {
                        t.saved_folder = folder;
                        cx.notify();
                    });
                }
            }
        }
        if let Some(store) = store(cx) {
            for request in changed {
                store.write_request(request);
            }
        }
        self.rebuild_tree_rows(cx);
        cx.notify();
    }

    /// 已保存请求改名：写回请求文件，同步打开着它的 Tab 的标题。
    /// 与 `retag_saved` 同一规则：改名是整理操作，**不碰 `updated_at`**（spec §3），
    /// 也不把 Tab 置脏——Tab 里的草稿内容没变。去掉首尾空白后为空、或与原名相同则什么都不做。
    pub fn rename_saved(&mut self, id: Ulid, name: &str, cx: &mut Context<Self>) {
        let name = name.trim();
        if name.is_empty() {
            return;
        }
        let list = Rc::make_mut(&mut self.saved);
        let Some(request) = list.iter_mut().find(|r| r.id == id) else {
            return;
        };
        if request.name == name {
            return;
        }
        request.name = name.to_string();
        let request = request.clone();
        for tab in &self.tabs {
            if tab.read(cx).saved_id == Some(id) {
                let name: SharedString = request.name.clone().into();
                tab.update(cx, |t, cx| {
                    t.saved_name = Some(name);
                    cx.notify();
                });
            }
        }
        if let Some(store) = store(cx) {
            store.write_request(request);
        }
        crate::state::var_lsp::sync_saved_requests(cx, &self.saved);
        self.rebuild_tree_rows(cx);
        cx.notify();
    }

    /// 给某个 Tab 改名：保存过的改已保存请求本身（[`Self::rename_saved`]），
    /// 没保存的只记在 Tab 上（`pending_name`，首次保存时当默认名）。空名不提交。
    pub fn rename_tab(&mut self, tab: &Entity<RequestTab>, name: &str, cx: &mut Context<Self>) {
        let name = name.trim();
        if name.is_empty() {
            return;
        }
        match tab.read(cx).saved_id {
            Some(id) => self.rename_saved(id, name, cx),
            None => {
                let name: SharedString = name.to_string().into();
                tab.update(cx, |t, cx| {
                    t.pending_name = Some(name);
                    cx.notify();
                });
                cx.notify();
            }
        }
    }

    /// 点标题：标题行变成输入框，预填当前名并全选、拿到焦点。
    #[cfg(test)]
    pub fn start_title_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let id = self.active_tab().read(cx).id;
        self.start_title_edit_for(id, window, cx);
    }

    /// Edits the title of one tab in place (each pane has its own title row); the tab's pane
    /// takes focus first.
    pub fn start_title_edit_for(&mut self, id: TabId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.tab_by_id(id, cx) else {
            return;
        };
        if let Some((pane, _)) = self.pane_of_tab(&tab, cx) {
            self.focus_pane(pane.node, window, cx);
        }
        let title = tab.read(cx).title(cx);
        // 先聚焦再全选：聚焦会把光标放回末尾、清掉已有选区
        self.title_editor.update(cx, |input, cx| {
            input.set_value(title, window, cx);
            input.focus(window, cx);
            input.select_all(window, cx);
        });
        self.editing_title = Some(id);
        cx.notify();
    }

    /// 回车或失焦：把输入框里的名字交给 [`Self::rename_tab`]（空名在那里被丢掉，
    /// 标题自然恢复原名）。编辑期间那个 Tab 被关掉了就什么也不做。
    pub fn commit_title_edit(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.editing_title.take() else {
            return;
        };
        let name = self.title_editor.read(cx).value().to_string();
        if let Some(tab) = self.tabs.iter().find(|t| t.read(cx).id == id).cloned() {
            self.rename_tab(&tab, &name, cx);
        }
        cx.notify();
    }

    /// 标题行里的标题：展示态是可点的名字（悬停给一层浅底，提示能改），
    /// 编辑态换成输入框。Esc 由输入框冒泡上来的 `Escape` action 在这一层接住。
    /// The title row of one pane: request path and name (click to rename), the tab's environment
    /// switcher and, when given, `extra` controls (the zoom button of the primary pane).
    pub(crate) fn render_pane_title_row(
        &self,
        tab: &Entity<RequestTab>,
        extra: Option<AnyElement>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let title = self.render_title(tab, cx);
        let switcher =
            render_tab_env_switcher(tab, cx.entity().downgrade(), self.environment_label(cx), cx);
        let trailing = h_flex()
            .gap_1()
            .items_center()
            .child(switcher)
            .children(extra)
            .into_any_element();
        tab.read(cx)
            .render_title_row(title, trailing, cx)
            .into_any_element()
    }

    fn render_title(&self, tab: &Entity<RequestTab>, cx: &mut Context<Self>) -> AnyElement {
        let editing = self.editing_title == Some(tab.read(cx).id);
        if editing {
            return div()
                .id("title-edit")
                .flex_1()
                .min_w_0()
                .max_w(px(480.))
                .on_action(cx.listener(|this, _: &Escape, _, cx| this.cancel_title_edit(cx)))
                .child(
                    Input::new(&self.title_editor)
                        .small()
                        .aria_label(tr!("url_bar.request_name")),
                )
                .into_any_element();
        }
        let (id, title, title_is_url) = {
            let t = tab.read(cx);
            (t.id, t.title(cx), t.is_url_derived_title(cx))
        };
        let hover_bg = cx.theme().secondary_hover;
        div()
            .id("title-display")
            .role(Role::Button)
            .aria_label(tr!("url_bar.rename_aria", name = title.clone()))
            .min_w_0()
            .px_1()
            .rounded(cx.theme().radius)
            .hover(move |s| s.bg(hover_bg))
            .tooltip(|window, cx| Tooltip::new(tr!("url_bar.rename_hint")).build(window, cx))
            .on_click(
                cx.listener(move |this, _, window, cx| this.start_title_edit_for(id, window, cx)),
            )
            .child(
                div()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .map(|d| {
                        if title_is_url {
                            d.text_ellipsis_middle()
                        } else {
                            d.text_ellipsis()
                        }
                    })
                    .text_base()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(title),
            )
            .into_any_element()
    }

    /// Esc：放弃这次编辑，标题恢复原名。
    pub fn cancel_title_edit(&mut self, cx: &mut Context<Self>) {
        if self.editing_title.take().is_some() {
            cx.notify();
        }
    }

    /// 侧栏「重命名…」：输入框对话框（与重命名分类同款），确定后 [`Self::rename_saved`]；
    /// 不为此打开 Tab，已打开着的 Tab 由 `rename_saved` 同步。
    pub(crate) fn prompt_rename_saved(
        &mut self,
        id: Ulid,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if window.has_active_dialog(cx) {
            return;
        }
        let Some(name) = self
            .saved
            .iter()
            .find(|r| r.id == id)
            .map(|r| r.name.clone())
        else {
            return;
        };
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(tr!("url_bar.request_name"))
                .default_value(SharedString::from(name.clone()))
        });
        let weak = cx.entity().downgrade();
        let input_for_focus = input.clone();
        window.open_dialog(cx, move |dialog, _, _| {
            let input_for_content = input.clone();
            let input_for_ok = input.clone();
            let weak = weak.clone();
            dialog
                .title(tr!("dialog.rename_request.title", name = name.clone()))
                .content(move |content, _, _| {
                    content.child(
                        Input::new(&input_for_content).aria_label(tr!("url_bar.request_name")),
                    )
                })
                .footer(
                    DialogFooter::new()
                        .child(
                            DialogClose::new().child(
                                Button::new("cancel-rename-request")
                                    .outline()
                                    .label(tr!("common.cancel")),
                            ),
                        )
                        .child(
                            DialogAction::new().child(
                                Button::new("ok-rename-request")
                                    .primary()
                                    .label(tr!("common.save")),
                            ),
                        ),
                )
                .on_ok(move |_, _, cx| {
                    let to = input_for_ok.read(cx).value().to_string();
                    if let Some(ws) = weak.upgrade() {
                        ws.update(cx, |ws, cx| ws.rename_saved(id, &to, cx));
                    }
                    true
                })
        });
        input_for_focus.update(cx, |s, cx| {
            s.focus(window, cx);
            s.select_all(window, cx);
        });
    }

    /// 把已保存请求移到某个文件夹（None = 未归类）；文件夹不存在时按未归类处理。
    pub fn move_saved_to_folder(&mut self, id: Ulid, folder: Option<Ulid>, cx: &mut Context<Self>) {
        let folder = folder.filter(|f| collections::collections(cx).get(*f).is_some());
        self.retag_saved(|r| (r.id == id).then_some(folder), cx);
        self.reveal_saved(id, cx);
    }

    /// 替换文件夹的继承配置；文件夹不存在时什么都不做。界面上由文件夹设置抽屉直接写全局树，
    /// 这里给测试搭场景用。
    #[cfg(test)]
    pub fn set_folder_config(
        &mut self,
        id: Ulid,
        config: getcat_core::folders::FolderConfig,
        cx: &mut Context<Self>,
    ) {
        collections::update(cx, |c| {
            if let Some(f) = c.get_mut(id) {
                f.config = config;
            }
        });
        cx.notify();
    }

    /// 保存对话框的「新建文件夹…」：在根上新建；同名（忽略大小写）根文件夹已存在就直接用它。
    pub fn root_folder_for_save(
        &mut self,
        name: &str,
        cx: &mut Context<Self>,
    ) -> Result<Ulid, FolderError> {
        match self.create_folder(None, name, cx) {
            Err(FolderError::NameTaken) => {
                let wanted = name.trim().to_lowercase();
                collections::collections(cx)
                    .children(None)
                    .into_iter()
                    .find(|f| f.name.to_lowercase() == wanted)
                    .map(|f| f.id)
                    .ok_or(FolderError::NotFound)
            }
            other => other,
        }
    }

    /// 在 `parent`（None = 根）下新建文件夹，返回新 id；新文件夹排在同级最后，父级自动展开。
    pub fn create_folder(
        &mut self,
        parent: Option<Ulid>,
        name: &str,
        cx: &mut Context<Self>,
    ) -> Result<Ulid, FolderError> {
        let name = checked_folder_name(name)?;
        let tree = collections::collections(cx);
        if parent.is_some_and(|p| tree.get(p).is_none()) {
            return Err(FolderError::NotFound);
        }
        if tree.sibling_name_taken(parent, &name, None) {
            return Err(FolderError::NameTaken);
        }
        let folder = Folder {
            order: next_order(tree, parent),
            ..Folder::new(name, parent)
        };
        let id = folder.id;
        collections::update(cx, |c| c.folders.push(folder));
        if let Some(parent) = parent {
            self.expanded_folders.insert(parent);
            self.persist_workspace(cx);
        }
        self.rebuild_tree_rows(cx);
        cx.notify();
        Ok(id)
    }

    pub fn rename_folder(
        &mut self,
        id: Ulid,
        name: &str,
        cx: &mut Context<Self>,
    ) -> Result<(), FolderError> {
        let name = checked_folder_name(name)?;
        let tree = collections::collections(cx);
        let parent = tree.get(id).ok_or(FolderError::NotFound)?.parent;
        if tree.sibling_name_taken(parent, &name, Some(id)) {
            return Err(FolderError::NameTaken);
        }
        collections::update(cx, |c| {
            if let Some(f) = c.get_mut(id) {
                f.name = name;
            }
        });
        self.rebuild_tree_rows(cx);
        cx.notify();
        Ok(())
    }

    /// 把文件夹挂到 `new_parent`（None = 根）下；挂到自己或子孙下面会成环，拒绝且不做任何改动。
    pub fn move_folder(
        &mut self,
        id: Ulid,
        new_parent: Option<Ulid>,
        cx: &mut Context<Self>,
    ) -> Result<(), FolderError> {
        let tree = collections::collections(cx);
        let folder = tree.get(id).ok_or(FolderError::NotFound)?;
        if folder.parent == new_parent {
            return Ok(());
        }
        if new_parent.is_some_and(|p| tree.get(p).is_none()) {
            return Err(FolderError::NotFound);
        }
        if tree.would_cycle(id, new_parent) {
            return Err(FolderError::Cycle);
        }
        if tree.sibling_name_taken(new_parent, &folder.name, Some(id)) {
            return Err(FolderError::NameTaken);
        }
        let order = next_order(tree, new_parent);
        collections::update(cx, |c| {
            if let Some(f) = c.get_mut(id) {
                f.parent = new_parent;
                f.order = order;
            }
        });
        if let Some(parent) = new_parent {
            self.expanded_folders.insert(parent);
            self.persist_workspace(cx);
        }
        self.rebuild_tree_rows(cx);
        cx.notify();
        Ok(())
    }

    /// 删除文件夹。`KeepContents`：子文件夹与请求上移到它的父级（与父级同名的子文件夹自动改名）；
    /// `DeleteContents`：连同全部子孙文件夹与其中的请求一起删除。两种模式都删掉被删文件夹的变量。
    pub fn delete_folder(&mut self, id: Ulid, mode: DeleteFolderMode, cx: &mut Context<Self>) {
        let tree = collections::collections(cx).clone();
        let Some(folder) = tree.get(id) else {
            return;
        };
        let parent = folder.parent;
        let removed: Vec<Ulid> = match mode {
            DeleteFolderMode::KeepContents => vec![id],
            DeleteFolderMode::DeleteContents => {
                std::iter::once(id).chain(tree.descendants(id)).collect()
            }
        };
        match mode {
            DeleteFolderMode::KeepContents => {
                self.retag_saved(|r| (r.folder == Some(id)).then_some(parent), cx);
                collections::update(cx, |c| {
                    c.folders.retain(|f| f.id != id);
                    let children: Vec<Ulid> = c
                        .folders
                        .iter()
                        .filter(|f| f.parent == Some(id))
                        .map(|f| f.id)
                        .collect();
                    for child in children {
                        let name = c.get(child).map(|f| f.name.clone()).unwrap_or_default();
                        let unique = c.unique_name(parent, &name, child);
                        if let Some(f) = c.get_mut(child) {
                            f.parent = parent;
                            f.name = unique;
                        }
                    }
                });
            }
            DeleteFolderMode::DeleteContents => {
                let doomed: Vec<Ulid> = self
                    .saved
                    .iter()
                    .filter(|r| r.folder.is_some_and(|f| removed.contains(&f)))
                    .map(|r| r.id)
                    .collect();
                for request in doomed {
                    self.delete_saved(request, cx);
                }
                collections::update(cx, |c| c.folders.retain(|f| !removed.contains(&f.id)));
            }
        }
        variables::update(cx, |s| {
            for f in &removed {
                s.remove_folder(*f);
            }
        });
        for f in &removed {
            self.expanded_folders.remove(f);
        }
        self.rebuild_tree_rows(cx);
        self.persist_workspace(cx);
        cx.notify();
    }

    /// 侧栏点击：已有 Tab 打开着这条 → 激活它；否则新建 Tab 载入。
    pub fn open_saved(&mut self, id: Ulid, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(ix) = self
            .tabs
            .iter()
            .position(|t| t.read(cx).saved_id == Some(id))
        {
            self.activate(ix, window, cx);
            self.collapse_sidebar_if_overlay(window, cx);
            return;
        }
        let Some(request) = self.saved.iter().find(|r| r.id == id).cloned() else {
            return;
        };
        let saved_name: SharedString = request.name.clone().into();
        let saved_folder = request.folder;
        let saved_examples = request.examples.clone();
        self.open_tab_with_draft(
            &request.draft,
            |t, _, _| {
                t.saved_id = Some(id);
                t.saved_name = Some(saved_name);
                t.saved_folder = saved_folder;
                t.saved_examples = saved_examples;
                t.dirty = false;
            },
            window,
            cx,
        );
        self.collapse_sidebar_if_overlay(window, cx);
    }

    /// Opens a built-in template in a new unsaved tab (multiple copies may be opened side by side).
    /// Also focuses the template's featured sub-section (Body, Scripts, Ops, Params, or Auth).
    pub fn open_template(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(template) = templates::find(id) else {
            return;
        };
        let draft = template.draft();
        let initial_section = template.initial_section;
        self.open_tab_with_draft(
            &draft,
            |t, _, _| {
                t.saved_id = None;
                // load_draft writes programmatically without emitting InputEvent, so mark dirty.
                t.dirty = true;
                if let Some(section) = initial_section {
                    t.request_section = section;
                }
            },
            window,
            cx,
        );
        self.collapse_sidebar_if_overlay(window, cx);
    }

    /// Opens a built-in template in a new tab and immediately triggers the Save dialog.
    pub fn open_template_and_save(
        &mut self,
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if templates::find(id).is_none() {
            return;
        }
        self.open_template(id, window, cx);
        self.save_active(window, cx);
    }

    /// Stops active in-flight work in the outgoing workspace before flushing and hot-switching.
    /// Unlike `stop_all_running`, this cancels in-flight scheduled executions without disabling
    /// `task.enabled` flags or mutating saved schedule state.
    pub(crate) fn prepare_for_workspace_switch(
        &mut self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(sheet) = &self.runner_sheet {
            let runner = sheet.read(cx).state.clone();
            runner.update(cx, |r, cx| r.stop_for_workspace_switch(cx));
        }
        self.schedules
            .update(cx, |s, cx| s.stop_for_workspace_switch(cx));
        if let Some(sheet) = &self.model_compare_sheet {
            sheet.update(cx, |s, cx| s.stop(cx));
        }
        if let Some(sheet) = &self.mock_proxy_sheet {
            sheet.update(cx, |s, cx| s.stop_for_workspace_switch(cx));
        }
        for tab in &self.tabs {
            tab.update(cx, |t, cx| {
                if t.response.is_in_flight() || t.gql_sub.phase.is_active() {
                    t.cancel(cx);
                }
                if t.ws.is_active() {
                    t.ws_disconnect(cx);
                }
                if t.mqtt_state.phase.is_active() {
                    t.mqtt_disconnect(cx);
                }
                if t.socketio_state.phase.is_active() {
                    t.socketio_disconnect(cx);
                }
                if t.grpc_state.phase.is_active() {
                    t.grpc_cancel(cx);
                }
                if t.webrtc_state.phase.is_active() {
                    t.webrtc_disconnect(cx);
                }
                if t.diag.phase.is_running() {
                    t.diag_stop(cx);
                }
                if t.stun_turn_state.phase.is_running() {
                    t.stun_turn_stop(cx);
                }
                if t.storage_state.busy {
                    t.storage_cancel(cx);
                }
                if let Some(mcp) = &t.mcp
                    && mcp.read(cx).is_active()
                {
                    mcp.update(cx, |m, cx| m.reset(cx));
                }
            });
        }
        if let Some(queue) = cx.try_global::<CompletedRequest>() {
            queue.0.borrow_mut().clear();
        }
        if let Some(queue) = cx.try_global::<ExampleActionQueue>() {
            queue.0.borrow_mut().clear();
        }
    }

    /// Hot-reloads the entire Workspace view in-place after switching to another local workspace.
    pub fn reload_from_loaded(
        &mut self,
        loaded: Loaded,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Loaded {
            workspace: state,
            schedules: loaded_schedules,
            history,
            drafts,
            requests,
            ..
        } = loaded;
        let mut saved = requests;
        sort_saved(&mut saved);
        let mut history: Vec<Arc<HistoryEntry>> = history.into_iter().map(Arc::new).collect();
        let history_limit = settings::current(cx).history.clamped().max_entries;
        if history.len() > history_limit {
            history.truncate(history_limit);
            if let Some(store) = store(cx) {
                store.write_history_shared(history.clone());
            }
        }
        let state = state.unwrap_or_default();
        let saved = Rc::new(saved);
        crate::state::var_lsp::sync_saved_requests(cx, &saved);
        let split = state.split;
        let (drafts, active) = order_drafts(&state, drafts);

        let mut tab_list: Vec<Entity<RequestTab>> = drafts
            .into_iter()
            .map(|d| {
                let saved_request = d.saved_id.and_then(|id| saved.iter().find(|r| r.id == id));
                let saved_name: Option<SharedString> =
                    saved_request.map(|r| SharedString::from(r.name.clone()));
                let saved_folder = match saved_request {
                    Some(r) => r.folder,
                    None => d.folder,
                };
                let saved_examples = saved_request
                    .map(|r| r.examples.clone())
                    .unwrap_or_default();
                let still_saved = saved_name.is_some();
                cx.new(|cx| {
                    let mut tab = RequestTab::new(d.id, window, cx);
                    tab.load_draft(&d.draft, window, cx);
                    tab.split = split;
                    tab.saved_id = d.saved_id.filter(|_| still_saved);
                    tab.saved_name = saved_name;
                    tab.saved_folder = saved_folder;
                    tab.saved_examples = saved_examples;
                    tab.dirty = d.dirty || (d.saved_id.is_some() && !still_saved);
                    tab.environment = d.environment;
                    tab.auth
                        .update(cx, |auth, _| auth.set_environment(d.environment));
                    tab
                })
            })
            .collect();
        if tab_list.is_empty() {
            tab_list.push(Self::make_blank_tab(split, window, cx));
        }

        let valid: Vec<TabId> = tab_list.iter().map(|t| t.read(cx).id).collect();
        let active_id = active.or_else(|| valid.first().copied());
        let by_id: HashMap<TabId, Entity<RequestTab>> = tab_list
            .iter()
            .map(|t| (t.read(cx).id, t.clone()))
            .collect();
        let saved_layout = state
            .dock_layout
            .clone()
            .and_then(|layout| layout.reconcile(&valid))
            .unwrap_or_else(|| SavedDockNode::single(valid.clone(), active_id));
        let layout = dock_sync::dock_layout_from_saved(&saved_layout, &by_id, cx);
        self.dock_area
            .update(cx, |area, cx| area.set_center(layout, window, cx));

        let (primary_node, focused_node) = {
            let panes = self
                .dock_area
                .read(cx)
                .layout(DockPlacement::Center)
                .map(dock_sync::panes)
                .unwrap_or_default();
            let holding = |tab_id: Option<TabId>| {
                let pid = PanelId::from(by_id.get(&tab_id?)?.entity_id());
                panes
                    .iter()
                    .find(|p| p.panels.contains(&pid))
                    .map(|p| p.node)
            };
            let primary = holding(dock_sync::primary_tab_of(&saved_layout))
                .or_else(|| panes.first().map(|p| p.node));
            (primary, holding(active_id).or(primary))
        };
        if let (Some(primary_node), Some(focused_node)) = (primary_node, focused_node) {
            self.primary_node = primary_node;
            self.focused_node = focused_node;
        }

        self.tabs = tab_list;
        self.active = active_id
            .and_then(|id| self.tabs.iter().position(|t| t.read(cx).id == id))
            .unwrap_or(0);
        self.saved = saved.clone();
        self.schedules
            .update(cx, |s, cx| s.reload(loaded_schedules, saved.clone(), cx));
        if let Some(sheet) = self.runner_sheet.clone() {
            sheet.update(cx, |s, cx| s.reset_for_workspace(&saved, window, cx));
        }
        if let Some(sheet) = self.model_compare_sheet.clone() {
            sheet.update(cx, |s, cx| s.reset_for_workspace(saved.clone(), window, cx));
        }
        if let Some(sheet) = self.mock_proxy_sheet.clone() {
            sheet.update(cx, |s, cx| s.reset_for_workspace(window, cx));
        }
        self.open_tool = None;
        self.last_open_tool = None;
        self.tool_drawer_prev_focus = None;
        self.code_sheet = None;
        self.variables_sheet = None;
        self.folder_settings_sheet = None;
        self.global_headers_sheet = None;
        self.cookies_sheet = None;
        self.compare_sheet = None;
        self.compare_mark = None;
        self.last_paused_schedules.clear();
        if let Some(queue) = cx.try_global::<CompletedRequest>() {
            queue.0.borrow_mut().clear();
        }
        if let Some(queue) = cx.try_global::<ExampleActionQueue>() {
            queue.0.borrow_mut().clear();
        }
        self.history = Rc::new(history);
        let valid_set: HashSet<TabId> = valid.iter().copied().collect();
        self.pinned_tabs = state
            .pinned_tabs
            .iter()
            .copied()
            .filter(|id| valid_set.contains(id))
            .collect();
        self.selected_requests.clear();
        self.git_drawer_open = false;
        self.git_drawer_prev_focus = None;
        self.overview_git.workspace_dir = None;
        self.overview_git.status = None;
        self.overview_git.inspection = None;
        self.overview_git.in_progress_op = GitInProgressOp::None;
        self.overview_git.rebase_in_progress = false;
        self.overview_git.branches.clear();
        self.overview_git.commits = Rc::new(Vec::new());
        self.overview_git.busy = None;
        self.overview_git.pending_refresh = false;
        self.overview_git.feedback = None;
        self.overview_git.selected_item = None;
        self.overview_git.entity_diff = None;
        self.overview_git.entity_diff_error = None;
        self.overview_git.commit_detail = None;
        self.overview_git.commit_detail_error = None;
        self.overview_git.synced_remote_origin = None;
        self.overview_git.remote_origin_needs_sync = false;
        *self.overview_git.active_quick_popover.borrow_mut() = None;
        self.overview_git.task = None;
        self.overview_git.detail_task = None;
        for input in [
            self.overview_git.commit_input.clone(),
            self.overview_git.quick_commit_input.clone(),
            self.overview_git.branch_search_input.clone(),
            self.overview_git.new_branch_input.clone(),
            self.overview_git.graph_filter_input.clone(),
            self.overview_git.remote_origin_input.clone(),
        ] {
            input.update(cx, |s, cx| s.set_value("", window, cx));
        }
        if self.active_git_workspace_dir(cx).is_some() {
            self.refresh_overview_git_status(cx);
        }
        self.expanded_folders = state.expanded_folders.iter().copied().collect();
        self.split = split;
        self.tab_rows = state.tab_rows.clamp(1, MAX_TAB_ROWS);
        self.tab_page = 0;
        *self.last_persisted_workspace.borrow_mut() = None;
        self.rebuild_tree_rows(cx);
        self.refilter_history();
        cx.notify();
    }

    /// Hot-reloads shared requests after an external Git pull or BYOS sync pass.
    /// Clean open tabs bound to updated saved requests refresh immediately; dirty tabs are preserved.
    pub fn refresh_shared_from_disk(
        &mut self,
        mut requests: Vec<SavedRequest>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        sort_saved(&mut requests);
        let saved = Rc::new(requests);
        for tab in &self.tabs {
            let (saved_id, dirty) = {
                let r = tab.read(cx);
                (r.saved_id, r.dirty)
            };
            let Some(id) = saved_id else {
                continue;
            };
            if let Some(req) = saved.iter().find(|r| r.id == id) {
                let examples = req.examples.clone();
                if !dirty {
                    let draft = req.draft.clone();
                    let name: SharedString = req.name.clone().into();
                    let folder = req.folder;
                    tab.update(cx, |t, cx| {
                        t.load_draft(&draft, window, cx);
                        t.saved_name = Some(name);
                        t.saved_folder = folder;
                        t.saved_examples = examples;
                        t.mark_clean(cx);
                    });
                } else {
                    tab.update(cx, |t, cx| {
                        t.saved_examples = examples;
                        cx.notify();
                    });
                }
            } else {
                // Request was deleted externally: detach tab as dirty unsaved draft.
                tab.update(cx, |t, cx| {
                    t.saved_id = None;
                    t.saved_name = None;
                    t.saved_folder = None;
                    t.saved_examples.clear();
                    t.dirty = true;
                    cx.notify();
                });
            }
        }
        self.saved = saved.clone();
        crate::state::var_lsp::sync_saved_requests(cx, &self.saved);
        self.selected_requests
            .retain(|id| saved.iter().any(|r| r.id == *id));
        self.schedules.update(cx, |s, _| s.set_saved(saved));
        self.rebuild_tree_rows(cx);
        cx.notify();
    }

    /// Duplicates a saved request in the same folder with `"<name> (Copy)"` and returns the new ID.
    pub fn duplicate_saved_request(&mut self, id: Ulid, cx: &mut Context<Self>) -> Option<Ulid> {
        if crate::state::workspaces::is_read_only(cx) {
            return None;
        }
        let orig = self.saved.iter().find(|r| r.id == id)?.clone();
        let now = now_ms();
        let new_id = Ulid::generate();
        let dup = SavedRequest {
            id: new_id,
            name: format!("{} (Copy)", orig.name),
            folder: orig.folder,
            group: orig.group,
            source: None,
            draft: orig.draft,
            examples: orig.examples,
            created_at: now,
            updated_at: now,
        };
        self.upsert_saved(dup, cx);
        self.reveal_saved(new_id, cx);
        cx.notify();
        Some(new_id)
    }

    /// Duplicates a saved request in the same folder and opens it in a tab.
    pub fn duplicate_saved(
        &mut self,
        id: Ulid,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Ulid> {
        let new_id = self.duplicate_saved_request(id, cx)?;
        self.open_saved(new_id, window, cx);
        Some(new_id)
    }

    pub fn selected_requests(&self) -> &BTreeSet<Ulid> {
        &self.selected_requests
    }

    pub fn toggle_select_saved(&mut self, id: Ulid, cx: &mut Context<Self>) {
        if !self.saved.iter().any(|r| r.id == id) {
            return;
        }
        if !self.selected_requests.remove(&id) {
            self.selected_requests.insert(id);
        }
        cx.notify();
    }

    pub fn clear_selected_requests(&mut self, cx: &mut Context<Self>) {
        if !self.selected_requests.is_empty() {
            self.selected_requests.clear();
            cx.notify();
        }
    }

    /// Moves all multi-selected saved requests into `folder` (`None` = uncategorized) and clears selection.
    pub fn move_selected_saved_to_folder(&mut self, folder: Option<Ulid>, cx: &mut Context<Self>) {
        if crate::state::workspaces::is_read_only(cx) || self.selected_requests.is_empty() {
            return;
        }
        let folder = folder.filter(|f| collections::collections(cx).get(*f).is_some());
        let selected = std::mem::take(&mut self.selected_requests);
        self.retag_saved(|r| selected.contains(&r.id).then_some(folder), cx);
        if let Some(fid) = folder {
            self.expanded_folders.insert(fid);
            self.rebuild_tree_rows(cx);
            self.persist_workspace(cx);
        }
        cx.notify();
    }

    /// Deletes all multi-selected saved requests and clears selection.
    pub fn delete_selected_saved(&mut self, cx: &mut Context<Self>) {
        if crate::state::workspaces::is_read_only(cx) || self.selected_requests.is_empty() {
            return;
        }
        let ids: Vec<Ulid> = std::mem::take(&mut self.selected_requests)
            .into_iter()
            .collect();
        for id in ids {
            self.delete_saved(id, cx);
        }
    }

    /// Opens the folder picker to batch-move all selected saved requests.
    pub(crate) fn prompt_move_selected_saved(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if window.has_active_dialog(cx) || self.selected_requests.is_empty() {
            return;
        }
        let mut targets: Vec<Option<Ulid>> = vec![None];
        let mut labels = vec![tr!("dialog.folder.uncategorized").to_string()];
        for (fid, label) in folder_tree::folder_options(collections::collections(cx)) {
            targets.push(Some(fid));
            labels.push(label);
        }
        self.open_folder_picker(
            tr!(
                "collab_tools_ui.sidebar.batch_move_title",
                count = self.selected_requests.len()
            ),
            labels,
            0,
            move |ws, row, cx| {
                ws.move_selected_saved_to_folder(targets[row], cx);
                Ok(())
            },
            window,
            cx,
        );
    }

    /// Confirms and deletes all multi-selected saved requests.
    pub(crate) fn confirm_delete_selected_saved(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if window.has_active_dialog(cx) || self.selected_requests.is_empty() {
            return;
        }
        let count = self.selected_requests.len();
        let weak = cx.entity().downgrade();
        window.open_alert_dialog(cx, move |alert, _, _| {
            let weak = weak.clone();
            alert
                .title(tr!(
                    "collab_tools_ui.sidebar.batch_delete_title",
                    count = count
                ))
                .description(tr!("collab_tools_ui.sidebar.batch_delete_body"))
                .button_props(
                    DialogButtonProps::default()
                        .ok_text(tr!("common.delete"))
                        .ok_variant(ButtonVariant::Danger)
                        .cancel_text(tr!("common.cancel"))
                        .show_cancel(true),
                )
                .on_ok(move |_, _, cx| {
                    if let Some(ws) = weak.upgrade() {
                        ws.update(cx, |ws, cx| ws.delete_selected_saved(cx));
                    }
                    true
                })
        });
    }

    /// 删除已保存请求：移出列表、删文件；正打开着它的 Tab 退化为未保存、有改动。
    pub fn delete_saved(&mut self, id: Ulid, cx: &mut Context<Self>) {
        if crate::state::workspaces::is_read_only(cx) {
            return;
        }
        let list = Rc::make_mut(&mut self.saved);
        let before = list.len();
        list.retain(|r| r.id != id);
        if list.len() == before {
            return;
        }
        self.selected_requests.remove(&id);
        crate::state::workspaces::suppress_watcher(cx);
        if let Some(store) = store(cx) {
            store.delete_request(id);
        }
        for tab in &self.tabs {
            if tab.read(cx).saved_id == Some(id) {
                tab.update(cx, |t, cx| {
                    t.saved_id = None;
                    t.saved_name = None;
                    t.saved_folder = None;
                    t.saved_examples.clear();
                    t.dirty = true;
                    t.save_draft_now(cx);
                    cx.notify();
                });
            }
        }
        crate::state::var_lsp::sync_saved_requests(cx, &self.saved);
        self.rebuild_tree_rows(cx);
        cx.notify();
    }

    /// 删除前确认（需要窗口根视图是 gpui_kit::component::Root；测试不走这里）。
    pub(crate) fn confirm_delete_saved(
        &mut self,
        id: Ulid,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // 已有对话框时再开一个会叠层且抢焦点（Plan 3 决策 P3-3）：忽略这次请求。
        if window.has_active_dialog(cx) {
            return;
        }
        let Some(name) = self
            .saved
            .iter()
            .find(|r| r.id == id)
            .map(|r| r.name.clone())
        else {
            return;
        };
        let weak = cx.entity().downgrade();
        // 破坏性确认走 AlertDialog（设计指南）：标题点名对象，正文只写后果，
        // 按钮由 button_props 自动生成，确认键用结果动词。
        window.open_alert_dialog(cx, move |alert, _, _| {
            let weak = weak.clone();
            alert
                .title(tr!("dialog.delete_saved.title", name = name))
                .description(tr!("dialog.delete_saved.body"))
                .button_props(
                    DialogButtonProps::default()
                        .ok_text(tr!("common.delete"))
                        .ok_variant(ButtonVariant::Danger)
                        .cancel_text(tr!("common.cancel"))
                        .show_cancel(true),
                )
                .on_ok(move |_, _, cx| {
                    if let Some(ws) = weak.upgrade() {
                        ws.update(cx, |ws, cx| ws.delete_saved(id, cx));
                    }
                    true
                })
        });
    }

    /// 新建 / 重命名文件夹：输入框对话框。名字无效或与同级重名时对话框不关闭，正文给出原因。
    pub(crate) fn prompt_folder_name(
        &mut self,
        target: FolderNameTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if window.has_active_dialog(cx) {
            return;
        }
        let tree = collections::collections(cx);
        let (title, default) = match target {
            FolderNameTarget::New { parent } => (
                match parent {
                    Some(p) => tr!("dialog.folder.new_sub_title", parent = tree.path_label(p)),
                    None => tr!("dialog.folder.new_title"),
                },
                String::new(),
            ),
            FolderNameTarget::Rename { id } => {
                let Some(f) = tree.get(id) else {
                    return;
                };
                (
                    tr!("dialog.folder.rename_title", name = f.name.clone()),
                    f.name.clone(),
                )
            }
        };
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(tr!("dialog.folder.name"))
                .default_value(SharedString::from(default))
        });
        let error: Entity<Option<SharedString>> = cx.new(|_| None);
        let weak = cx.entity().downgrade();
        let input_for_focus = input.clone();
        window.open_dialog(cx, move |dialog, _, _| {
            let input_for_content = input.clone();
            let input_for_ok = input.clone();
            let error_for_content = error.clone();
            let error_for_ok = error.clone();
            let weak = weak.clone();
            dialog
                .title(title.clone())
                .content(move |content, _, cx| {
                    content
                        .child(Input::new(&input_for_content).aria_label(tr!("dialog.folder.name")))
                        .when_some(error_for_content.read(cx).clone(), |c, msg| {
                            c.child(div().text_xs().text_color(cx.theme().danger).child(msg))
                        })
                })
                .footer(
                    DialogFooter::new()
                        .child(
                            DialogClose::new().child(
                                Button::new("cancel-folder")
                                    .outline()
                                    .label(tr!("common.cancel")),
                            ),
                        )
                        .child(
                            DialogAction::new().child(
                                Button::new("ok-folder").primary().label(tr!("common.save")),
                            ),
                        ),
                )
                .on_ok(move |_, _, cx| {
                    let name = input_for_ok.read(cx).value().to_string();
                    let Some(ws) = weak.upgrade() else {
                        return true;
                    };
                    let result = ws.update(cx, |ws, cx| match target {
                        FolderNameTarget::New { parent } => {
                            ws.create_folder(parent, &name, cx).map(|_| ())
                        }
                        FolderNameTarget::Rename { id } => ws.rename_folder(id, &name, cx),
                    });
                    match result {
                        Ok(()) => true,
                        Err(e) => {
                            error_for_ok.update(cx, |msg, cx| {
                                *msg = Some(folder_error_text(e));
                                cx.notify();
                            });
                            false
                        }
                    }
                })
        });
        input_for_focus.update(cx, |s, cx| {
            s.focus(window, cx);
            s.select_all(window, cx);
        });
    }

    /// 删除文件夹：三个按钮——取消 / 保留内容（上移一级）/ 全部删除。
    /// 空文件夹只给「删除」一个确认。
    pub(crate) fn confirm_delete_folder(
        &mut self,
        id: Ulid,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if window.has_active_dialog(cx) {
            return;
        }
        let tree = collections::collections(cx);
        let Some(folder) = tree.get(id) else {
            return;
        };
        let name = folder.name.clone();
        let mut ids = tree.descendants(id);
        ids.push(id);
        let requests = self
            .saved
            .iter()
            .filter(|r| r.folder.is_some_and(|f| ids.contains(&f)))
            .count();
        let empty = requests == 0 && ids.len() == 1;
        let weak = cx.entity().downgrade();
        window.open_dialog(cx, move |dialog, _, _| {
            let keep = weak.clone();
            let all = weak.clone();
            let body = if empty {
                tr!("dialog.folder.delete_empty_body")
            } else {
                tr!(
                    "dialog.folder.delete_body",
                    folders = ids.len() - 1,
                    count = requests
                )
            };
            let mut footer = DialogFooter::new().child(
                DialogClose::new().child(
                    Button::new("cancel-delete-folder")
                        .outline()
                        .label(tr!("common.cancel")),
                ),
            );
            if !empty {
                footer = footer.child(
                    Button::new("delete-folder-keep")
                        .outline()
                        .label(tr!("dialog.folder.delete_keep"))
                        .on_click(move |_, window, cx| {
                            if let Some(ws) = keep.upgrade() {
                                ws.update(cx, |ws, cx| {
                                    ws.delete_folder(id, DeleteFolderMode::KeepContents, cx)
                                });
                            }
                            window.close_dialog(cx);
                        }),
                );
            }
            footer = footer.child(
                Button::new("delete-folder-all")
                    .danger()
                    .label(if empty {
                        tr!("common.delete")
                    } else {
                        tr!("dialog.folder.delete_all")
                    })
                    .on_click(move |_, window, cx| {
                        if let Some(ws) = all.upgrade() {
                            ws.update(cx, |ws, cx| {
                                ws.delete_folder(id, DeleteFolderMode::DeleteContents, cx)
                            });
                        }
                        window.close_dialog(cx);
                    }),
            );
            dialog
                .title(tr!("dialog.folder.delete_title", name = name.clone()))
                .content(move |content, _, cx| {
                    content.child(
                        div()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .child(body.clone()),
                    )
                })
                .footer(footer)
        });
    }

    /// 「移动到…」：选择目标文件夹（含「未归类」）的对话框。
    pub(crate) fn prompt_move_saved(
        &mut self,
        id: Ulid,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if window.has_active_dialog(cx) {
            return;
        }
        let Some(current) = self.saved.iter().find(|r| r.id == id).map(|r| r.folder) else {
            return;
        };
        let mut targets: Vec<Option<Ulid>> = vec![None];
        let mut labels = vec![tr!("dialog.folder.uncategorized").to_string()];
        for (fid, label) in folder_tree::folder_options(collections::collections(cx)) {
            targets.push(Some(fid));
            labels.push(label);
        }
        let selected = targets.iter().position(|t| *t == current).unwrap_or(0);
        self.open_folder_picker(
            tr!("dialog.folder.move_request_title"),
            labels,
            selected,
            move |ws, row, cx| {
                ws.move_saved_to_folder(id, targets[row], cx);
                Ok(())
            },
            window,
            cx,
        );
    }

    /// 「移动文件夹到…」：目标里排除自己与子孙（那会成环）。
    pub(crate) fn prompt_move_folder(
        &mut self,
        id: Ulid,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if window.has_active_dialog(cx) {
            return;
        }
        let tree = collections::collections(cx);
        let Some(folder) = tree.get(id) else {
            return;
        };
        let current = folder.parent;
        let mut targets: Vec<Option<Ulid>> = vec![None];
        let mut labels = vec![tr!("dialog.folder.root").to_string()];
        for (fid, label) in folder_tree::folder_options(tree) {
            if !tree.would_cycle(id, Some(fid)) {
                targets.push(Some(fid));
                labels.push(label);
            }
        }
        let selected = targets.iter().position(|t| *t == current).unwrap_or(0);
        self.open_folder_picker(
            tr!("dialog.folder.move_folder_title"),
            labels,
            selected,
            move |ws, row, cx| ws.move_folder(id, targets[row], cx),
            window,
            cx,
        );
    }

    /// 文件夹选择对话框的公共部分：一个下拉 + 确定；`apply` 出错时对话框不关并显示原因。
    fn open_folder_picker(
        &mut self,
        title: SharedString,
        labels: Vec<String>,
        selected: usize,
        apply: impl Fn(&mut Workspace, usize, &mut Context<Workspace>) -> Result<(), FolderError>
        + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let select =
            cx.new(|cx| SelectState::new(labels, Some(IndexPath::new(selected)), window, cx));
        let error: Entity<Option<SharedString>> = cx.new(|_| None);
        let weak = cx.entity().downgrade();
        let apply = Rc::new(apply);
        window.open_dialog(cx, move |dialog, _, _| {
            let select_for_content = select.clone();
            let select_for_ok = select.clone();
            let error_for_content = error.clone();
            let error_for_ok = error.clone();
            let weak = weak.clone();
            let apply = apply.clone();
            dialog
                .title(title.clone())
                .content(move |content, _, cx| {
                    content
                        .child(
                            div()
                                .id("folder-picker")
                                .aria_label(tr!("dialog.folder.target"))
                                .child(Select::new(&select_for_content)),
                        )
                        .when_some(error_for_content.read(cx).clone(), |c, msg| {
                            c.child(div().text_xs().text_color(cx.theme().danger).child(msg))
                        })
                })
                .footer(
                    DialogFooter::new()
                        .child(
                            DialogClose::new().child(
                                Button::new("cancel-move")
                                    .outline()
                                    .label(tr!("common.cancel")),
                            ),
                        )
                        .child(
                            DialogAction::new().child(
                                Button::new("ok-move")
                                    .primary()
                                    .label(tr!("dialog.folder.move_ok")),
                            ),
                        ),
                )
                .on_ok(move |_, _, cx| {
                    let row = select_for_ok
                        .read(cx)
                        .selected_index(cx)
                        .map(|ix| ix.row)
                        .unwrap_or(0);
                    let Some(ws) = weak.upgrade() else {
                        return true;
                    };
                    match ws.update(cx, |ws, cx| apply(ws, row, cx)) {
                        Ok(()) => true,
                        Err(e) => {
                            error_for_ok.update(cx, |msg, cx| {
                                *msg = Some(folder_error_text(e));
                                cx.notify();
                            });
                            false
                        }
                    }
                })
        });
    }

    /// Opens the Local Workspaces management dialog.
    pub fn open_workspaces_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        crate::ui::workspace_dialog::open_workspaces_dialog(
            cx.entity(),
            crate::ui::workspace_dialog::WorkspaceDialogTab::List,
            window,
            cx,
        );
    }

    /// Unified pre-save decision used by normal tab saves, capture-proxy direct saves,
    /// and collection imports.
    pub(crate) fn is_shared_workspace(cx: &App) -> bool {
        crate::state::workspaces::active_entry(cx).is_some_and(|e| {
            e.is_external()
                || matches!(
                    e.sync,
                    getcat_core::workspace::WorkspaceSyncConfig::Remote(_)
                )
        })
    }

    pub(crate) fn preflight_save_draft(draft: &RequestDraft, cx: &App) -> SavePreflight {
        if crate::state::workspaces::is_read_only(cx) {
            return SavePreflight::ReadOnlyBlocked;
        }
        if Self::is_shared_workspace(cx) {
            let findings = getcat_core::crypto::leak_guard::scan_request_draft(draft);
            if !findings.is_empty() {
                return SavePreflight::LeakWarning(findings);
            }
        }
        SavePreflight::Allow
    }

    pub(crate) fn preflight_import_bundle(bundle: &ImportBundle, cx: &App) -> SavePreflight {
        if crate::state::workspaces::is_read_only(cx) {
            return SavePreflight::ReadOnlyBlocked;
        }
        if Self::is_shared_workspace(cx) {
            let mut findings = Vec::new();
            for req in &bundle.requests {
                findings.extend(getcat_core::crypto::leak_guard::scan_request_draft(
                    &req.draft,
                ));
            }
            for vars in bundle.folder_vars.values() {
                findings.extend(getcat_core::crypto::leak_guard::scan_shared_variables(vars));
            }
            if !findings.is_empty() {
                return SavePreflight::LeakWarning(findings);
            }
        }
        SavePreflight::Allow
    }

    fn open_leak_guard_dialog(
        findings: &[getcat_core::crypto::leak_guard::LeakFinding],
        window: &mut Window,
        cx: &mut App,
        on_replace_and_save: impl Fn(&mut Window, &mut App) + 'static,
        on_save_anyway: impl Fn(&mut Window, &mut App) + 'static,
    ) {
        if window.has_active_dialog(cx) {
            return;
        }
        let summary: String = findings
            .iter()
            .take(3)
            .map(|f| format!("{} ({})", f.location, f.preview))
            .collect::<Vec<_>>()
            .join(" · ");
        let on_replace = Rc::new(on_replace_and_save);
        let on_anyway = Rc::new(on_save_anyway);
        window.open_dialog(cx, move |dialog, _, _| {
            let summary = summary.clone();
            let on_replace = on_replace.clone();
            let on_anyway = on_anyway.clone();
            dialog
                .title(tr!("workspaces.leak_guard_title"))
                .child(
                    v_flex()
                        .gap_2()
                        .child(div().text_sm().child(tr!("workspaces.leak_guard_body")))
                        .child(div().text_xs().child(summary)),
                )
                .footer(
                    DialogFooter::new()
                        .w_full()
                        .justify_end()
                        .gap_2()
                        .child(
                            div().debug_selector(|| "leak-guard-cancel".into()).child(
                                Button::new("leak-guard-cancel")
                                    .ghost()
                                    .label(tr!("common.cancel"))
                                    .accessibility_label(tr!("common.cancel"))
                                    .on_click(|_, window, cx| window.close_dialog(cx)),
                            ),
                        )
                        .child(
                            div().debug_selector(|| "leak-guard-confirm".into()).child(
                                Button::new("leak-guard-confirm")
                                    .danger()
                                    .label(tr!("workspaces.leak_guard_save_anyway"))
                                    .accessibility_label(tr!("workspaces.leak_guard_save_anyway"))
                                    .on_click(move |_, window, cx| {
                                        window.close_dialog(cx);
                                        on_anyway(window, cx);
                                    }),
                            ),
                        )
                        .child(
                            div()
                                .debug_selector(|| "leak-guard-replace-and-save".into())
                                .child(
                                    Button::new("leak-guard-replace-and-save")
                                        .primary()
                                        .label(tr!("workspaces.leak_guard_replace_and_save"))
                                        .accessibility_label(tr!(
                                            "workspaces.leak_guard_replace_and_save"
                                        ))
                                        .on_click(move |_, window, cx| {
                                            window.close_dialog(cx);
                                            on_replace(window, cx);
                                        }),
                                ),
                        ),
                )
        });
    }

    fn notify_read_only_save_blocked(window: &mut Window, cx: &mut App) {
        if window.root::<gpui_kit::component::Root>().is_some() {
            window.push_notification(
                gpui_kit::component::notification::Notification::warning(tr!(
                    "workspaces.read_only_save_blocked"
                )),
                cx,
            );
        }
    }

    /// ⌘S / "保存"按钮：保存过的 Tab 直接覆盖；否则弹名字对话框。
    pub fn save_active(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let tab = self.active_tab();
        let draft = tab.read(cx).draft(cx);
        match Self::preflight_save_draft(&draft, cx) {
            SavePreflight::ReadOnlyBlocked => {
                Self::notify_read_only_save_blocked(window, cx);
                return;
            }
            SavePreflight::LeakWarning(findings) => {
                let weak_ws = cx.entity().downgrade();
                let tab_for_replace = tab.clone();
                let tab_for_anyway = tab.clone();
                let redacted =
                    getcat_core::crypto::leak_guard::redact_request_draft_to_placeholders(&draft);
                let weak_ws_replace = weak_ws.clone();
                Self::open_leak_guard_dialog(
                    &findings,
                    window,
                    cx,
                    move |window, cx| {
                        tab_for_replace.update(cx, |t, cx| t.load_draft(&redacted, window, cx));
                        if let Some(ws) = weak_ws_replace.upgrade() {
                            ws.update(cx, |ws, cx| match tab_for_replace.read(cx).saved_id {
                                Some(id) => ws.overwrite_saved(&tab_for_replace, id, cx),
                                None => ws.prompt_save_name(tab_for_replace.clone(), window, cx),
                            });
                        }
                    },
                    move |window, cx| {
                        if let Some(ws) = weak_ws.upgrade() {
                            ws.update(cx, |ws, cx| match tab_for_anyway.read(cx).saved_id {
                                Some(id) => ws.overwrite_saved(&tab_for_anyway, id, cx),
                                None => ws.prompt_save_name(tab_for_anyway.clone(), window, cx),
                            });
                        }
                    },
                );
                return;
            }
            SavePreflight::Allow => {}
        }
        match tab.read(cx).saved_id {
            Some(id) => self.overwrite_saved(&tab, id, cx),
            None => self.prompt_save_name(tab, window, cx),
        }
    }

    fn overwrite_saved(&mut self, tab: &Entity<RequestTab>, id: Ulid, cx: &mut Context<Self>) {
        if crate::state::workspaces::is_read_only(cx) {
            return;
        }
        let Some(existing) = self.saved.iter().find(|r| r.id == id).cloned() else {
            // 列表里已没有这条（文件被外部删除）：当作新保存
            let name = tab.read(cx).title(cx).to_string();
            self.finish_save(tab.clone(), name, None, cx);
            return;
        };
        let request = SavedRequest {
            draft: tab.read(cx).draft(cx),
            updated_at: now_ms(),
            ..existing
        };
        let name: SharedString = request.name.clone().into();
        let folder = request.folder;
        if !self.upsert_saved(request, cx) {
            return;
        }
        tab.update(cx, |t, cx| {
            t.saved_name = Some(name);
            t.saved_folder = folder;
            t.mark_clean(cx);
            t.save_draft_now(cx);
        });
        cx.notify();
    }

    /// 以给定名字保存为一条新请求（空名字回退为 Tab 标题）；返回新 id。
    /// `folder` 为 `None` 或指向不存在的文件夹时归为未归类。
    /// 对话框确认时该 Tab 可能已被关闭（草稿已删除）：此时不写任何文件，返回 `None`。
    pub(crate) fn finish_save(
        &mut self,
        tab: Entity<RequestTab>,
        name: String,
        folder: Option<Ulid>,
        cx: &mut Context<Self>,
    ) -> Option<Ulid> {
        if crate::state::workspaces::is_read_only(cx) || !self.tabs.contains(&tab) {
            return None;
        }
        let trimmed = name.trim();
        let name: String = if trimmed.is_empty() {
            tab.read(cx).title(cx).to_string()
        } else {
            trimmed.to_string()
        };
        let mut request = SavedRequest::new(name.clone(), tab.read(cx).draft(cx));
        request.folder = folder.filter(|f| collections::collections(cx).get(*f).is_some());
        let id = request.id;
        let folder = request.folder;
        if !self.upsert_saved(request, cx) {
            return None;
        }
        tab.update(cx, |t, cx| {
            t.saved_id = Some(id);
            t.saved_name = Some(name.into());
            t.pending_name = None;
            t.saved_folder = folder;
            t.history_origin = None;
            t.mark_clean(cx);
            t.save_draft_now(cx);
        });
        // 存进折叠着的文件夹时展开它，刚保存的请求要在侧栏里看得见
        self.reveal_saved(id, cx);
        cx.notify();
        Some(id)
    }

    /// 插入或替换列表项、保持排序，并写文件。返回是否接受保存。
    fn upsert_saved(&mut self, request: SavedRequest, cx: &mut App) -> bool {
        if crate::state::workspaces::is_read_only(cx) {
            return false;
        }
        let list = Rc::make_mut(&mut self.saved);
        match list.iter_mut().find(|r| r.id == request.id) {
            Some(slot) => *slot = request.clone(),
            None => list.push(request.clone()),
        }
        sort_saved(list);
        crate::state::var_lsp::sync_saved_requests(cx, &self.saved);
        self.rebuild_tree_rows(cx);
        crate::state::workspaces::suppress_watcher(cx);
        if let Some(store) = store(cx) {
            store.write_request(request);
        }
        true
    }

    /// 名字对话框：默认名取 Tab 标题；确定后 `finish_save`。
    /// 需要窗口根视图是 gpui_kit::component::Root（测试窗口没有，测试不走这里）。
    fn prompt_save_name(
        &mut self,
        tab: Entity<RequestTab>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // 已有对话框时不叠加第二个（Plan 3 决策 P3-3）。
        if window.has_active_dialog(cx) {
            return;
        }
        let default_name = save_dialog_default_name(&tab, cx);
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(tr!("dialog.save_request.name"))
                .default_value(default_name)
        });
        // 选项 = 「未归类」 + 全部文件夹（路径标签，先序） + 「新建文件夹…」（建在根上）
        let folder_opts = folder_tree::folder_options(collections::collections(cx));
        let mut folders: Vec<Ulid> = Vec::with_capacity(folder_opts.len());
        let mut options: Vec<String> = Vec::with_capacity(folder_opts.len() + 2);
        options.push(tr!("dialog.save_request.no_folder").to_string());
        for (id, label) in folder_opts {
            folders.push(id);
            options.push(label);
        }
        options.push(tr!("dialog.save_request.new_folder").to_string());
        let new_group_row = options.len() - 1;
        // 预选 Tab 当前所在的文件夹（从文件夹里的请求复制 / 重开而来时）
        let current = tab.read(cx).saved_folder;
        let preselect = folders
            .iter()
            .position(|id| Some(*id) == current)
            .map_or(0, |ix| ix + 1);
        let select =
            cx.new(|cx| SelectState::new(options, Some(IndexPath::new(preselect)), window, cx));
        let new_group_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr!("dialog.save_request.new_folder_name"))
        });
        let error: Entity<Option<SharedString>> = cx.new(|_| None);
        let weak = cx.entity().downgrade();
        let input_for_focus = input.clone();
        window.open_dialog(cx, move |dialog, _, _| {
            let input_for_content = input.clone();
            let input_for_ok = input.clone();
            let error_for_content = error.clone();
            let error_for_ok = error.clone();
            let select_for_content = select.clone();
            let select_for_ok = select.clone();
            let new_group_for_content = new_group_input.clone();
            let new_group_for_ok = new_group_input.clone();
            let folders = folders.clone();
            let tab = tab.clone();
            let weak = weak.clone();
            dialog
                .title(tr!("dialog.save_request.title"))
                .content(move |content, _, cx| {
                    let is_new = select_for_content
                        .read(cx)
                        .selected_index(cx)
                        .map(|ix| ix.row == new_group_row)
                        .unwrap_or(false);
                    content
                        .child(
                            Input::new(&input_for_content)
                                .aria_label(tr!("dialog.save_request.name")),
                        )
                        .child(
                            div()
                                .id("save-request-group")
                                .aria_label(tr!("dialog.save_request.folder_label"))
                                .child(Select::new(&select_for_content)),
                        )
                        .when(is_new, |c| {
                            c.child(
                                Input::new(&new_group_for_content)
                                    .aria_label(tr!("dialog.save_request.new_folder_name")),
                            )
                        })
                        .when(is_new, |c| {
                            c.when_some(error_for_content.read(cx).clone(), |c, msg| {
                                c.child(div().text_xs().text_color(cx.theme().danger).child(msg))
                            })
                        })
                })
                // `button_props` 的 ok_text/cancel_text 只被 AlertDialog 的自动 footer 消费；
                // 普通 Dialog 必须自己拼 footer，否则 window.open_dialog 只更新状态、画面上不出现按钮。
                .footer(
                    DialogFooter::new()
                        .child(
                            DialogClose::new().child(
                                Button::new("cancel-save")
                                    .outline()
                                    .label(tr!("common.cancel")),
                            ),
                        )
                        .child(
                            DialogAction::new()
                                .child(Button::new("ok-save").primary().label(tr!("common.save"))),
                        ),
                )
                .on_ok(move |_, _, cx| {
                    let name = input_for_ok.read(cx).value().to_string();
                    let row = select_for_ok
                        .read(cx)
                        .selected_index(cx)
                        .map(|ix| ix.row)
                        .unwrap_or(0);
                    let Some(ws) = weak.upgrade() else {
                        return true;
                    };
                    let result = ws.update(cx, |ws, cx| {
                        let folder = if row == 0 {
                            None
                        } else if row == new_group_row {
                            let new_name = new_group_for_ok.read(cx).value().to_string();
                            Some(ws.root_folder_for_save(&new_name, cx)?)
                        } else {
                            folders.get(row - 1).copied()
                        };
                        ws.finish_save(tab.clone(), name, folder, cx);
                        Ok(())
                    });
                    match result {
                        Ok(()) => true,
                        // 新文件夹名不合法：留在对话框里提示，而不是悄悄存成未归类
                        Err(e) => {
                            error_for_ok.update(cx, |msg, cx| {
                                *msg = Some(folder_error_text(e));
                                cx.notify();
                            });
                            false
                        }
                    }
                })
        });
        // Dialog 打开时会聚焦自身；把焦点交给名称输入框
        input_for_focus.update(cx, |s, cx| s.focus(window, cx));
    }

    /// 标题栏副标题及其是否来自 URL（用于长 URL 中间省略）。
    fn title_bar_subtitle_info(&self, cx: &App) -> (SharedString, bool) {
        if self.main_view == MainViewMode::WorkspaceOverview {
            return (tr!("workspaces.overview_title"), false);
        }
        let tab = self.active_tab();
        let t = tab.read(cx);
        (t.title(cx), t.is_url_derived_title(cx))
    }

    /// 标题栏副标题：在工作区概览页显示工作区名称或概览标题，其余时候显示当前 Tab 的标题。
    #[cfg(test)]
    pub(crate) fn title_bar_subtitle(&self, cx: &App) -> SharedString {
        self.title_bar_subtitle_info(cx).0
    }

    /// Top titlebar workspace switcher cluster (occluded from `WindowControlArea::Drag` so clicks
    /// work reliably on Windows, macOS, and Linux).
    fn render_titlebar_workspace_controls(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let h = crate::state::workspaces::handle(cx)?;
        let active = h.registry.active()?.clone();
        let entries = h.registry.workspaces.clone();
        let branch = h.git_branch.clone();
        let has_remote_sync = matches!(
            active.sync,
            getcat_core::workspace::WorkspaceSyncConfig::Remote(_)
        );
        let conflict_count = h.load_errors.iter().filter(|e| e.is_git_conflict).count();
        let policy_bad = matches!(
            h.policy_verification,
            getcat_core::workspace::PolicyVerification::Invalid(_)
        );
        let has_locked = crate::state::workspaces::has_locked_vaults(cx);
        let has_alert = conflict_count > 0 || policy_bad || has_locked;

        let dot_color = crate::ui::workspace_dialog::parse_hex_color(
            active
                .color
                .as_deref()
                .unwrap_or(getcat_core::workspace::WORKSPACE_COLORS[0]),
        );
        let tooltip_text = match &branch {
            Some(b) => format!("{} ({b})", active.name),
            None => active.name.clone(),
        };

        let ws_entity = cx.entity().downgrade();
        let ws_overview = ws_entity.clone();
        let ws_wizard = ws_entity.clone();
        let ws_manage = ws_entity.clone();
        let ws_sync = ws_entity.clone();

        Some(
            h_flex()
                .id("titlebar-workspace-controls")
                .flex_initial()
                .min_w_0()
                .max_w_full()
                .items_center()
                .gap_1()
                // BlockMouse stops hit_test before TitleBar's WindowControlArea::Drag hitbox
                // so Windows treats clicks here as HTCLIENT instead of HTCAPTION.
                .occlude()
                .on_mouse_down(MouseButton::Left, |_, window, cx| {
                    window.prevent_default();
                    cx.stop_propagation();
                })
                .child(
                    div()
                        .flex_initial()
                        .min_w_0()
                        .overflow_hidden()
                        .child(
                            Button::new("titlebar-workspace-switcher")
                                .debug_selector(|| "titlebar-workspace-switcher".into())
                                .min_w_0()
                                .max_w_full()
                                .ghost()
                                .xsmall()
                                .dropdown_caret(true)
                                .accessibility_label(tr!("workspaces.switcher_aria"))
                                .tooltip(tooltip_text)
                                .child(
                                    h_flex()
                                        .flex_initial()
                                        .items_center()
                                        .gap_1p5()
                                        .min_w_0()
                                        .overflow_hidden()
                                .child(
                                    div()
                                        .flex_none()
                                        .text_xs()
                                        .text_color(cx.theme().muted_foreground)
                                        .child(tr!("workspaces.switcher_prefix")),
                                )
                                .child(
                                    div()
                                        .size_2()
                                        .flex_none()
                                        .rounded_full()
                                        .bg(dot_color),
                                )
                                .child(
                                    div()
                                        .flex_initial()
                                        .min_w_0()
                                        .max_w(px(140.))
                                        .truncate()
                                        .text_xs()
                                        .font_weight(FontWeight::MEDIUM)
                                        .child(active.name.clone()),
                                )
                                .when(active.read_only, |row| {
                                    row.child(
                                        div()
                                            .text_xs()
                                            .text_color(cx.theme().muted_foreground)
                                            .child(format!(
                                                "· {}",
                                                tr!("workspaces.read_only_badge")
                                            )),
                                    )
                                }),
                        )
                        .dropdown_menu(move |menu, _, _| {
                            let mut menu = menu;
                            for entry in &entries {
                                let id = entry.local_state_id;
                                let name = entry.name.clone();
                                let is_cur = id == active.local_state_id;
                                let target_ws = ws_entity.clone();
                                menu = menu.item(
                                    PopupMenuItem::new(name).checked(is_cur).on_click(
                                        move |_, window, cx| {
                                            if let Some(ws) = target_ws.upgrade() {
                                                crate::state::workspaces::switch_to(
                                                    id, ws, window, cx,
                                                );
                                            }
                                        },
                                    ),
                                );
                            }
                            let overview_ws = ws_overview.clone();
                            let wizard_ws = ws_wizard.clone();
                            let manage_ws = ws_manage.clone();
                            menu.separator()
                                .item(PopupMenuItem::new(tr!("workspaces.overview_title")).on_click(
                                    move |_, _, cx| {
                                        if let Some(ws) = overview_ws.upgrade() {
                                            ws.update(cx, |ws, cx| ws.open_workspace_overview(cx));
                                        }
                                    },
                                ))
                                .item(PopupMenuItem::new(tr!("workspaces.new_or_open")).on_click(
                                    move |_, window, cx| {
                                        if let Some(ws) = wizard_ws.upgrade() {
                                            crate::ui::workspace_dialog::open_workspace_wizard_standalone(
                                                crate::ui::workspace_dialog::WizardMode::Create,
                                                ws.downgrade(),
                                                window,
                                                cx,
                                            );
                                        }
                                    },
                                ))
                                .item(PopupMenuItem::new(tr!("workspaces.manage")).on_click(
                                    move |_, window, cx| {
                                        if let Some(ws) = manage_ws.upgrade() {
                                            crate::ui::workspace_dialog::open_workspaces_dialog(
                                                ws,
                                                crate::ui::workspace_dialog::WorkspaceDialogTab::List,
                                                window,
                                                cx,
                                            );
                                        }
                                    },
                                ))
                        }),
                        ),
                )
                .when(self.active_git_workspace_dir(cx).is_some(), |row| {
                    row.child(div().w(px(1.)).h_3().flex_none().bg(cx.theme().border))
                        .child(self.render_titlebar_git_capsule(cx))
                })
                .when(has_remote_sync, |row| {
                    row.child(
                        Button::new("titlebar-ws-sync")
                            .flex_none()
                            .ghost()
                            .xsmall()
                            .icon(Icon::new(IconName::Redo2).size_3())
                            .accessibility_label(tr!("workspaces.sync_now"))
                            .tooltip(tr!("workspaces.sync_now"))
                            .on_click(move |_, window, cx| {
                                if let Some(ws) = ws_sync.upgrade() {
                                    crate::state::workspaces::trigger_remote_sync(ws, window, cx);
                                }
                            }),
                    )
                })
                .when(has_alert, |row| {
                    let color = if policy_bad {
                        cx.theme().danger
                    } else {
                        cx.theme().warning
                    };
                    let tip = if policy_bad {
                        tr!("workspaces.policy_tampered_short")
                    } else if conflict_count > 0 {
                        tr!("workspaces.git_conflict_banner", count = conflict_count)
                    } else {
                        tr!("workspaces.vaults_locked_short")
                    };
                    row.child(
                        Button::new("titlebar-ws-alert")
                            .flex_none()
                            .ghost()
                            .xsmall()
                            .icon(Icon::new(IconName::TriangleAlert).size_3().text_color(color))
                            .accessibility_label(tip.clone())
                            .tooltip(tip)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.open_workspace_overview(cx);
                            })),
                    )
                })
                .into_any_element(),
        )
    }

    /// Renders the inner slot placed inside `TitleBar::new().child(...)`.
    ///
    /// Uses `flex_1().flex_basis(px(0.)).min_w_0().overflow_hidden()` so Taffy reports a zero
    /// `min-content` width contribution to `gpui-component`'s `#bar` (which lacks `min_w_0()` and
    /// `overflow_hidden()`). An explicit absolute `flex_basis(px(0.))` is required because `flex_1()`
    /// uses `relative(0.)` (`0%`), which is indefinite during Taffy's `MinContent` pass and falls
    /// back to measuring children, pushing Windows/Linux `#window-controls` off-screen.
    pub(crate) fn render_title_bar_content(
        &self,
        left_cw: Pixels,
        right_cw: Pixels,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let ws_controls = self.render_titlebar_workspace_controls(cx);
        let (subtitle, subtitle_is_url) = self.title_bar_subtitle_info(cx);
        h_flex()
            .debug_selector(|| "titlebar-inner".into())
            .flex_1()
            .flex_basis(px(0.))
            .min_w_0()
            .h_full()
            .overflow_hidden()
            .items_center()
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .items_center()
                    .children(ws_controls),
            )
            .when(left_cw > px(0.), |h| h.child(div().w(left_cw).flex_none()))
            .child(
                h_flex()
                    .debug_selector(|| "titlebar-drag-title".into())
                    .flex_initial()
                    .min_w_0()
                    .max_w(relative(0.42))
                    .overflow_hidden()
                    .px_2()
                    .items_center()
                    .justify_center()
                    .gap_1p5()
                    .text_sm()
                    .child(
                        div()
                            .flex_none()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(cx.theme().foreground)
                            .child(APP_NAME),
                    )
                    .child(
                        div()
                            .flex_none()
                            .text_color(cx.theme().muted_foreground)
                            .child("·"),
                    )
                    .child(
                        // flex items default to min-width:auto and won't shrink below content width,
                        // so explicit min_w_0() is required for ellipsis truncation.
                        div()
                            .debug_selector(|| "titlebar-subtitle".into())
                            .flex_initial()
                            .min_w_0()
                            .max_w(px(460.))
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .map(|d| {
                                if subtitle_is_url {
                                    d.text_ellipsis_middle()
                                } else {
                                    d.text_ellipsis()
                                }
                            })
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(cx.theme().muted_foreground)
                            .child(subtitle),
                    ),
            )
            .child(div().flex_1().min_w_0())
            .when(right_cw > px(0.), |h| {
                h.child(div().w(right_cw).flex_none())
            })
    }

    /// Custom titlebar: interactive workspace switcher on the left, draggable `GetCat · subtitle`
    /// centered symmetrically in the window. Interactive controls sit inside an `.occlude()` wrapper
    /// so Windows `WM_NCHITTEST` routes them as `HTCLIENT` while keeping the rest of the bar
    /// draggable. Counterweight spacers match `TitleBar`'s actual left/right chrome insets (macOS
    /// traffic lights, Windows controls, and Linux CSD/SSD + dynamic button layout) so the title
    /// stays horizontally centered on every platform.
    fn render_title_bar(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (left_cw, right_cw) = compute_titlebar_counterweights(
            cfg!(target_os = "macos"),
            cfg!(target_os = "linux"),
            window.is_fullscreen(),
            window.rem_size(),
            matches!(window.window_decorations(), Decorations::Client { .. }),
            window.window_controls(),
            cx.button_layout(),
        );
        TitleBar::new()
            .bg(cx.theme().title_bar)
            .border_b_0()
            .child(self.render_title_bar_content(left_cw, right_cw, cx))
    }
}

/// Compute `(left_counterweight, right_counterweight)` spacers needed inside `TitleBar`'s `#bar`
/// slot so a centered title aligns with the window's horizontal midpoint across macOS, Windows,
/// and Linux (both server-side and client-side decorations with arbitrary button layouts).
fn compute_titlebar_counterweights(
    is_macos: bool,
    is_linux: bool,
    is_fullscreen: bool,
    rem_size: Pixels,
    is_client_decorated: bool,
    controls: WindowControls,
    button_layout: Option<WindowButtonLayout>,
) -> (Pixels, Pixels) {
    let mut left_inset = if is_macos { px(80.) } else { px(12.) };
    if is_fullscreen {
        left_inset += rem_size * 0.75;
    }

    let mut right_inset = px(0.);
    if !is_macos && (!is_linux || is_client_decorated) {
        let count_supported = |buttons: [Option<WindowButton>; MAX_BUTTONS_PER_SIDE]| {
            buttons
                .into_iter()
                .flatten()
                .filter(|b| match b {
                    WindowButton::Minimize => controls.minimize,
                    WindowButton::Maximize => controls.maximize,
                    WindowButton::Close => true,
                })
                .count() as f32
        };
        let default_right_layout = WindowButtonLayout {
            left: [None; MAX_BUTTONS_PER_SIDE],
            right: [
                Some(WindowButton::Minimize),
                Some(WindowButton::Maximize),
                Some(WindowButton::Close),
            ],
        };
        let layout = if is_linux {
            button_layout.unwrap_or(default_right_layout)
        } else {
            default_right_layout
        };
        if is_linux {
            left_inset += TITLE_BAR_HEIGHT * count_supported(layout.left);
        }
        right_inset += TITLE_BAR_HEIGHT * count_supported(layout.right);
    }

    if right_inset > left_inset {
        (right_inset - left_inset, px(0.))
    } else {
        (px(0.), left_inset - right_inset)
    }
}

/// 关闭 `closing` 后新的 active 下标；`len` 为关闭前的 Tab 数（≥ 2）。
/// 文件夹操作失败的原因。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FolderError {
    EmptyName,
    TooLong,
    NameTaken,
    Cycle,
    NotFound,
}

/// 用户输入的文件夹名：去首尾空白后不能为空、不超过 `MAX_FOLDER_NAME_LEN` 字节；超长时报错而不是静默截断。
fn checked_folder_name(name: &str) -> Result<String, FolderError> {
    normalize_folder_name(name).ok_or(if name.trim().is_empty() {
        FolderError::EmptyName
    } else {
        FolderError::TooLong
    })
}

fn folder_error_text(e: FolderError) -> SharedString {
    match e {
        FolderError::EmptyName => tr!("dialog.folder.error_empty"),
        FolderError::TooLong => tr!("dialog.folder.error_too_long"),
        FolderError::NameTaken => tr!("dialog.folder.error_taken"),
        FolderError::Cycle => tr!("dialog.folder.error_cycle"),
        FolderError::NotFound => tr!("dialog.folder.error_missing"),
    }
}

/// 删除文件夹时如何处理其中的内容。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeleteFolderMode {
    /// 子文件夹与请求上移到被删文件夹的父级。
    KeepContents,
    /// 连同全部子孙文件夹与其中的请求一起删除。
    DeleteContents,
}

/// 文件夹名对话框的用途。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FolderNameTarget {
    New { parent: Option<Ulid> },
    Rename { id: Ulid },
}

/// 新成员在某个父级下的排序键：排在现有同级之后。
/// 解析规范文本（不碰 App，可在后台线程跑）；必须仍是 OpenAPI / Swagger。
pub(crate) fn parse_spec(text: &str, spec: Option<&str>) -> Result<ImportBundle, SharedString> {
    let (format, fresh) = getcat_core::import::import_collection(text, spec)
        .map_err(|e| tr!("dialog.resync.parse_failed", error = e.to_string()))?;
    if format == ImportFormat::Postman {
        return Err(tr!("dialog.resync.not_openapi"));
    }
    Ok(fresh)
}

/// 读规范文件；失败信息带上路径，用户才知道去哪找。
pub(crate) fn read_spec(path: &str) -> Result<String, SharedString> {
    std::fs::read_to_string(path).map_err(|e| {
        tr!(
            "dialog.resync.missing",
            path = path.to_string(),
            error = e.to_string()
        )
    })
}

/// 文件名里不安全的字符换成 `_`；全被换掉时用 collection。
fn safe_file_stem(name: &str) -> String {
    let stem: String = name
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || matches!(c, '-' | '_' | ' ' | '.') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let stem = stem.trim().trim_matches('.').to_string();
    if stem.trim_matches('_').is_empty() {
        "collection".into()
    } else {
        stem
    }
}

/// 同步确认框的行：(是否小标题, 文本)。
fn resync_lines(plan: &SyncPlan) -> Vec<(bool, SharedString)> {
    let mut lines = Vec::new();
    if let Some(base) = &plan.base_url {
        lines.push((true, tr!("dialog.resync.base_url", url = base.clone())));
    }
    if !plan.added.is_empty() {
        lines.push((true, tr!("dialog.resync.added", count = plan.added.len())));
        for r in &plan.added {
            lines.push((
                false,
                format!("{} {}", r.draft.method.as_str(), r.name).into(),
            ));
        }
    }
    if !plan.changed.is_empty() {
        lines.push((
            true,
            tr!("dialog.resync.changed", count = plan.changed.len()),
        ));
        for c in &plan.changed {
            let detail: Vec<String> = c.diff.iter().map(|d| diff_text(d).to_string()).collect();
            lines.push((
                false,
                format!("{} — {}", c.merged.name, detail.join("; ")).into(),
            ));
        }
    }
    if !plan.removed.is_empty() {
        lines.push((
            true,
            tr!("dialog.resync.removed", count = plan.removed.len()),
        ));
        for (_, name) in &plan.removed {
            lines.push((false, name.clone().into()));
        }
    }
    lines
}

fn diff_text(d: &DiffLine) -> SharedString {
    match d {
        DiffLine::Method { from, to } => {
            tr!(
                "dialog.resync.diff_method",
                from = from.clone(),
                to = to.clone()
            )
        }
        DiffLine::Url { from, to } => {
            tr!(
                "dialog.resync.diff_url",
                from = from.clone(),
                to = to.clone()
            )
        }
        DiffLine::ParamAdded { place, key } => {
            let place = match place {
                ParamPlace::Query => tr!("dialog.resync.place_query"),
                ParamPlace::Header => tr!("dialog.resync.place_header"),
                ParamPlace::Path => tr!("dialog.resync.place_path"),
            };
            tr!("dialog.resync.diff_param", place = place, key = key.clone())
        }
        DiffLine::Body { from, to } => {
            tr!("dialog.resync.diff_body", from = *from, to = *to)
        }
    }
}

/// 只有「关闭」按钮的提示框。
fn info_dialog(title: SharedString, lines: Vec<SharedString>, window: &mut Window, cx: &mut App) {
    if window.has_active_dialog(cx) {
        return;
    }
    window.open_dialog(cx, move |dialog, _, _| {
        let lines = lines.clone();
        dialog
            .title(title.clone())
            .content(move |content, _, cx| {
                content.child(
                    v_flex()
                        .id("info-dialog-lines")
                        .max_h(px(360.))
                        .overflow_y_scroll()
                        .gap_0p5()
                        .children(lines.iter().map(|l| {
                            div()
                                .text_sm()
                                .text_color(cx.theme().muted_foreground)
                                .child(l.clone())
                        })),
                )
            })
            .footer(
                DialogFooter::new().child(
                    DialogClose::new().child(
                        Button::new("info-dialog-close")
                            .primary()
                            .label(tr!("common.done")),
                    ),
                ),
            )
    });
}

fn next_order(tree: &Collections, parent: Option<Ulid>) -> i64 {
    tree.children(parent)
        .iter()
        .map(|f| f.order + 1)
        .max()
        .unwrap_or(0)
}

/// 按 workspace.json 的 tab_order 排列草稿：顺序里没有文件的 id 跳过；没被提到的草稿按 id（即创建时间）追加。
/// 返回排好序的草稿与（仍然存在的）激活 Tab。
pub(crate) fn order_drafts(
    state: &WorkspaceState,
    mut drafts: Vec<TabDraft>,
) -> (Vec<TabDraft>, Option<TabId>) {
    drafts.sort_by_key(|d| d.id);
    let mut ordered = Vec::with_capacity(drafts.len());
    for id in &state.tab_order {
        if let Some(pos) = drafts.iter().position(|d| d.id == *id) {
            ordered.push(drafts.remove(pos));
        }
    }
    ordered.extend(drafts);
    let active = state
        .active
        .filter(|id| ordered.iter().any(|d| d.id == *id));
    (ordered, active)
}

/// 保存对话框的默认名：Tab 当前的标题——未保存时在标题行起过名就用那个名字，
/// 否则是 URL 末段。
pub(crate) fn save_dialog_default_name(tab: &Entity<RequestTab>, cx: &App) -> SharedString {
    tab.read(cx).title(cx)
}

/// 侧栏列表顺序：最近更新在前；同一毫秒内按 id 降序（id 含创建时间）。
pub(crate) fn sort_saved(list: &mut [SavedRequest]) {
    list.sort_by(|a, b| {
        b.updated_at
            .cmp(&a.updated_at)
            .then_with(|| b.id.cmp(&a.id))
    });
}

/// 把主题偏好应用到 gpui-component 的主题系统：System 跟随窗口外观，其余固定。
/// `window` 为 None 时只改全局主题（gpui-component 会刷新所有窗口）。
/// 目标模式已经生效时直接跳过，避免启动阶段重复触发 `Theme::change` 与全窗重绘。
pub(crate) fn apply_theme(pref: ThemePref, window: Option<&mut Window>, cx: &mut App) {
    let target = match pref {
        ThemePref::System => crate::accessibility::system_theme_mode(window.as_deref(), cx),
        ThemePref::Light => ThemeMode::Light,
        ThemePref::Dark => ThemeMode::Dark,
    };
    if cx.try_global::<Theme>().is_some_and(|t| t.mode == target) {
        return;
    }
    Theme::change(target, window, cx);
    crate::theme::apply_accessibility_to_theme(cx);
}

/// 右侧图标栏的功能入口与「生成代码」抽屉的开合。
impl Workspace {
    pub(crate) fn ensure_code_sheet(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<CodeSheet> {
        self.code_sheet
            .get_or_insert_with(|| cx.new(|cx| CodeSheet::new(window, cx)))
            .clone()
    }

    pub(crate) fn ensure_curl_sheet(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<CurlSheet> {
        if let Some(sheet) = &self.curl_sheet {
            return sheet.clone();
        }
        let sheet = cx.new(|cx| CurlSheet::new(window, cx));
        // The Import cURL footer button lives on the Workspace drawer shell; redraw it when
        // the sheet finishes parsing a command so its disabled state stays accurate.
        self._subs.push(cx.observe(&sheet, |this, _, cx| {
            if this.open_tool == Some(ToolSection::ImportCurl) {
                cx.notify();
            }
        }));
        self.curl_sheet = Some(sheet.clone());
        sheet
    }

    pub(crate) fn ensure_import_sheet(&mut self, cx: &mut Context<Self>) -> Entity<ImportSheet> {
        if let Some(sheet) = &self.import_sheet {
            return sheet.clone();
        }
        let sheet = cx.new(|_| ImportSheet::new());
        self._subs.push(cx.observe(&sheet, |this, _, cx| {
            if this.open_tool == Some(ToolSection::ImportCollection) {
                cx.notify();
            }
        }));
        self.import_sheet = Some(sheet.clone());
        sheet
    }

    pub(crate) fn ensure_variables_sheet(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<VariablesSheet> {
        self.variables_sheet
            .get_or_insert_with(|| cx.new(|cx| VariablesSheet::new(window, cx)))
            .clone()
    }

    pub(crate) fn ensure_folder_settings_sheet(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<FolderSettingsSheet> {
        self.folder_settings_sheet
            .get_or_insert_with(|| cx.new(|cx| FolderSettingsSheet::new(window, cx)))
            .clone()
    }

    pub(crate) fn ensure_global_headers_sheet(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<GlobalHeadersSheet> {
        self.global_headers_sheet
            .get_or_insert_with(|| cx.new(|cx| GlobalHeadersSheet::new(window, cx)))
            .clone()
    }

    pub(crate) fn ensure_cookies_sheet(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<CookiesSheet> {
        self.cookies_sheet
            .get_or_insert_with(|| cx.new(|cx| CookiesSheet::new(window, cx)))
            .clone()
    }

    pub(crate) fn ensure_compare_sheet(&mut self, cx: &mut Context<Self>) -> Entity<CompareSheet> {
        self.compare_sheet
            .get_or_insert_with(|| cx.new(|_| CompareSheet::new()))
            .clone()
    }

    pub(crate) fn ensure_runner_sheet(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<RunnerSheet> {
        if let Some(sheet) = &self.runner_sheet {
            return sheet.clone();
        }
        let sheet = cx.new(|cx| RunnerSheet::new(window, cx));
        self._subs.push(cx.subscribe_in(
            &sheet,
            window,
            |this, _, event: &RunnerSheetEvent, _, cx| match event {
                RunnerSheetEvent::SelectFolder(id) => this.select_runner_folder(*id, cx),
                RunnerSheetEvent::Start => this.start_runner(cx),
            },
        ));
        let runner_state = sheet.read(cx).state.clone();
        self._subs.push(cx.subscribe_in(
            &runner_state,
            window,
            |this, state, _: &crate::state::runner::RunFinished, window, cx| {
                if workspaces::is_switching(cx) {
                    return;
                }
                let Some(summary) = state.read(cx).summary.as_ref() else {
                    return;
                };
                if summary.cancelled {
                    return;
                }
                let passed = state.read(cx).passed_count();
                let failed = state.read(cx).failed_count();
                let weak = cx.entity().downgrade();
                let _ = this;
                crate::state::notifications::push_background_system::<RunnerFinishedNotification>(
                    "collection-runner",
                    tr!("notifications.runner_finished_title"),
                    tr!(
                        "notifications.runner_finished_body",
                        passed = passed.to_string(),
                        failed = failed.to_string()
                    ),
                    move |window, cx| {
                        if let Some(ws) = weak.upgrade() {
                            ws.update(cx, |ws, cx| {
                                ws.open_runner(None, window, cx);
                            });
                        }
                    },
                    window,
                    cx,
                );
            },
        ));
        self._subs
            .push(cx.observe(&runner_state, |this, state, cx| {
                let is_running = state.read(cx).is_running();
                let transitioned = is_running != this.runner_was_running;
                this.runner_was_running = is_running;
                if transitioned {
                    this.sync_activity_ticker(cx);
                }
                if transitioned
                    || (!this.sidebar_collapsed && this.sidebar_section == SidebarSection::History)
                {
                    cx.notify();
                }
            }));
        self.runner_sheet = Some(sheet.clone());
        sheet
    }

    pub(crate) fn ensure_model_compare_sheet(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<ModelCompareSheet> {
        self.model_compare_sheet
            .get_or_insert_with(|| cx.new(|cx| ModelCompareSheet::new(window, cx)))
            .clone()
    }

    pub(crate) fn ensure_mock_proxy_sheet(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<MockProxySheet> {
        if let Some(sheet) = &self.mock_proxy_sheet {
            return sheet.clone();
        }
        let sheet = cx.new(|cx| MockProxySheet::new(window, cx));
        self._subs.push(cx.subscribe_in(
            &sheet,
            window,
            |this, sheet, event: &MockProxySheetEvent, window, cx| match event {
                MockProxySheetEvent::StartMock => {
                    let saved = this.saved.clone();
                    sheet.update(cx, |s, cx| s.start_mock(&saved, cx));
                }
                MockProxySheetEvent::OpenCapturedDraft(draft) => {
                    this.open_captured_draft(draft.clone(), window, cx);
                }
                MockProxySheetEvent::SaveCapturedDraft { id, name, draft } => {
                    this.request_save_captured_draft(
                        sheet.clone(),
                        *id,
                        name.clone(),
                        draft.clone(),
                        window,
                        cx,
                    );
                }
            },
        ));
        self._subs.push(cx.observe(&sheet, |_, _, cx| cx.notify()));
        self.mock_proxy_sheet = Some(sheet.clone());
        sheet
    }

    pub fn open_mock_proxy_sheet(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let sheet = self.ensure_mock_proxy_sheet(window, cx);
        sheet.update(cx, |s, cx| s.refresh_folders(window, cx));
        self.show_tool_drawer(ToolSection::MockProxy, window, cx);
    }

    /// Opens a captured proxy HTTP request in a new unsaved tab.
    pub fn open_captured_draft(
        &mut self,
        draft: RequestDraft,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.main_view = MainViewMode::Requests;
        self.open_tab_with_draft(
            &draft,
            |t, _, _| {
                t.saved_id = None;
                t.dirty = true;
            },
            window,
            cx,
        );
    }

    /// Runs the unified pre-save guard (read-only + Leak Guard) for a captured proxy request and
    /// marks `exchange_id` as saved on `sheet` only after the workspace actually accepts the save.
    pub(crate) fn request_save_captured_draft(
        &mut self,
        sheet: Entity<MockProxySheet>,
        exchange_id: Ulid,
        name: String,
        draft: RequestDraft,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match Self::preflight_save_draft(&draft, cx) {
            SavePreflight::ReadOnlyBlocked => {
                Self::notify_read_only_save_blocked(window, cx);
            }
            SavePreflight::LeakWarning(findings) => {
                let weak_ws = cx.entity().downgrade();
                let sheet_replace = sheet.clone();
                let sheet_anyway = sheet;
                let name_replace = name.clone();
                let redacted =
                    getcat_core::crypto::leak_guard::redact_request_draft_to_placeholders(&draft);
                let weak_ws_replace = weak_ws.clone();
                Self::open_leak_guard_dialog(
                    &findings,
                    window,
                    cx,
                    move |_, cx| {
                        if let Some(ws) = weak_ws_replace.upgrade() {
                            let saved = ws.update(cx, |ws, cx| {
                                ws.save_captured_draft(name_replace.clone(), redacted.clone(), cx)
                            });
                            if saved.is_some() {
                                sheet_replace
                                    .update(cx, |s, cx| s.mark_captured_saved(exchange_id, cx));
                            }
                        }
                    },
                    move |_, cx| {
                        if let Some(ws) = weak_ws.upgrade() {
                            let saved = ws.update(cx, |ws, cx| {
                                ws.save_captured_draft(name.clone(), draft.clone(), cx)
                            });
                            if saved.is_some() {
                                sheet_anyway
                                    .update(cx, |s, cx| s.mark_captured_saved(exchange_id, cx));
                            }
                        }
                    },
                );
            }
            SavePreflight::Allow => {
                if self.save_captured_draft(name, draft, cx).is_some() {
                    sheet.update(cx, |s, cx| s.mark_captured_saved(exchange_id, cx));
                }
            }
        }
    }

    /// Saves a captured proxy HTTP request directly into the workspace's saved collection.
    pub fn save_captured_draft(
        &mut self,
        name: String,
        draft: RequestDraft,
        cx: &mut Context<Self>,
    ) -> Option<Ulid> {
        if crate::state::workspaces::is_read_only(cx) {
            return None;
        }
        let now = now_ms();
        let id = Ulid::generate();
        let req = SavedRequest {
            id,
            name,
            folder: None,
            group: None,
            source: None,
            draft,
            examples: Vec::new(),
            created_at: now,
            updated_at: now,
        };
        if !self.upsert_saved(req, cx) {
            return None;
        }
        self.reveal_saved(id, cx);
        cx.notify();
        Some(id)
    }

    /// Returns the shared workspace directory if the active workspace is an external Git-backed folder
    /// (excluding S3/WebDAV remote-synced workspaces, while still supporting external folders whose
    /// `sync` config is `None` because `.git` was initialized or attached separately).
    pub(crate) fn active_git_workspace_dir(&self, cx: &App) -> Option<PathBuf> {
        let h = workspaces::handle(cx)?;
        let active = h.registry.active()?;
        if !matches!(active.storage, WorkspaceStorage::External { .. }) {
            return None;
        }
        if matches!(active.sync, WorkspaceSyncConfig::Remote(_)) {
            return None;
        }
        h.git_branch.as_ref()?;
        Some(active.layout(&h.app_root).shared_root().to_path_buf())
    }

    pub(crate) fn clear_overview_git_feedback(&mut self, cx: &mut Context<Self>) {
        if self.overview_git.feedback.take().is_some() {
            cx.notify();
        }
    }

    pub(crate) fn dismiss_active_quick_git_popover(&self, window: &mut Window, cx: &mut App) {
        if let Some(weak) = self.overview_git.active_quick_popover.borrow().clone()
            && let Some(popover) = weak.upgrade()
        {
            popover.update(cx, |s, cx| s.dismiss(window, cx));
        }
    }

    pub(crate) fn sync_remote_origin_input_if_needed(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.overview_git.remote_origin_needs_sync {
            return;
        }
        self.overview_git.remote_origin_needs_sync = false;
        let current_val = self
            .overview_git
            .remote_origin_input
            .read(cx)
            .value()
            .trim()
            .to_string();
        let prev_synced = self
            .overview_git
            .synced_remote_origin
            .as_deref()
            .unwrap_or("");
        let next_origin = self
            .overview_git
            .inspection
            .as_ref()
            .and_then(|i| i.remote_origin.clone());
        // Never overwrite an active unsaved user edit.
        if current_val.is_empty() || current_val == prev_synced {
            let val = next_origin.clone().unwrap_or_default();
            if current_val != val {
                self.overview_git
                    .remote_origin_input
                    .update(cx, |s, cx| s.set_value(val, window, cx));
            }
            self.overview_git.synced_remote_origin = next_origin;
        }
    }

    /// Asynchronously fetches Git status, directory inspection, branches, and commit graph for
    /// the active Git-backed workspace using GPUI's background pool.
    pub(crate) fn refresh_overview_git_status(&mut self, cx: &mut Context<Self>) {
        let Some(dir) = self.active_git_workspace_dir(cx) else {
            self.overview_git.workspace_dir = None;
            self.overview_git.status = None;
            self.overview_git.inspection = None;
            self.overview_git.in_progress_op = GitInProgressOp::None;
            self.overview_git.rebase_in_progress = false;
            self.overview_git.branches.clear();
            self.overview_git.commits = Rc::new(Vec::new());
            self.overview_git.busy = None;
            self.overview_git.pending_refresh = false;
            cx.notify();
            return;
        };
        if self.overview_git.busy.is_some() {
            self.overview_git.pending_refresh = true;
            return;
        }
        self.overview_git.pending_refresh = false;
        let cols = collections::collections(cx).clone();
        let saved = (*self.saved).clone();
        let sets = variables::variables(cx).clone();
        let scope_only = self.overview_git.graph_scope_only;
        let pending_store = store(cx).cloned();
        self.overview_git.workspace_dir = Some(dir.clone());
        self.overview_git.busy = Some(GitBusyOp::Refreshing);
        cx.notify();

        let dir_for_task = dir.clone();
        let bg = cx.background_spawn(async move {
            if let Some(st) = pending_store {
                let _ = st.flush();
            }
            let insp = inspect_git_dir(&dir_for_task);
            let status = git_status_detailed(&dir_for_task, &cols, &saved, &sets)?;
            let branches = git_list_branches(&dir_for_task).unwrap_or_default();
            let commits = git_log_graph(&dir_for_task, 200, scope_only).unwrap_or_default();
            Ok::<_, GitOpError>((insp, status, branches, commits))
        });
        self.overview_git.task = Some(cx.spawn(async move |this, cx| {
            let outcome = bg.await;
            let _ = this.update(cx, |ws, cx| {
                ws.overview_git.busy = None;
                ws.overview_git.task = None;
                if ws.overview_git.workspace_dir.as_ref() != Some(&dir) {
                    return;
                }
                match outcome {
                    Ok((insp, status, branches, commits)) => {
                        workspaces::update_active_git_branch(Some(status.branch.clone()), cx);
                        if insp.remote_origin != ws.overview_git.synced_remote_origin {
                            ws.overview_git.remote_origin_needs_sync = true;
                        }
                        let in_progress_op = status.in_progress_op;
                        ws.overview_git.inspection = Some(insp);
                        ws.overview_git.in_progress_op = in_progress_op;
                        ws.overview_git.rebase_in_progress =
                            in_progress_op == GitInProgressOp::Rebase;
                        ws.overview_git.branches = branches;
                        ws.overview_git.commits = Rc::new(commits);

                        // Keep selection valid or auto-select the first available change/commit.
                        let next_sel = match ws.overview_git.selected_item.clone() {
                            Some(SelectedGitItem::Change(ref path))
                                if status.entries.iter().any(|e| &e.rel_path == path) =>
                            {
                                Some(SelectedGitItem::Change(path.clone()))
                            }
                            Some(SelectedGitItem::Commit(ref sha))
                                if ws.overview_git.commits.iter().any(|c| &c.sha == sha) =>
                            {
                                Some(SelectedGitItem::Commit(sha.clone()))
                            }
                            _ => status
                                .entries
                                .first()
                                .map(|e| SelectedGitItem::Change(e.rel_path.clone()))
                                .or_else(|| {
                                    ws.overview_git
                                        .commits
                                        .first()
                                        .map(|c| SelectedGitItem::Commit(c.sha.clone()))
                                }),
                        };
                        let first_kind = next_sel.as_ref().and_then(|sel| match sel {
                            SelectedGitItem::Change(p) => status
                                .entries
                                .iter()
                                .find(|e| &e.rel_path == p)
                                .map(|e| e.kind),
                            SelectedGitItem::Commit(_) => None,
                        });
                        ws.overview_git.status = Some(status);
                        ws.overview_git.selected_item = next_sel.clone();
                        match next_sel {
                            Some(SelectedGitItem::Change(rel)) => {
                                ws.load_git_entity_diff(
                                    rel,
                                    first_kind.unwrap_or(GitChangeKind::Modified),
                                    cx,
                                );
                            }
                            Some(SelectedGitItem::Commit(sha)) => {
                                ws.load_git_commit_detail(sha, cx);
                            }
                            None => {
                                ws.overview_git.entity_diff = None;
                                ws.overview_git.entity_diff_error = None;
                                ws.overview_git.commit_detail = None;
                                ws.overview_git.commit_detail_error = None;
                            }
                        }
                    }
                    Err(err) => {
                        ws.overview_git.feedback = Some(Err(format_git_error(&err)));
                    }
                }
                if ws.overview_git.pending_refresh {
                    ws.refresh_overview_git_status(cx);
                } else {
                    cx.notify();
                }
            });
        }));
    }

    pub(crate) fn git_fetch_and_refresh(&mut self, cx: &mut Context<Self>) {
        let Some(dir) = self.active_git_workspace_dir(cx) else {
            return;
        };
        if self.overview_git.busy.is_some() {
            return;
        }
        let pending_store = store(cx).cloned();
        self.overview_git.busy = Some(GitBusyOp::Refreshing);
        self.overview_git.feedback = None;
        cx.notify();
        let bg = cx.background_spawn(async move {
            if let Some(st) = pending_store {
                let _ = st.flush();
            }
            git_fetch(&dir)
        });
        self.overview_git.task = Some(cx.spawn(async move |this, cx| {
            let outcome = bg.await;
            let _ = this.update(cx, |ws, cx| {
                ws.overview_git.busy = None;
                ws.overview_git.task = None;
                match outcome {
                    Ok(true) => {
                        ws.overview_git.feedback =
                            Some(Ok(tr!("git_workspace_ui.feedback_fetched")));
                    }
                    Ok(false) => {
                        ws.overview_git.feedback =
                            Some(Ok(tr!("git_workspace_ui.feedback_no_remote_fetch")));
                    }
                    Err(err) => {
                        ws.overview_git.feedback = Some(Err(format_git_error(&err)));
                    }
                }
                ws.refresh_overview_git_status(cx);
            });
        }));
    }

    pub(crate) fn git_fetch_and_refresh_in(
        &mut self,
        open_drawer_on_error: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(dir) = self.active_git_workspace_dir(cx) else {
            return;
        };
        if self.overview_git.busy.is_some() {
            return;
        }
        let pending_store = store(cx).cloned();
        self.overview_git.busy = Some(GitBusyOp::Refreshing);
        self.overview_git.feedback = None;
        cx.notify();
        let bg = cx.background_spawn(async move {
            if let Some(st) = pending_store {
                let _ = st.flush();
            }
            git_fetch(&dir)
        });
        self.overview_git.task = Some(cx.spawn_in(window, async move |this, cx| {
            let outcome = bg.await;
            let _ = this.update_in(cx, |ws, window, cx| {
                ws.overview_git.busy = None;
                ws.overview_git.task = None;
                match outcome {
                    Ok(true) => {
                        ws.overview_git.feedback =
                            Some(Ok(tr!("git_workspace_ui.feedback_fetched")));
                    }
                    Ok(false) => {
                        ws.overview_git.feedback =
                            Some(Ok(tr!("git_workspace_ui.feedback_no_remote_fetch")));
                    }
                    Err(err) => {
                        ws.overview_git.feedback = Some(Err(format_git_error(&err)));
                        if open_drawer_on_error {
                            ws.dismiss_active_quick_git_popover(window, cx);
                            ws.open_git_drawer(Some(GitDrawerTab::Changes), window, cx);
                            return;
                        }
                    }
                }
                ws.refresh_overview_git_status(cx);
            });
        }));
    }

    /// Commits changes from either the drawer input or the TitleBar quick popover input,
    /// optionally pushing immediately after a successful commit.
    pub(crate) fn git_commit_with_options(
        &mut self,
        use_quick_input: bool,
        and_push: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        enum CommitOutcome {
            CommitFailed(GitOpError),
            CommittedOnly(String),
            CommittedAndPushed(String, String),
            CommittedPushFailed(String, GitOpError),
        }

        let Some(dir) = self.active_git_workspace_dir(cx) else {
            return;
        };
        if self.overview_git.busy.is_some() || workspaces::is_read_only(cx) {
            return;
        }
        let input_entity = if use_quick_input {
            self.overview_git.quick_commit_input.clone()
        } else {
            self.overview_git.commit_input.clone()
        };
        let msg = input_entity.read(cx).value().to_string();
        if msg.trim().is_empty() {
            self.overview_git.feedback = Some(Err(tr!("collab_tools_ui.git.empty_commit_message")));
            cx.notify();
            return;
        }
        let ws_name = workspaces::active_workspace_name(cx)
            .unwrap_or("Workspace")
            .to_string();
        let cols = collections::collections(cx).clone();
        let saved = (*self.saved).clone();
        let pending_store = store(cx).cloned();
        workspaces::suppress_watcher(cx);
        self.overview_git.busy = Some(GitBusyOp::Committing);
        self.overview_git.feedback = None;
        cx.notify();

        let dir_for_task = dir.clone();
        let bg = cx.background_spawn(async move {
            if let Some(st) = pending_store {
                let _ = st.flush();
            }
            let sha = match git_commit_workspace(&dir_for_task, &ws_name, &cols, &saved, &msg) {
                Ok(sha) => sha,
                Err(err) => return CommitOutcome::CommitFailed(err),
            };
            if and_push {
                match git_push(&dir_for_task) {
                    Ok(push_msg) => CommitOutcome::CommittedAndPushed(sha, push_msg),
                    Err(push_err) => CommitOutcome::CommittedPushFailed(sha, push_err),
                }
            } else {
                CommitOutcome::CommittedOnly(sha)
            }
        });
        self.overview_git.task = Some(cx.spawn_in(window, async move |this, cx| {
            let outcome = bg.await;
            let _ = this.update_in(cx, |ws, window, cx| {
                workspaces::suppress_watcher(cx);
                ws.overview_git.busy = None;
                ws.overview_git.task = None;
                match outcome {
                    CommitOutcome::CommittedOnly(sha) => {
                        input_entity.update(cx, |input, cx| input.set_value("", window, cx));
                        if use_quick_input {
                            ws.dismiss_active_quick_git_popover(window, cx);
                        }
                        ws.overview_git.feedback =
                            Some(Ok(tr!("collab_tools_ui.git.committed", sha = sha)));
                        ws.refresh_overview_git_status(cx);
                    }
                    CommitOutcome::CommittedAndPushed(sha, push_summary) => {
                        input_entity.update(cx, |input, cx| input.set_value("", window, cx));
                        if use_quick_input {
                            ws.dismiss_active_quick_git_popover(window, cx);
                        }
                        let push_line: SharedString = push_summary
                            .lines()
                            .find(|l| !l.trim().is_empty())
                            .map(|l| l.to_string().into())
                            .unwrap_or_else(|| tr!("git_workspace_ui.feedback_pushed"));
                        let msg = format!(
                            "{} · {push_line}",
                            tr!("collab_tools_ui.git.committed", sha = sha)
                        )
                        .into();
                        ws.overview_git.feedback = Some(Ok(msg));
                        ws.refresh_overview_git_status(cx);
                    }
                    CommitOutcome::CommittedPushFailed(sha, push_err) => {
                        // Commit succeeded locally: clear input so user doesn't double-commit,
                        // and explain both the new commit SHA and why push failed.
                        input_entity.update(cx, |input, cx| input.set_value("", window, cx));
                        let err_text = format_git_error(&push_err);
                        ws.overview_git.feedback = Some(Err(tr!(
                            "git_workspace_ui.feedback_committed_push_failed",
                            sha = sha,
                            error = err_text
                        )));
                        if use_quick_input {
                            ws.dismiss_active_quick_git_popover(window, cx);
                            ws.open_git_drawer(Some(GitDrawerTab::Changes), window, cx);
                            return;
                        }
                        ws.refresh_overview_git_status(cx);
                    }
                    CommitOutcome::CommitFailed(err) => {
                        ws.overview_git.feedback = Some(Err(format_git_error(&err)));
                        if use_quick_input {
                            ws.dismiss_active_quick_git_popover(window, cx);
                            ws.open_git_drawer(Some(GitDrawerTab::Changes), window, cx);
                            return;
                        }
                        ws.refresh_overview_git_status(cx);
                    }
                }
            });
        }));
    }

    pub(crate) fn git_auto_fill_commit_message(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(entries) = self.overview_git.status.as_ref().map(|s| &s.entries) else {
            return;
        };
        let suggested = suggest_commit_message(entries);
        if !suggested.is_empty() {
            self.overview_git
                .commit_input
                .update(cx, |input, cx| input.set_value(suggested, window, cx));
            cx.notify();
        }
    }

    /// Runs `git pull --rebase --autostash` asynchronously and refreshes Git status & workspace files.
    pub(crate) fn git_pull_overview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.git_pull_with_options(false, window, cx);
    }

    pub(crate) fn git_pull_with_options(
        &mut self,
        open_drawer_on_error: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(dir) = self.active_git_workspace_dir(cx) else {
            return;
        };
        if self.overview_git.busy.is_some() || workspaces::is_read_only(cx) {
            return;
        }
        let pending_store = store(cx).cloned();
        let reload_target = workspaces::prepare_shared_reload(cx);
        workspaces::suppress_watcher(cx);
        self.overview_git.busy = Some(GitBusyOp::Pulling);
        self.overview_git.feedback = None;
        cx.notify();

        let dir_for_task = dir.clone();
        let bg = cx.background_spawn(async move {
            if let Some(st) = pending_store {
                let _ = st.flush();
            }
            let outcome = git_pull_rebase(&dir_for_task);
            let reload = reload_target.map(workspaces::load_shared_reload_bg);
            (outcome, reload)
        });
        self.overview_git.task = Some(cx.spawn_in(window, async move |this, cx| {
            let (outcome, reload) = bg.await;
            let _ = this.update_in(cx, |ws, window, cx| {
                workspaces::suppress_watcher(cx);
                ws.overview_git.busy = None;
                ws.overview_git.task = None;
                if let Some(data) = reload {
                    workspaces::apply_git_reload_in_place(data, ws, window, cx);
                }
                match outcome {
                    Ok(output) => {
                        let summary: SharedString = output
                            .lines()
                            .find(|l| !l.trim().is_empty())
                            .map(|l| l.to_string().into())
                            .unwrap_or_else(|| tr!("git_workspace_ui.feedback_up_to_date"));
                        ws.overview_git.feedback = Some(Ok(summary));
                        ws.refresh_overview_git_status(cx);
                    }
                    Err(err) => {
                        ws.overview_git.feedback = Some(Err(format_git_error(&err)));
                        if open_drawer_on_error {
                            ws.dismiss_active_quick_git_popover(window, cx);
                            ws.open_git_drawer(Some(GitDrawerTab::Changes), window, cx);
                            return;
                        }
                        ws.refresh_overview_git_status(cx);
                    }
                }
            });
        }));
    }

    /// Runs pull-rebase followed by push when the branch has both incoming and outgoing commits.
    pub(crate) fn git_sync_overview(
        &mut self,
        open_drawer_on_error: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        enum SyncOutcome {
            Synced,
            PullFailed(GitOpError),
            PulledPushFailed(GitOpError),
        }

        let Some(dir) = self.active_git_workspace_dir(cx) else {
            return;
        };
        if self.overview_git.busy.is_some() || workspaces::is_read_only(cx) {
            return;
        }
        let pending_store = store(cx).cloned();
        let reload_target = workspaces::prepare_shared_reload(cx);
        workspaces::suppress_watcher(cx);
        self.overview_git.busy = Some(GitBusyOp::Pulling);
        self.overview_git.feedback = None;
        cx.notify();

        let dir_for_task = dir.clone();
        let bg = cx.background_spawn(async move {
            if let Some(st) = pending_store {
                let _ = st.flush();
            }
            let outcome = match git_pull_rebase(&dir_for_task) {
                Ok(_) => match git_push(&dir_for_task) {
                    Ok(_) => SyncOutcome::Synced,
                    Err(push_err) => SyncOutcome::PulledPushFailed(push_err),
                },
                Err(pull_err) => SyncOutcome::PullFailed(pull_err),
            };
            let reload = reload_target.map(workspaces::load_shared_reload_bg);
            (outcome, reload)
        });
        self.overview_git.task = Some(cx.spawn_in(window, async move |this, cx| {
            let (outcome, reload) = bg.await;
            let _ = this.update_in(cx, |ws, window, cx| {
                workspaces::suppress_watcher(cx);
                ws.overview_git.busy = None;
                ws.overview_git.task = None;
                if let Some(data) = reload {
                    workspaces::apply_git_reload_in_place(data, ws, window, cx);
                }
                match outcome {
                    SyncOutcome::Synced => {
                        ws.overview_git.feedback =
                            Some(Ok(tr!("git_workspace_ui.feedback_synced")));
                        ws.refresh_overview_git_status(cx);
                    }
                    SyncOutcome::PulledPushFailed(push_err) => {
                        let err_text = format_git_error(&push_err);
                        ws.overview_git.feedback = Some(Err(tr!(
                            "git_workspace_ui.feedback_pulled_push_failed",
                            error = err_text
                        )));
                        if open_drawer_on_error {
                            ws.dismiss_active_quick_git_popover(window, cx);
                            ws.open_git_drawer(Some(GitDrawerTab::Changes), window, cx);
                            return;
                        }
                        ws.refresh_overview_git_status(cx);
                    }
                    SyncOutcome::PullFailed(pull_err) => {
                        ws.overview_git.feedback = Some(Err(format_git_error(&pull_err)));
                        if open_drawer_on_error {
                            ws.dismiss_active_quick_git_popover(window, cx);
                            ws.open_git_drawer(Some(GitDrawerTab::Changes), window, cx);
                            return;
                        }
                        ws.refresh_overview_git_status(cx);
                    }
                }
            });
        }));
    }

    /// Runs `git push` asynchronously and refreshes Git status.
    pub(crate) fn git_push_overview(&mut self, cx: &mut Context<Self>) {
        let Some(dir) = self.active_git_workspace_dir(cx) else {
            return;
        };
        if self.overview_git.busy.is_some() || workspaces::is_read_only(cx) {
            return;
        }
        let pending_store = store(cx).cloned();
        self.overview_git.busy = Some(GitBusyOp::Pushing);
        self.overview_git.feedback = None;
        cx.notify();

        let dir_for_task = dir.clone();
        let bg = cx.background_spawn(async move {
            if let Some(st) = pending_store {
                let _ = st.flush();
            }
            git_push(&dir_for_task)
        });
        self.overview_git.task = Some(cx.spawn(async move |this, cx| {
            let outcome = bg.await;
            let _ = this.update(cx, |ws, cx| {
                ws.overview_git.busy = None;
                ws.overview_git.task = None;
                match outcome {
                    Ok(output) => {
                        let summary: SharedString = output
                            .lines()
                            .find(|l| !l.trim().is_empty())
                            .map(|l| l.to_string().into())
                            .unwrap_or_else(|| tr!("git_workspace_ui.feedback_pushed"));
                        ws.overview_git.feedback = Some(Ok(summary));
                        ws.refresh_overview_git_status(cx);
                    }
                    Err(err) => {
                        ws.overview_git.feedback = Some(Err(format_git_error(&err)));
                        if ws.overview_git.pending_refresh {
                            ws.refresh_overview_git_status(cx);
                        } else {
                            cx.notify();
                        }
                    }
                }
            });
        }));
    }

    pub(crate) fn git_push_in(
        &mut self,
        open_drawer_on_error: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(dir) = self.active_git_workspace_dir(cx) else {
            return;
        };
        if self.overview_git.busy.is_some() || workspaces::is_read_only(cx) {
            return;
        }
        let pending_store = store(cx).cloned();
        self.overview_git.busy = Some(GitBusyOp::Pushing);
        self.overview_git.feedback = None;
        cx.notify();

        let dir_for_task = dir.clone();
        let bg = cx.background_spawn(async move {
            if let Some(st) = pending_store {
                let _ = st.flush();
            }
            git_push(&dir_for_task)
        });
        self.overview_git.task = Some(cx.spawn_in(window, async move |this, cx| {
            let outcome = bg.await;
            let _ = this.update_in(cx, |ws, window, cx| {
                ws.overview_git.busy = None;
                ws.overview_git.task = None;
                match outcome {
                    Ok(output) => {
                        let summary: SharedString = output
                            .lines()
                            .find(|l| !l.trim().is_empty())
                            .map(|l| l.to_string().into())
                            .unwrap_or_else(|| tr!("git_workspace_ui.feedback_pushed"));
                        ws.overview_git.feedback = Some(Ok(summary));
                        ws.refresh_overview_git_status(cx);
                    }
                    Err(err) => {
                        ws.overview_git.feedback = Some(Err(format_git_error(&err)));
                        if open_drawer_on_error {
                            ws.dismiss_active_quick_git_popover(window, cx);
                            ws.open_git_drawer(Some(GitDrawerTab::Changes), window, cx);
                            return;
                        }
                        if ws.overview_git.pending_refresh {
                            ws.refresh_overview_git_status(cx);
                        } else {
                            cx.notify();
                        }
                    }
                }
            });
        }));
    }

    pub(crate) fn git_checkout_branch_action(
        &mut self,
        branch: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.git_checkout_branch_with_options(branch, false, window, cx);
    }

    pub(crate) fn git_checkout_branch_with_options(
        &mut self,
        branch: String,
        open_drawer_on_error: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(dir) = self.active_git_workspace_dir(cx) else {
            return;
        };
        if self.overview_git.busy.is_some() || workspaces::is_read_only(cx) {
            return;
        }
        let pending_store = store(cx).cloned();
        let reload_target = workspaces::prepare_shared_reload(cx);
        workspaces::suppress_watcher(cx);
        self.overview_git.busy = Some(GitBusyOp::CheckingOut);
        self.overview_git.feedback = None;
        cx.notify();

        let branch_for_task = branch.clone();
        let bg = cx.background_spawn(async move {
            if let Some(st) = pending_store {
                let _ = st.flush();
            }
            let outcome = git_checkout_branch(&dir, &branch_for_task);
            let reload = reload_target.map(workspaces::load_shared_reload_bg);
            (outcome, reload)
        });
        self.overview_git.task = Some(cx.spawn_in(window, async move |this, cx| {
            let (outcome, reload) = bg.await;
            let _ = this.update_in(cx, |ws, window, cx| {
                workspaces::suppress_watcher(cx);
                ws.overview_git.busy = None;
                ws.overview_git.task = None;
                if let Some(data) = reload {
                    workspaces::apply_git_reload_in_place(data, ws, window, cx);
                }
                match outcome {
                    Ok(b) => {
                        ws.overview_git.feedback =
                            Some(Ok(tr!("git_workspace_ui.feedback_checked_out", branch = b)));
                        ws.refresh_overview_git_status(cx);
                    }
                    Err(err) => {
                        ws.overview_git.feedback = Some(Err(format_git_error(&err)));
                        if open_drawer_on_error {
                            ws.dismiss_active_quick_git_popover(window, cx);
                            ws.open_git_drawer(Some(GitDrawerTab::Branches), window, cx);
                            return;
                        }
                        ws.refresh_overview_git_status(cx);
                    }
                }
            });
        }));
    }

    pub(crate) fn git_create_branch_from_input(
        &mut self,
        start_point: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.git_create_branch_from_input_opts(start_point, false, window, cx);
    }

    pub(crate) fn git_create_branch_from_input_opts(
        &mut self,
        start_point: Option<String>,
        open_drawer_on_error: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let name = self
            .overview_git
            .new_branch_input
            .read(cx)
            .value()
            .trim()
            .to_string();
        if name.is_empty() {
            return;
        }
        self.git_create_branch_from_name_opts(
            name,
            start_point,
            true,
            open_drawer_on_error,
            window,
            cx,
        );
    }

    pub(crate) fn git_create_branch_from_name(
        &mut self,
        name: String,
        start_point: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.git_create_branch_from_name_opts(name, start_point, false, false, window, cx);
    }

    fn git_create_branch_from_name_opts(
        &mut self,
        name: String,
        start_point: Option<String>,
        clear_input_on_ok: bool,
        open_drawer_on_error: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(dir) = self.active_git_workspace_dir(cx) else {
            return;
        };
        if self.overview_git.busy.is_some() || workspaces::is_read_only(cx) {
            return;
        }
        let pending_store = store(cx).cloned();
        let reload_target = workspaces::prepare_shared_reload(cx);
        workspaces::suppress_watcher(cx);
        self.overview_git.busy = Some(GitBusyOp::CheckingOut);
        self.overview_git.feedback = None;
        cx.notify();

        let bg = cx.background_spawn(async move {
            if let Some(st) = pending_store {
                let _ = st.flush();
            }
            let outcome = git_create_branch(&dir, &name, start_point.as_deref());
            let reload = if outcome.is_ok() {
                reload_target.map(workspaces::load_shared_reload_bg)
            } else {
                None
            };
            (outcome, reload)
        });
        self.overview_git.task = Some(cx.spawn_in(window, async move |this, cx| {
            let (outcome, reload) = bg.await;
            let _ = this.update_in(cx, |ws, window, cx| {
                workspaces::suppress_watcher(cx);
                ws.overview_git.busy = None;
                ws.overview_git.task = None;
                match outcome {
                    Ok(b) => {
                        if clear_input_on_ok {
                            ws.overview_git
                                .new_branch_input
                                .update(cx, |s, cx| s.set_value("", window, cx));
                        }
                        ws.dismiss_active_quick_git_popover(window, cx);
                        ws.overview_git.feedback = Some(Ok(tr!(
                            "git_workspace_ui.feedback_created_branch",
                            branch = b
                        )));
                        if let Some(data) = reload {
                            workspaces::apply_git_reload_in_place(data, ws, window, cx);
                        }
                        ws.refresh_overview_git_status(cx);
                    }
                    Err(err) => {
                        ws.overview_git.feedback = Some(Err(format_git_error(&err)));
                        if open_drawer_on_error {
                            ws.dismiss_active_quick_git_popover(window, cx);
                            ws.open_git_drawer(Some(GitDrawerTab::Branches), window, cx);
                            return;
                        }
                        ws.refresh_overview_git_status(cx);
                    }
                }
            });
        }));
    }

    pub(crate) fn git_save_remote_origin_action(&mut self, cx: &mut Context<Self>) {
        let Some(dir) = self.active_git_workspace_dir(cx) else {
            return;
        };
        if self.overview_git.busy.is_some() || workspaces::is_read_only(cx) {
            return;
        }
        let url = self
            .overview_git
            .remote_origin_input
            .read(cx)
            .value()
            .trim()
            .to_string();
        if url.is_empty() {
            return;
        }
        let pending_store = store(cx).cloned();
        let saved_url = url.clone();
        self.overview_git.busy = Some(GitBusyOp::Refreshing);
        self.overview_git.feedback = None;
        cx.notify();

        let bg = cx.background_spawn(async move {
            if let Some(st) = pending_store {
                let _ = st.flush();
            }
            git_set_remote_origin(&dir, &url)
        });
        self.overview_git.task = Some(cx.spawn(async move |this, cx| {
            let outcome = bg.await;
            let _ = this.update(cx, |ws, cx| {
                ws.overview_git.busy = None;
                ws.overview_git.task = None;
                match outcome {
                    Ok(()) => {
                        ws.overview_git.synced_remote_origin = Some(saved_url);
                        ws.overview_git.feedback =
                            Some(Ok(tr!("git_workspace_ui.feedback_origin_saved")));
                        ws.refresh_overview_git_status(cx);
                    }
                    Err(err) => {
                        ws.overview_git.feedback = Some(Err(format_git_error(&err)));
                        if ws.overview_git.pending_refresh {
                            ws.refresh_overview_git_status(cx);
                        } else {
                            cx.notify();
                        }
                    }
                }
            });
        }));
    }

    /// Prompts for confirmation before discarding a single workspace file change, distinguishing
    /// permanent deletion of untracked files from reverting tracked file edits.
    pub(crate) fn confirm_git_discard_entry(
        &mut self,
        rel_path: String,
        display_label: String,
        kind: GitChangeKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if window.has_active_dialog(cx) {
            return;
        }
        let is_untracked = kind == GitChangeKind::Untracked;
        let title = tr!(
            "git_workspace_ui.discard_confirm_title",
            name = display_label.clone()
        );
        let description = if is_untracked {
            tr!("git_workspace_ui.discard_confirm_untracked_body")
        } else {
            tr!("git_workspace_ui.discard_confirm_tracked_body")
        };
        let ok_text = if is_untracked {
            tr!("git_workspace_ui.discard_confirm_delete_btn")
        } else {
            tr!("git_workspace_ui.discard_action")
        };
        let weak = cx.entity().downgrade();
        window.open_alert_dialog(cx, move |alert, _, _| {
            let weak = weak.clone();
            let rel_path = rel_path.clone();
            let display_label = display_label.clone();
            alert
                .title(title.clone())
                .description(description.clone())
                .button_props(
                    DialogButtonProps::default()
                        .ok_text(ok_text.clone())
                        .ok_variant(ButtonVariant::Danger)
                        .cancel_text(tr!("common.cancel"))
                        .show_cancel(true),
                )
                .on_ok(move |_, window, cx| {
                    if let Some(ws) = weak.upgrade() {
                        ws.update(cx, |ws, cx| {
                            ws.git_discard_entry_action(
                                rel_path.clone(),
                                display_label.clone(),
                                window,
                                cx,
                            );
                        });
                    }
                    true
                })
        });
    }

    pub(crate) fn git_discard_entry_action(
        &mut self,
        rel_path: String,
        display_label: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(dir) = self.active_git_workspace_dir(cx) else {
            return;
        };
        if self.overview_git.busy.is_some() || workspaces::is_read_only(cx) {
            return;
        }
        let pending_store = store(cx).cloned();
        let reload_target = workspaces::prepare_shared_reload(cx);
        workspaces::suppress_watcher(cx);
        self.overview_git.busy = Some(GitBusyOp::Discarding);
        self.overview_git.feedback = None;
        cx.notify();

        let bg = cx.background_spawn(async move {
            if let Some(st) = pending_store {
                let _ = st.flush();
            }
            let outcome = git_discard_entry(&dir, &rel_path);
            let reload = if outcome.is_ok() {
                reload_target.map(workspaces::load_shared_reload_bg)
            } else {
                None
            };
            (outcome, reload)
        });
        self.overview_git.task = Some(cx.spawn_in(window, async move |this, cx| {
            let (outcome, reload) = bg.await;
            let _ = this.update_in(cx, |ws, window, cx| {
                workspaces::suppress_watcher(cx);
                ws.overview_git.busy = None;
                ws.overview_git.task = None;
                match outcome {
                    Ok(()) => {
                        ws.overview_git.feedback = Some(Ok(tr!(
                            "git_workspace_ui.feedback_discarded",
                            name = display_label
                        )));
                        if let Some(data) = reload {
                            workspaces::apply_git_reload_in_place(data, ws, window, cx);
                        }
                        ws.refresh_overview_git_status(cx);
                    }
                    Err(err) => {
                        ws.overview_git.feedback = Some(Err(format_git_error(&err)));
                        ws.refresh_overview_git_status(cx);
                    }
                }
            });
        }));
    }

    pub(crate) fn git_resolve_conflict_action(
        &mut self,
        rel_path: String,
        display_label: String,
        side: ConflictSide,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(dir) = self.active_git_workspace_dir(cx) else {
            return;
        };
        if self.overview_git.busy.is_some() || workspaces::is_read_only(cx) {
            return;
        }
        let pending_store = store(cx).cloned();
        let reload_target = workspaces::prepare_shared_reload(cx);
        workspaces::suppress_watcher(cx);
        self.overview_git.busy = Some(GitBusyOp::Resolving);
        self.overview_git.feedback = None;
        cx.notify();

        let bg = cx.background_spawn(async move {
            if let Some(st) = pending_store {
                let _ = st.flush();
            }
            let outcome = git_resolve_conflict(&dir, &rel_path, side);
            let reload = if outcome.is_ok() {
                reload_target.map(workspaces::load_shared_reload_bg)
            } else {
                None
            };
            (outcome, reload)
        });
        self.overview_git.task = Some(cx.spawn_in(window, async move |this, cx| {
            let (outcome, reload) = bg.await;
            let _ = this.update_in(cx, |ws, window, cx| {
                workspaces::suppress_watcher(cx);
                ws.overview_git.busy = None;
                ws.overview_git.task = None;
                match outcome {
                    Ok(()) => {
                        ws.overview_git.feedback = Some(Ok(tr!(
                            "git_workspace_ui.feedback_conflict_resolved",
                            name = display_label
                        )));
                        if let Some(data) = reload {
                            workspaces::apply_git_reload_in_place(data, ws, window, cx);
                        }
                        ws.refresh_overview_git_status(cx);
                    }
                    Err(err) => {
                        ws.overview_git.feedback = Some(Err(format_git_error(&err)));
                        ws.refresh_overview_git_status(cx);
                    }
                }
            });
        }));
    }

    pub(crate) fn git_continue_in_progress_action(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(dir) = self.active_git_workspace_dir(cx) else {
            return;
        };
        if self.overview_git.busy.is_some() || workspaces::is_read_only(cx) {
            return;
        }
        let op = self.overview_git.in_progress_op;
        let pending_store = store(cx).cloned();
        let reload_target = workspaces::prepare_shared_reload(cx);
        workspaces::suppress_watcher(cx);
        self.overview_git.busy = Some(GitBusyOp::Resolving);
        self.overview_git.feedback = None;
        cx.notify();

        let bg = cx.background_spawn(async move {
            if let Some(st) = pending_store {
                let _ = st.flush();
            }
            let outcome = git_continue_in_progress(&dir);
            let reload = reload_target.map(workspaces::load_shared_reload_bg);
            (outcome, reload)
        });
        self.overview_git.task = Some(cx.spawn_in(window, async move |this, cx| {
            let (outcome, reload) = bg.await;
            let _ = this.update_in(cx, |ws, window, cx| {
                workspaces::suppress_watcher(cx);
                ws.overview_git.busy = None;
                ws.overview_git.task = None;
                if let Some(data) = reload {
                    workspaces::apply_git_reload_in_place(data, ws, window, cx);
                }
                match outcome {
                    Ok(msg) => {
                        let summary: SharedString = if msg.trim().is_empty() {
                            tr!(
                                "git_workspace_ui.feedback_op_continued",
                                op = localized_git_op_name(op)
                            )
                        } else {
                            msg.into()
                        };
                        ws.overview_git.feedback = Some(Ok(summary));
                        ws.refresh_overview_git_status(cx);
                    }
                    Err(err) => {
                        ws.overview_git.feedback = Some(Err(format_git_error(&err)));
                        ws.refresh_overview_git_status(cx);
                    }
                }
            });
        }));
    }

    pub(crate) fn git_abort_in_progress_action(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(dir) = self.active_git_workspace_dir(cx) else {
            return;
        };
        if self.overview_git.busy.is_some() || workspaces::is_read_only(cx) {
            return;
        }
        let op = self.overview_git.in_progress_op;
        let pending_store = store(cx).cloned();
        let reload_target = workspaces::prepare_shared_reload(cx);
        workspaces::suppress_watcher(cx);
        self.overview_git.busy = Some(GitBusyOp::Resolving);
        self.overview_git.feedback = None;
        cx.notify();

        let bg = cx.background_spawn(async move {
            if let Some(st) = pending_store {
                let _ = st.flush();
            }
            let outcome = git_abort_in_progress(&dir);
            let reload = if outcome.is_ok() {
                reload_target.map(workspaces::load_shared_reload_bg)
            } else {
                None
            };
            (outcome, reload)
        });
        self.overview_git.task = Some(cx.spawn_in(window, async move |this, cx| {
            let (outcome, reload) = bg.await;
            let _ = this.update_in(cx, |ws, window, cx| {
                workspaces::suppress_watcher(cx);
                ws.overview_git.busy = None;
                ws.overview_git.task = None;
                match outcome {
                    Ok(()) => {
                        let msg = if op.is_active() {
                            tr!(
                                "git_workspace_ui.feedback_op_aborted",
                                op = localized_git_op_name(op)
                            )
                        } else {
                            tr!("git_workspace_ui.feedback_conflicts_aborted")
                        };
                        ws.overview_git.feedback = Some(Ok(msg));
                        if let Some(data) = reload {
                            workspaces::apply_git_reload_in_place(data, ws, window, cx);
                        }
                        ws.refresh_overview_git_status(cx);
                    }
                    Err(err) => {
                        ws.overview_git.feedback = Some(Err(format_git_error(&err)));
                        ws.refresh_overview_git_status(cx);
                    }
                }
            });
        }));
    }

    #[cfg(test)]
    pub(crate) fn git_rebase_continue_action(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.git_continue_in_progress_action(window, cx);
    }

    #[cfg(test)]
    pub(crate) fn git_rebase_abort_action(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.git_abort_in_progress_action(window, cx);
    }

    pub(crate) fn set_git_drawer_tab(&mut self, tab: GitDrawerTab, cx: &mut Context<Self>) {
        self.overview_git.drawer_tab = tab;
        match tab {
            GitDrawerTab::Graph => {
                if !matches!(
                    self.overview_git.selected_item,
                    Some(SelectedGitItem::Commit(_))
                ) && let Some(first) = self.overview_git.commits.first()
                {
                    let sha = first.sha.clone();
                    self.select_git_commit(sha, cx);
                    return;
                }
            }
            GitDrawerTab::Changes => {
                if !matches!(
                    self.overview_git.selected_item,
                    Some(SelectedGitItem::Change(_))
                ) && let Some(first) = self
                    .overview_git
                    .status
                    .as_ref()
                    .and_then(|s| s.entries.first())
                {
                    let rel = first.rel_path.clone();
                    let kind = first.kind;
                    self.select_git_change(rel, kind, cx);
                    return;
                }
            }
            GitDrawerTab::Branches => {}
        }
        cx.notify();
    }

    pub(crate) fn toggle_git_diff_pane(&mut self, cx: &mut Context<Self>) {
        self.overview_git.diff_pane_open = !self.overview_git.diff_pane_open;
        cx.notify();
    }

    pub(crate) fn select_git_change(
        &mut self,
        rel_path: String,
        kind: GitChangeKind,
        cx: &mut Context<Self>,
    ) {
        self.overview_git.selected_item = Some(SelectedGitItem::Change(rel_path.clone()));
        self.overview_git.diff_pane_open = true;
        self.overview_git.commit_detail = None;
        self.overview_git.commit_detail_error = None;
        self.load_git_entity_diff(rel_path, kind, cx);
        cx.notify();
    }

    pub(crate) fn select_git_commit(&mut self, sha: String, cx: &mut Context<Self>) {
        self.overview_git.selected_item = Some(SelectedGitItem::Commit(sha.clone()));
        self.overview_git.diff_pane_open = true;
        self.overview_git.entity_diff = None;
        self.overview_git.entity_diff_error = None;
        self.load_git_commit_detail(sha, cx);
        cx.notify();
    }

    pub(crate) fn open_git_request_in_tab(
        &mut self,
        id: Ulid,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_git_drawer(window, cx);
        self.open_saved(id, window, cx);
    }

    fn load_git_entity_diff(
        &mut self,
        rel_path: String,
        kind: GitChangeKind,
        cx: &mut Context<Self>,
    ) {
        let Some(dir) = self.active_git_workspace_dir(cx) else {
            return;
        };
        self.overview_git.entity_diff_error = None;
        let cols = collections::collections(cx).clone();
        let saved = (*self.saved).clone();
        let sets = variables::variables(cx).clone();
        let pending_store = store(cx).cloned();
        let rel_for_match = rel_path.clone();
        let bg = cx.background_spawn(async move {
            if let Some(st) = pending_store {
                let _ = st.flush();
            }
            git_diff_entity(&dir, &rel_path, kind, &cols, &saved, &sets)
        });
        self.overview_git.detail_task = Some(cx.spawn(async move |this, cx| {
            let outcome = bg.await;
            let _ = this.update(cx, |ws, cx| {
                ws.overview_git.detail_task = None;
                if ws.overview_git.selected_item != Some(SelectedGitItem::Change(rel_for_match)) {
                    return;
                }
                match outcome {
                    Ok(diff) => {
                        ws.overview_git.entity_diff = Some(Rc::new(diff));
                        ws.overview_git.entity_diff_error = None;
                    }
                    Err(err) => {
                        ws.overview_git.entity_diff = None;
                        ws.overview_git.entity_diff_error = Some(format_git_error(&err));
                    }
                }
                cx.notify();
            });
        }));
    }

    fn load_git_commit_detail(&mut self, sha: String, cx: &mut Context<Self>) {
        let Some(dir) = self.active_git_workspace_dir(cx) else {
            return;
        };
        self.overview_git.commit_detail_error = None;
        let cols = collections::collections(cx).clone();
        let saved = (*self.saved).clone();
        let sets = variables::variables(cx).clone();
        let pending_store = store(cx).cloned();
        let sha_for_match = sha.clone();
        let bg = cx.background_spawn(async move {
            if let Some(st) = pending_store {
                let _ = st.flush();
            }
            git_commit_detail(&dir, &sha, &cols, &saved, &sets)
        });
        self.overview_git.detail_task = Some(cx.spawn(async move |this, cx| {
            let outcome = bg.await;
            let _ = this.update(cx, |ws, cx| {
                ws.overview_git.detail_task = None;
                if ws.overview_git.selected_item != Some(SelectedGitItem::Commit(sha_for_match)) {
                    return;
                }
                match outcome {
                    Ok(detail) => {
                        ws.overview_git.commit_detail = Some(Rc::new(detail));
                        ws.overview_git.commit_detail_error = None;
                    }
                    Err(err) => {
                        ws.overview_git.commit_detail = None;
                        ws.overview_git.commit_detail_error = Some(format_git_error(&err));
                    }
                }
                cx.notify();
            });
        }));
    }

    pub(crate) fn ensure_palette(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<CommandPalette> {
        if let Some(palette) = &self.palette {
            return palette.clone();
        }
        let palette = cx.new(|cx| CommandPalette::new(window, cx));
        self._subs.push(cx.subscribe_in(
            &palette,
            window,
            |this, _, event: &PaletteEvent, window, cx| match event {
                PaletteEvent::Run(item) => {
                    this.close_palette(window, cx);
                    this.run_palette_item(*item, window, cx);
                }
                PaletteEvent::Dismiss => this.close_palette(window, cx),
            },
        ));
        self.palette = Some(palette.clone());
        palette
    }

    /// 右侧图标栏的点击入口。
    pub fn open_tool_section(
        &mut self,
        section: ToolSection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // 点当前开着的那个 → 收起；点另一个 → 换内容（与左侧栏同款手感）
        if self.open_tool == Some(section) {
            self.close_tool_sheet(window, cx);
            return;
        }
        // 抽屉直接换成别的内容（不经过收起）：模型对比的在途请求同样放弃
        if self.open_tool == Some(ToolSection::ModelCompare)
            && let Some(sheet) = &self.model_compare_sheet
        {
            sheet.update(cx, |s, cx| s.stop(cx));
        }
        match section {
            ToolSection::CodeGen => self.open_code_sheet(window, cx),
            ToolSection::ImportCurl => self.open_curl_sheet(window, cx),
            ToolSection::ImportCollection => self.open_import_sheet(window, cx),
            ToolSection::Variables => {
                self.open_variables_sheet(SheetScope::Global, None, window, cx)
            }
            ToolSection::Cookies => self.open_cookies_sheet(window, cx),
            ToolSection::Runner => self.open_runner(None, window, cx),
            ToolSection::Schedules => self.open_schedules(None, window, cx),
            ToolSection::ModelCompare => self.open_model_compare(window, cx),
            ToolSection::MockProxy => self.open_mock_proxy_sheet(window, cx),
            // 不在图标栏上，只从侧栏右键带着文件夹 id 打开
            ToolSection::FolderSettings => {
                if let Some(id) = self
                    .folder_settings_sheet
                    .as_ref()
                    .and_then(|s| s.read(cx).folder())
                {
                    self.open_folder_settings(id, window, cx);
                }
            }
            ToolSection::Compare => {
                if self
                    .compare_sheet
                    .as_ref()
                    .is_some_and(|s| s.read(cx).has_content())
                {
                    self.open_compare_sheet(window, cx);
                }
            }
            ToolSection::GlobalHeaders => self.open_global_headers(window, cx),
        }
    }

    /// 打开或切换右侧工具抽屉：从未打开切入时记下原焦点并触发滑入动画，
    /// 已打开时切到另一功能直接替换正文；若正在离开模型对比，先放弃其进行中的请求。
    fn show_tool_drawer(
        &mut self,
        section: ToolSection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.collapse_sidebar_if_overlay(window, cx);
        if self.mcp_server_open {
            self.mcp_server_open = false;
            self.mcp_server_drawer_prev_focus = None;
        }
        if self.git_drawer_open {
            self.git_drawer_open = false;
            self.git_drawer_prev_focus = None;
        }
        if self.open_tool == Some(ToolSection::ModelCompare)
            && section != ToolSection::ModelCompare
            && let Some(sheet) = &self.model_compare_sheet
        {
            sheet.update(cx, |s, cx| s.stop(cx));
        }
        if self.open_tool.is_none() {
            self.tool_drawer_prev_focus = window
                .focused(cx)
                .filter(|h| {
                    h.is_rendered(window)
                        && self.focus_handle.contains(h, window)
                        && !self.tool_drawer_focus.contains(h, window)
                })
                .map(|h| h.downgrade());
        }
        self.open_tool = Some(section);
        self.last_open_tool = Some(section);
        self.tool_drawer_focus.focus(window, cx);
        cx.notify();
    }

    /// 收起当前抽屉：清理选中状态、必要时中止模型对比在途请求，并尽量还原打开前的焦点。
    pub(crate) fn close_tool_sheet(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // 模型对比的在途请求随抽屉关闭而放弃（不在后台继续烧 token）
        if self.open_tool == Some(ToolSection::ModelCompare)
            && let Some(sheet) = &self.model_compare_sheet
        {
            sheet.update(cx, |s, cx| s.stop(cx));
        }
        if self.open_tool.take().is_some() {
            let restored = self
                .tool_drawer_prev_focus
                .take()
                .and_then(|weak| weak.upgrade())
                .filter(|h| h.is_rendered(window) && self.focus_handle.contains(h, window));
            if let Some(prev) = restored {
                prev.focus(window, cx);
            } else {
                // Fall back to Workspace root so actions and shortcuts never stay
                // stranded on an unmounted drawer or popup focus handle.
                self.focus_handle.focus(window, cx);
            }
            cx.notify();
        }
    }

    /// 打开（或收起）代码抽屉。再点一次同一个图标就收起，与左侧栏「点当前功能收起」同款手感。
    pub fn open_code_sheet(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.refresh_code_sheet(window, cx);
        self.show_tool_drawer(ToolSection::CodeGen, window, cx);
    }

    /// 打开「导入 cURL」抽屉。
    pub fn open_curl_sheet(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let sheet = self.ensure_curl_sheet(window, cx);
        self.show_tool_drawer(ToolSection::ImportCurl, window, cx);
        // 这个抽屉的第一动作就是粘贴，等下一帧抽屉挂进树后再把光标放进输入框
        window.on_next_frame(move |window, cx| {
            sheet.update(cx, |sheet, cx| sheet.focus(window, cx));
        });
    }

    /// 打开「变量」抽屉，定位到某一页（`group` 只对分类页有意义，None 取第一个分类）。
    pub fn open_variables_sheet(
        &mut self,
        scope: SheetScope,
        folder: Option<Ulid>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let sheet = self.ensure_variables_sheet(window, cx);
        sheet.update(cx, |s, cx| s.load(scope, folder, window, cx));
        self.show_tool_drawer(ToolSection::Variables, window, cx);
    }

    pub fn open_variables_sheet_env(
        &mut self,
        env_id: Ulid,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let sheet = self.ensure_variables_sheet(window, cx);
        sheet.update(cx, |s, cx| {
            s.load_with_env(SheetScope::Environment, Some(env_id), None, window, cx)
        });
        self.show_tool_drawer(ToolSection::Variables, window, cx);
    }

    /// 打开「导入集合」抽屉。
    pub fn open_import_sheet(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.ensure_import_sheet(cx);
        self.show_tool_drawer(ToolSection::ImportCollection, window, cx);
    }

    /// 抽屉里解析好的集合落进侧栏，关掉抽屉。
    pub fn import_collection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(sheet) = self.import_sheet.clone() else {
            return;
        };
        let Some(preview_bundle) = sheet.read(cx).bundle().cloned() else {
            return;
        };
        match Self::preflight_import_bundle(&preview_bundle, cx) {
            SavePreflight::ReadOnlyBlocked => {
                Self::notify_read_only_save_blocked(window, cx);
            }
            SavePreflight::LeakWarning(findings) => {
                let weak_ws = cx.entity().downgrade();
                let sheet_replace = sheet.clone();
                let sheet_anyway = sheet;
                let weak_ws_replace = weak_ws.clone();
                Self::open_leak_guard_dialog(
                    &findings,
                    window,
                    cx,
                    move |window, cx| {
                        let Some(mut bundle) = sheet_replace.update(cx, |s, cx| s.take_bundle(cx))
                        else {
                            return;
                        };
                        for req in &mut bundle.requests {
                            req.draft = getcat_core::crypto::leak_guard::redact_request_draft_to_placeholders(
                                &req.draft,
                            );
                        }
                        for vars in bundle.folder_vars.values_mut() {
                            for var in vars.iter_mut() {
                                if !var.secret
                                    && !getcat_core::crypto::leak_guard::scan_shared_variables(
                                        std::slice::from_ref(var),
                                    )
                                    .is_empty()
                                {
                                    var.secret = true;
                                }
                            }
                        }
                        if let Some(ws) = weak_ws_replace.upgrade() {
                            ws.update(cx, |ws, cx| {
                                if ws.apply_import(bundle, cx).is_some() {
                                    ws.close_tool_sheet(window, cx);
                                }
                            });
                        }
                    },
                    move |window, cx| {
                        let Some(bundle) = sheet_anyway.update(cx, |s, cx| s.take_bundle(cx))
                        else {
                            return;
                        };
                        if let Some(ws) = weak_ws.upgrade() {
                            ws.update(cx, |ws, cx| {
                                if ws.apply_import(bundle, cx).is_some() {
                                    ws.close_tool_sheet(window, cx);
                                }
                            });
                        }
                    },
                );
            }
            SavePreflight::Allow => {
                let Some(bundle) = sheet.update(cx, |s, cx| s.take_bundle(cx)) else {
                    return;
                };
                if self.apply_import(bundle, cx).is_some() {
                    self.close_tool_sheet(window, cx);
                }
            }
        }
    }

    /// 导入结果落地：文件夹（名字在同级去重）、文件夹变量、请求一次写入，返回根文件夹 id。
    /// 根文件夹排在根上最后并展开，让用户一眼看到导进来的东西。只读模式下返回 `None`。
    pub fn apply_import(&mut self, bundle: ImportBundle, cx: &mut Context<Self>) -> Option<Ulid> {
        if crate::state::workspaces::is_read_only(cx) {
            return None;
        }
        let ImportBundle {
            folders,
            requests,
            folder_vars,
            ..
        } = bundle;
        let mut tree = collections::collections(cx).clone();
        let root_id = folders.first().map(|f| f.id).unwrap_or_else(Ulid::generate);
        let mut placed = Vec::with_capacity(folders.len());
        // 文件夹按父先子后的顺序给出：逐个放进树里，去重时能看到已放下的兄弟
        for mut folder in folders {
            let name = normalize_folder_name(&folder.name).unwrap_or_else(|| "Folder".into());
            if folder.id == root_id {
                folder.parent = None;
                folder.order = next_order(&tree, None);
            }
            folder.name = tree.unique_name(folder.parent, &name, folder.id);
            tree.folders.push(folder.clone());
            placed.push(folder);
        }
        collections::update(cx, |c| c.folders.extend(placed));
        if !folder_vars.is_empty() {
            variables::update(cx, |v| {
                for (id, vars) in folder_vars {
                    v.folders.entry(id).or_default().extend(vars);
                }
            });
        }
        let list = Rc::make_mut(&mut self.saved);
        let writer = store(cx).cloned();
        crate::state::workspaces::suppress_watcher(cx);
        for request in requests {
            if let Some(writer) = &writer {
                writer.write_request(request.clone());
            }
            list.push(request);
        }
        sort_saved(list);
        crate::state::var_lsp::sync_saved_requests(cx, &self.saved);
        self.expanded_folders.insert(root_id);
        self.rebuild_tree_rows(cx);
        self.persist_workspace(cx);
        cx.notify();
        Some(root_id)
    }

    /// 某个文件夹子树导出成 Postman 集合；文件夹不存在时 None。
    pub fn postman_export(&self, id: Ulid, cx: &App) -> Option<PostmanExport> {
        postman_export::render(
            collections::collections(cx),
            id,
            &self.saved,
            variables::variables(cx),
        )
    }

    /// 右键「导出为 Postman 集合…」：选保存位置，后台写文件；有没导出的前后置操作时提示一次。
    pub(crate) fn export_folder_postman(
        &mut self,
        id: Ulid,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(export) = self.postman_export(id, cx) else {
            return;
        };
        let name = collections::collections(cx)
            .get(id)
            .map(|f| safe_file_stem(&f.name))
            .unwrap_or_else(|| "collection".into());
        let suggested = format!("{name}.postman_collection.json");
        let dir = std::env::home_dir().unwrap_or_default();
        let rx = cx.prompt_for_new_path(&dir, Some(suggested.as_str()));
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(dest))) = rx.await else {
                return;
            };
            let PostmanExport { json, ops_skipped } = export;
            let written = cx
                .background_spawn(async move { std::fs::write(&dest, json) })
                .await;
            let _ = this.update_in(cx, |_, window, cx| match written {
                Err(e) => info_dialog(
                    tr!("dialog.export.failed_title"),
                    vec![tr!("dialog.export.failed", error = e.to_string())],
                    window,
                    cx,
                ),
                Ok(()) if !ops_skipped.is_empty() => {
                    let mut lines = vec![tr!("dialog.export.ops_skipped")];
                    lines.extend(ops_skipped.into_iter().map(SharedString::from));
                    info_dialog(tr!("dialog.export.done_title"), lines, window, cx);
                }
                Ok(()) => {}
            });
        })
        .detach();
    }

    /// 文件夹记录的 OpenAPI 规范路径；不是从规范导入的根文件夹时 None。
    pub fn resync_spec_path(id: Ulid, cx: &App) -> Option<String> {
        collections::collections(cx)
            .get(id)?
            .source
            .as_ref()
            .filter(|s| s.kind == getcat_core::model::SourceKind::OpenApi && !s.spec.is_empty())
            .map(|s| s.spec.clone())
    }

    /// 用规范文本算同步计划（测试用；界面上解析放在后台，见 [`Self::start_resync`]）。
    #[cfg(test)]
    pub fn resync_plan_from_text(
        &self,
        id: Ulid,
        text: &str,
        cx: &App,
    ) -> Result<SyncPlan, SharedString> {
        let spec = Self::resync_spec_path(id, cx);
        let fresh = parse_spec(text, spec.as_deref())?;
        Ok(self.resync_plan_from_bundle(id, &fresh, cx))
    }

    /// 比对已解析的规范与工作区现状（只是遍历比较，主线程上做很便宜）。
    pub fn resync_plan_from_bundle(&self, id: Ulid, fresh: &ImportBundle, cx: &App) -> SyncPlan {
        spec_sync::plan(id, collections::collections(cx), &self.saved, fresh)
    }

    /// 应用同步计划：新文件夹、base URL、新增与变更的请求。规范里没有了的请求不动。
    /// 打开着的、没有未保存修改的标签跟着换成同步后的内容；有修改的标签保留用户草稿。
    pub fn apply_sync_plan(&mut self, plan: SyncPlan, window: &mut Window, cx: &mut Context<Self>) {
        let SyncPlan {
            root,
            base_url,
            spec_server,
            new_folders,
            added,
            changed,
            ..
        } = plan;
        collections::update(cx, |c| {
            if let Some(f) = c.get_mut(root) {
                if let Some(base) = base_url {
                    f.config.base_url = base;
                }
                if let Some(server) = spec_server
                    && let Some(source) = f.source.as_mut()
                {
                    source.server = Some(server);
                }
            }
            let start = c
                .children(Some(root))
                .iter()
                .map(|f| f.order + 1)
                .max()
                .unwrap_or(0);
            for (i, mut f) in new_folders.into_iter().enumerate() {
                f.order = start + i as i64;
                f.name = c.unique_name(Some(root), &f.name, f.id);
                c.folders.push(f);
            }
        });
        for request in added {
            self.upsert_saved(request, cx);
        }
        for change in changed {
            let merged = change.merged;
            for tab in self.tabs_for_saved(merged.id, cx) {
                tab.update(cx, |t, cx| {
                    if t.dirty {
                        return;
                    }
                    t.load_draft(&merged.draft, window, cx);
                    t.mark_clean(cx);
                    t.save_draft_now(cx);
                });
            }
            self.upsert_saved(merged, cx);
        }
        self.rebuild_tree_rows(cx);
        cx.notify();
    }

    fn tabs_for_saved(&self, id: Ulid, cx: &App) -> Vec<Entity<RequestTab>> {
        self.tabs
            .iter()
            .filter(|t| t.read(cx).saved_id == Some(id))
            .cloned()
            .collect()
    }

    /// 有未保存修改、同步时不会更新的标签所对应的请求名。
    fn dirty_tabs_in_plan(&self, plan: &SyncPlan, cx: &App) -> Vec<String> {
        plan.changed
            .iter()
            .filter(|c| {
                self.tabs_for_saved(c.merged.id, cx)
                    .iter()
                    .any(|t| t.read(cx).dirty)
            })
            .map(|c| c.merged.name.clone())
            .collect()
    }

    /// 右键「从规范重新同步…」：后台读规范文件，算出计划后弹确认框。
    pub(crate) fn start_resync(&mut self, id: Ulid, window: &mut Window, cx: &mut Context<Self>) {
        let Some(path) = Self::resync_spec_path(id, cx) else {
            return;
        };
        cx.spawn_in(window, async move |this, cx| {
            let read_path = path.clone();
            // 读文件 + 解析 + 生成示例都在后台：几百个接口的规范也不卡界面
            let fresh = cx
                .background_spawn(async move {
                    let text = read_spec(&read_path)?;
                    parse_spec(&text, Some(&read_path))
                })
                .await;
            let _ = this.update_in(cx, |ws, window, cx| {
                let plan = fresh.map(|f| ws.resync_plan_from_bundle(id, &f, cx));
                match plan {
                    Err(e) => info_dialog(tr!("dialog.resync.failed_title"), vec![e], window, cx),
                    Ok(plan) if plan.is_empty() => info_dialog(
                        tr!("dialog.resync.title"),
                        vec![tr!("dialog.resync.up_to_date", path = path.clone())],
                        window,
                        cx,
                    ),
                    Ok(plan) => ws.confirm_resync(plan, window, cx),
                }
            });
        })
        .detach();
    }

    fn confirm_resync(&mut self, plan: SyncPlan, window: &mut Window, cx: &mut Context<Self>) {
        if window.has_active_dialog(cx) {
            return;
        }
        let name = collections::collections(cx)
            .get(plan.root)
            .map(|f| f.name.clone())
            .unwrap_or_default();
        let mut lines = resync_lines(&plan);
        let dirty = self.dirty_tabs_in_plan(&plan, cx);
        if !dirty.is_empty() {
            lines.push((true, tr!("dialog.resync.dirty_tabs", count = dirty.len())));
            lines.extend(dirty.into_iter().map(|n| (false, SharedString::from(n))));
        }
        let weak = cx.entity().downgrade();
        let plan = Rc::new(plan);
        window.open_dialog(cx, move |dialog, _, _| {
            let apply_ws = weak.clone();
            let plan = plan.clone();
            let lines = lines.clone();
            dialog
                .title(tr!("dialog.resync.title_named", name = name.clone()))
                .content(move |content, _, cx| {
                    content.child(
                        v_flex()
                            .id("resync-lines")
                            .max_h(px(360.))
                            .overflow_y_scroll()
                            .gap_0p5()
                            .children(lines.iter().map(|(strong, line)| {
                                div()
                                    .text_sm()
                                    .when(*strong, |d| d.font_weight(FontWeight::MEDIUM))
                                    .when(!*strong, |d| {
                                        d.pl_3().text_color(cx.theme().muted_foreground)
                                    })
                                    .child(line.clone())
                            })),
                    )
                })
                .footer(
                    DialogFooter::new()
                        .child(
                            DialogClose::new().child(
                                Button::new("resync-cancel")
                                    .outline()
                                    .label(tr!("common.cancel")),
                            ),
                        )
                        .child(
                            Button::new("resync-apply")
                                .primary()
                                .label(tr!("dialog.resync.apply"))
                                .on_click(move |_, window, cx| {
                                    if let Some(ws) = apply_ws.upgrade() {
                                        let plan = (*plan).clone();
                                        ws.update(cx, |ws, cx| {
                                            ws.apply_sync_plan(plan, window, cx)
                                        });
                                    }
                                    window.close_dialog(cx);
                                }),
                        ),
                )
        });
    }

    /// 打开「Cookies」抽屉。
    pub fn open_cookies_sheet(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.ensure_cookies_sheet(window, cx);
        self.show_tool_drawer(ToolSection::Cookies, window, cx);
    }

    /// 打开「运行集合」抽屉；`folder` 为 Some 时（文件夹右键）直接选中它。
    /// 列表与最新保存的请求对齐（改名、新增、删除过的请求立即反映）。
    pub fn open_runner(
        &mut self,
        folder: Option<Ulid>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let saved = self.saved.clone();
        let sheet = self.ensure_runner_sheet(window, cx);
        let runner = sheet.read(cx).state.clone();
        runner.update(cx, |r, cx| match folder {
            Some(id) => r.select_folder(id, &saved, cx),
            None => r.sync(&saved, cx),
        });
        sheet.update(cx, |s, cx| s.refresh_folders(window, cx));
        self.show_tool_drawer(ToolSection::Runner, window, cx);
    }

    pub(crate) fn ensure_schedules_sheet(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<SchedulesSheet> {
        if let Some(sheet) = &self.schedules_sheet {
            return sheet.clone();
        }
        let state = self.schedules.clone();
        let sheet = cx.new(|cx| SchedulesSheet::new(state, window, cx));
        self._subs.push(cx.subscribe_in(
            &sheet,
            window,
            |this, _, event: &SchedulesSheetEvent, window, cx| match event {
                SchedulesSheetEvent::OpenHistory(hist_id) => {
                    this.open_history_entry(*hist_id, window, cx);
                }
                SchedulesSheetEvent::Notify(msg) => {
                    window.push_notification(
                        gpui_kit::component::notification::Notification::info(msg.clone()),
                        cx,
                    );
                }
                SchedulesSheetEvent::OpenSettingsGeneral => {
                    crate::ui::settings_dialog::open_settings_page(
                        cx.entity(),
                        crate::ui::settings_dialog::SettingsPage::General,
                        window,
                        cx,
                    );
                }
                SchedulesSheetEvent::PromptEnableNotifications => {
                    crate::state::notifications::push_enable_notifications_prompt(
                        cx.entity().downgrade(),
                        window,
                        cx,
                    );
                }
            },
        ));
        self.schedules_sheet = Some(sheet.clone());
        sheet
    }

    pub fn open_schedules(
        &mut self,
        selected: Option<Ulid>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let saved = self.saved.clone();
        self.schedules.update(cx, |s, _| s.set_saved(saved));
        let sheet = self.ensure_schedules_sheet(window, cx);
        if let Some(id) = selected {
            sheet.update(cx, |s, cx| s.open_detail(id, cx));
        }
        self.show_tool_drawer(ToolSection::Schedules, window, cx);
    }

    pub fn open_schedules_for_request(
        &mut self,
        saved_id: Ulid,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let saved = self.saved.clone();
        self.schedules.update(cx, |s, _| s.set_saved(saved));
        let sheet = self.ensure_schedules_sheet(window, cx);
        sheet.update(cx, |s, cx| {
            s.open_new_with_target(
                Some(getcat_core::schedule::ScheduleTarget::Request { saved_id }),
                window,
                cx,
            );
        });
        self.show_tool_drawer(ToolSection::Schedules, window, cx);
    }

    pub fn open_schedules_for_folder(
        &mut self,
        folder_id: Ulid,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let saved = self.saved.clone();
        self.schedules.update(cx, |s, _| s.set_saved(saved));
        let sheet = self.ensure_schedules_sheet(window, cx);
        sheet.update(cx, |s, cx| {
            s.open_new_with_target(
                Some(getcat_core::schedule::ScheduleTarget::Folder { folder_id }),
                window,
                cx,
            );
        });
        self.show_tool_drawer(ToolSection::Schedules, window, cx);
    }

    /// 打开「模型对比」抽屉；候选列表与最新保存的请求对齐。
    pub fn open_model_compare(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let saved = self.saved.clone();
        let sheet = self.ensure_model_compare_sheet(window, cx);
        sheet.update(cx, |s, cx| s.refresh_shared(saved, window, cx));
        self.show_tool_drawer(ToolSection::ModelCompare, window, cx);
    }

    pub fn open_tool(&self) -> Option<ToolSection> {
        self.open_tool
    }

    pub fn is_mcp_server_open(&self) -> bool {
        self.mcp_server_open
    }

    pub fn mcp_cli_detected(&self) -> bool {
        self.mcp_cli_detected.unwrap_or(true)
    }

    pub fn toggle_mcp_server_drawer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.mcp_server_open {
            self.close_mcp_server_drawer(window, cx);
        } else {
            self.open_mcp_server_drawer(window, cx);
        }
    }

    pub fn is_git_drawer_open(&self) -> bool {
        self.git_drawer_open
    }

    pub fn toggle_git_drawer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.git_drawer_open {
            self.close_git_drawer(window, cx);
        } else {
            self.open_git_drawer(None, window, cx);
        }
    }

    pub fn open_git_drawer(
        &mut self,
        tab: Option<GitDrawerTab>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.active_git_workspace_dir(cx).is_none() {
            return;
        }
        self.collapse_sidebar_if_overlay(window, cx);
        if self.open_tool.is_some() {
            if self.open_tool == Some(ToolSection::ModelCompare)
                && let Some(sheet) = &self.model_compare_sheet
            {
                sheet.update(cx, |s, cx| s.stop(cx));
            }
            self.open_tool = None;
            self.tool_drawer_prev_focus = None;
        }
        if self.mcp_server_open {
            self.mcp_server_open = false;
            self.mcp_server_drawer_prev_focus = None;
        }
        if let Some(tab) = tab {
            self.overview_git.drawer_tab = tab;
        }
        if self.overview_git.inspection.is_some() {
            self.overview_git.remote_origin_needs_sync = true;
            self.sync_remote_origin_input_if_needed(window, cx);
        }
        if !self.git_drawer_open {
            self.git_drawer_prev_focus = window
                .focused(cx)
                .filter(|h| {
                    h.is_rendered(window)
                        && self.focus_handle.contains(h, window)
                        && !self.git_drawer_focus.contains(h, window)
                })
                .map(|h| h.downgrade());
        }
        self.git_drawer_open = true;
        self.git_drawer_focus.focus(window, cx);
        self.refresh_overview_git_status(cx);
        cx.notify();
    }

    pub fn close_git_drawer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.git_drawer_open {
            self.git_drawer_open = false;
            let restored = self
                .git_drawer_prev_focus
                .take()
                .and_then(|weak| weak.upgrade())
                .filter(|h| h.is_rendered(window) && self.focus_handle.contains(h, window));
            if let Some(prev) = restored {
                prev.focus(window, cx);
            } else {
                self.focus_handle.focus(window, cx);
            }
            cx.notify();
        }
    }

    pub fn open_mcp_server_drawer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.git_drawer_open {
            self.git_drawer_open = false;
            self.git_drawer_prev_focus = None;
        }
        if self.open_tool.is_some() {
            if self.open_tool == Some(ToolSection::ModelCompare)
                && let Some(sheet) = &self.model_compare_sheet
            {
                sheet.update(cx, |s, cx| s.stop(cx));
            }
            self.open_tool = None;
            self.tool_drawer_prev_focus = None;
        }
        if let Some(sheet) = &self.mcp_server_sheet {
            let found = sheet.update(cx, |s, cx| s.refresh(cx));
            self.mcp_cli_detected = Some(found);
        } else {
            let sheet = cx.new(McpServerSheet::new);
            self.mcp_cli_detected = Some(sheet.read(cx).cli_found_status());
            self.mcp_server_sheet = Some(sheet);
        }
        if !self.mcp_server_open {
            self.collapse_sidebar_if_overlay(window, cx);
            self.mcp_server_drawer_prev_focus = window
                .focused(cx)
                .filter(|h| {
                    h.is_rendered(window)
                        && self.focus_handle.contains(h, window)
                        && !self.mcp_server_drawer_focus.contains(h, window)
                })
                .map(|h| h.downgrade());
        }
        self.mcp_server_open = true;
        self.mcp_server_drawer_focus.focus(window, cx);
        cx.notify();
    }

    pub fn close_mcp_server_drawer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.mcp_server_open {
            self.mcp_server_open = false;
            let restored = self
                .mcp_server_drawer_prev_focus
                .take()
                .and_then(|weak| weak.upgrade())
                .filter(|h| h.is_rendered(window) && self.focus_handle.contains(h, window));
            if let Some(prev) = restored {
                prev.focus(window, cx);
            } else {
                self.focus_handle.focus(window, cx);
            }
            cx.notify();
        }
    }

    pub(crate) fn select_runner_folder(&mut self, id: Ulid, cx: &mut Context<Self>) {
        let Some(sheet) = &self.runner_sheet else {
            return;
        };
        let saved = self.saved.clone();
        let runner = sheet.read(cx).state.clone();
        runner.update(cx, |r, cx| r.select_folder(id, &saved, cx));
    }

    pub(crate) fn start_runner(&mut self, cx: &mut Context<Self>) {
        let Some(sheet) = &self.runner_sheet else {
            return;
        };
        let saved = self.saved.clone();
        let runner = sheet.read(cx).state.clone();
        runner.update(cx, |r, cx| r.start(&saved, cx));
    }

    /// 打开某个文件夹的「文件夹设置」抽屉。
    pub fn open_folder_settings(&mut self, id: Ulid, window: &mut Window, cx: &mut Context<Self>) {
        if collections::collections(cx).get(id).is_none() {
            return;
        }
        let sheet = self.ensure_folder_settings_sheet(window, cx);
        sheet.update(cx, |s, cx| s.load(id, window, cx));
        self.show_tool_drawer(ToolSection::FolderSettings, window, cx);
    }

    /// Opens the workspace Global Headers drawer.
    pub fn open_global_headers(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let sheet = self.ensure_global_headers_sheet(window, cx);
        sheet.update(cx, |s, cx| s.load(window, cx));
        self.show_tool_drawer(ToolSection::GlobalHeaders, window, cx);
    }

    /// 把抽屉里解析好的草稿开成一个新 Tab。
    ///
    /// 开新 Tab 而不是改当前那个：当前 Tab 多半正编到一半，导入不该把它冲掉。
    pub fn import_curl(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(sheet) = self.curl_sheet.clone() else {
            return;
        };
        let Some(draft) = sheet.read(cx).draft().cloned() else {
            return;
        };
        // 与 duplicate_tab 同一条路径：建实体 → 装草稿 → 置脏 → 立即落草稿
        self.open_tab_with_draft(
            &draft,
            |t, _, _| {
                t.saved_id = None;
                // load_draft 是不发事件的程序化写入，不会置脏，这里手动标记
                t.dirty = true;
            },
            window,
            cx,
        );
        sheet.update(cx, |sheet, cx| sheet.clear(window, cx));
        self.close_tool_sheet(window, cx);
    }

    /// 把当前 Tab 的草稿与默认头开关交给抽屉，重新生成代码。
    ///
    /// 默认请求头的开关是全局设置，所以每次都现取——用户刚在设置里关掉 User-Agent，
    /// 下一次打开抽屉就该看到它消失。
    pub(crate) fn refresh_code_sheet(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let tab = self.active_tab();
        let (draft, folder, request_name) = {
            let tab = tab.read(cx);
            (
                tab.draft(cx),
                tab.saved_folder,
                tab.saved_name.as_ref().map(|s| s.to_string()),
            )
        };
        // 生成的代码要等于真正发出去的请求：变量展开，但前置操作不在这里跑（它有副作用）
        let chain = collections::chain(cx, folder);
        let (draft, sources) = collections::effective_draft(cx, folder, draft);
        let has_pre_script = !sources.effective_pre_scripts(&draft.pre_script).is_empty();
        let env_id = tab.read(cx).effective_environment(cx);
        let draft = variables::resolve_for_env(cx, &chain, env_id, draft).draft;
        let disabled = settings::current(cx)
            .request
            .disabled_default_headers
            .clone();
        let sheet = self.ensure_code_sheet(window, cx);
        sheet.update(cx, |sheet, cx| {
            sheet.load(draft, request_name, disabled, has_pre_script, window, cx);
        });
    }

    /// Pins one tab to `env` (or releases it back to the global environment). The code drawer
    /// follows when it shows that tab.
    pub fn select_tab_environment(
        &mut self,
        id: TabId,
        env: TabEnvironment,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(ix) = self.tab_index(id, cx) else {
            return;
        };
        self.tabs[ix].update(cx, |tab, cx| tab.set_environment(env, cx));
        if self.open_tool == Some(ToolSection::CodeGen) && ix == self.active {
            self.refresh_code_sheet(window, cx);
        }
        cx.notify();
    }

    /// 标签栏环境切换器的动作：`None` 表示「不用环境」。
    pub fn select_environment(
        &mut self,
        id: Option<Ulid>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        variables::set_active_environment(cx, id);
        // 「生成代码」抽屉开着时，展开结果随环境变化，要立刻刷新，否则显示的是旧环境的请求
        if self.open_tool == Some(ToolSection::CodeGen) {
            self.refresh_code_sheet(window, cx);
        }
        cx.notify();
    }

    /// 切换器按钮上的文字：当前环境名，没有则「无环境」。
    pub fn environment_label(&self, cx: &App) -> SharedString {
        variables::variables(cx)
            .active_env()
            .map(|e| SharedString::from(e.name.clone()))
            .unwrap_or_else(|| tr!("env_switcher.none"))
    }
}

/// 持久化不可用 / 写入失败的顶部横幅（spec §9.4 / §11）：一行文字，不阻塞任何操作。
/// 用官方 `Alert` 的 banner 形态：图标、底色、边框都来自主题，不再手调透明度。
fn render_banner(text: String) -> impl IntoElement {
    Alert::error("store-banner", text).banner().xsmall()
}

impl Render for Workspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // 首帧 prepaint 把占位的 PANEL_MIN_SIZE 覆写成 Some(实测宽) 之后，归一化一次
        // （见 `panels_normalize_pending` 字段注释）。sizes 为空说明首帧还没画过——
        // 此时 `reset_panel` 会索引越界，留到下一次 render。
        if self.panels_normalize_pending && !self.sidebar_state.read(cx).sizes().is_empty() {
            self.panels_normalize_pending = false;
            self.reset_workspace_panels(cx);
        }
        self.sync_remote_origin_input_if_needed(window, cx);
        let sidebar_width = px(self.sidebar_width.unwrap_or(SIDEBAR_DEFAULT_WIDTH));
        // Dialog / Sheet / Notification 层由窗口根 Root 自动托管（GPUI Kit 0.7 起），这里不必再手动渲染。
        // 根元素持有焦点（track_focus）：给它 id + role，否则 gpui 会在日志里提示聚焦元素缺少 role
        let root = div()
            .id("workspace")
            .role(Role::Group)
            .aria_label(tr!("app.workspace_aria"))
            .key_context("Workspace")
            .track_focus(&self.focus_handle)
            .size_full()
            .flex()
            .flex_col()
            // 窗口底：标题栏、图标栏、卡片之间的缝都是这一层；卡片自己是 background
            .bg(cx.theme().title_bar)
            .text_color(cx.theme().foreground)
            .on_action(cx.listener(|this, _: &NewTab, window, cx| this.new_tab(window, cx)))
            .on_action(
                cx.listener(|this, _: &CloseTab, window, cx| this.close_active_tab(window, cx)),
            )
            .on_action(
                cx.listener(|this, _: &ToggleSidebar, window, cx| {
                    this.toggle_sidebar_in(window, cx)
                }),
            )
            .on_action(cx.listener(|this, _: &OpenHistory, window, cx| {
                this.open_history_panel_in(window, cx)
            }))
            .on_action(cx.listener(|this, _: &OpenClearHistory, window, cx| {
                this.open_clear_history_dialog(window, cx)
            }))
            .on_action(cx.listener(|this, _: &SendRequest, window, cx| {
                this.active_tab().update(cx, |tab, cx| tab.send(window, cx))
            }))
            .on_action(
                cx.listener(|this, _: &SaveRequest, window, cx| this.save_active(window, cx)),
            )
            .on_action(
                cx.listener(|this, _: &DuplicateTab, window, cx| this.duplicate_active(window, cx)),
            )
            .on_action(cx.listener(|this, _: &DiagnoseActiveTab, window, cx| {
                this.open_diagnostics_for_active(window, cx)
            }))
            .on_action(cx.listener(|this, _: &FindInResponse, window, cx| {
                this.active_tab()
                    .update(cx, |tab, cx| tab.find_in_response(window, cx))
            }))
            .on_action(cx.listener(|this, _: &CopyResponse, _, cx| {
                this.active_tab()
                    .update(cx, |tab, cx| tab.copy_active_response(cx))
            }))
            .on_action(cx.listener(|this, _: &ToggleResponseWrap, _, cx| {
                this.active_tab()
                    .update(cx, |tab, cx| tab.toggle_response_wrap(cx))
            }))
            .on_action(cx.listener(|this, _: &ToggleResponsePretty, window, cx| {
                this.active_tab()
                    .update(cx, |tab, cx| tab.toggle_active_pretty(window, cx))
            }))
            .on_action(
                cx.listener(|this, _: &OpenSettings, window, cx| this.open_settings(window, cx)),
            )
            .on_action(cx.listener(|this, _: &OpenGlobalHeaders, window, cx| {
                this.open_global_headers(window, cx)
            }))
            .on_action(cx.listener(|this, _: &OpenEnvironments, window, cx| {
                this.open_variables_sheet(SheetScope::Environment, None, window, cx)
            }))
            .on_action(cx.listener(|this, _: &OpenImportCurl, window, cx| {
                this.open_tool_section(ToolSection::ImportCurl, window, cx)
            }))
            .on_action(cx.listener(|this, _: &OpenTemplates, window, cx| {
                this.open_sidebar_section_in(SidebarSection::Templates, window, cx)
            }))
            .on_action(cx.listener(|this, _: &OpenCommandPalette, window, cx| {
                this.open_command_palette(window, cx)
            }));

        #[cfg(target_os = "macos")]
        let root = root
            .on_action(cx.listener(|_, _: &CloseWindow, window, cx| {
                let handle = window.window_handle();
                cx.defer(move |cx| {
                    let _ =
                        handle.update(cx, |_, window, cx| crate::close_window_if_main(window, cx));
                });
            }))
            .on_action(cx.listener(|_, _: &Minimize, window, _| window.minimize_window()))
            .on_action(cx.listener(|_, _: &Zoom, window, _| window.zoom_window()))
            .on_action(
                cx.listener(|_, _: &ToggleFullScreen, window, _| window.toggle_fullscreen()),
            );

        root.child(self.render_title_bar(window, cx))
            .when_some(banner(cx), |d, text| d.child(render_banner(text)))
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .items_stretch()
                    // Left icon rail sits outside the drawer clipping container so it stays
                    // exposed and clickable while the MCP Server drawer slides out from its edge.
                    .child(self.render_sidebar_rail(cx))
                    // Middle region bounded by the left and right fixed icon rails:
                    // the sidebar overlay (on narrow windows), Git/MCP drawers slide in from the
                    // left edge and tool drawers slide in from the right edge, leaving both rails
                    // permanently visible.
                    .child({
                        let middle_width = self.middle_width.clone();
                        let preferred_sidebar = self.preferred_sidebar_width();
                        let ws_weak = cx.entity().downgrade();
                        let sidebar_overlay =
                            !self.sidebar_collapsed && self.sidebar_uses_overlay();
                        let sidebar_docked = !self.sidebar_collapsed && !sidebar_overlay;
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .relative()
                            .overflow_hidden()
                            .items_stretch()
                            .child(
                                gpui_kit::canvas(
                                    move |bounds, window, cx| {
                                        let next: f32 = bounds.size.width.into();
                                        let prev = middle_width.get();
                                        let was_overlay =
                                            sidebar_uses_overlay(prev, preferred_sidebar);
                                        let now_overlay =
                                            sidebar_uses_overlay(next, preferred_sidebar);
                                        middle_width.set(next);
                                        if was_overlay != now_overlay {
                                            let ws_weak = ws_weak.clone();
                                            window.defer(cx, move |_, cx| {
                                                let _ = ws_weak.update(cx, |ws, cx| {
                                                    if !now_overlay {
                                                        ws.reset_workspace_panels(cx);
                                                    }
                                                    cx.notify();
                                                });
                                            });
                                        }
                                    },
                                    |_, _, _, _| {},
                                )
                                .absolute()
                                .top_0()
                                .left_0()
                                .size_full(),
                            )
                            .child(
                                div().flex_1().min_w_0().h_full().child(
                                    card_gap_resizable("workspace", Axis::Horizontal)
                                        .with_state(&self.sidebar_state)
                                        .on_resize(cx.listener(
                                            |this, state: &Entity<ResizableState>, _, cx| {
                                                this.on_sidebar_resized(state, cx)
                                            },
                                        ))
                                        .child(
                                            resizable_panel()
                                                .size(sidebar_width)
                                                // Keep sidebar width fixed when the container resizes
                                                .fixed()
                                                // spec §4.3：拖拽范围随两栏分类列改宽（老 workspace.json 里
                                                // < 280 的 sidebar_width 由 panel 的 min_w 自然夹住，不迁移）。
                                                .size_range(
                                                    px(SIDEBAR_MIN_WIDTH)..px(SIDEBAR_MAX_WIDTH),
                                                )
                                                .flex_none()
                                                .visible(sidebar_docked)
                                                .child(self.render_sidebar(window, cx)),
                                        )
                                        .child(
                                            resizable_panel().child(match self.main_view {
                                                MainViewMode::WorkspaceOverview => div()
                                                    .size_full()
                                                    .min_w_0()
                                                    .pb_3()
                                                    .when(sidebar_docked, |d| d.pl_1p5())
                                                    .child(
                                                        self.render_workspace_overview(window, cx),
                                                    )
                                                    .into_any_element(),
                                                MainViewMode::Requests => v_flex()
                                                    .size_full()
                                                    .min_w_0()
                                                    .gap_3()
                                                    .when(sidebar_docked, |d| d.pl_1p5())
                                                    .child(self.render_tab_strip(cx))
                                                    // Panes (each with its own title row) live in
                                                    // the dock area under the primary strip.
                                                    .child(
                                                        div()
                                                            .flex_1()
                                                            .min_h_0()
                                                            .min_w_0()
                                                            .child(self.dock_area.clone()),
                                                    )
                                                    .into_any_element(),
                                            }),
                                        ),
                                ),
                            )
                            .map(|container| {
                                let sidebar_motion = crate::ui::drawer_presence(
                                    "sidebar-overlay",
                                    sidebar_overlay,
                                    window,
                                    cx,
                                );
                                let container = container.when(sidebar_motion.should_render, |c| {
                                    c.child(self.render_sidebar_overlay(sidebar_motion, window, cx))
                                });
                                let git_motion = crate::ui::drawer_presence(
                                    "git-drawer",
                                    self.git_drawer_open,
                                    window,
                                    cx,
                                );
                                let container = container.when(git_motion.should_render, |c| {
                                    c.child(self.render_git_drawer(git_motion, cx))
                                });
                                let mcp_motion = crate::ui::drawer_presence(
                                    "mcp-server-drawer",
                                    self.mcp_server_open,
                                    window,
                                    cx,
                                );
                                let container = container.when(mcp_motion.should_render, |c| {
                                    c.child(self.render_mcp_server_drawer(mcp_motion, cx))
                                });
                                let drawer_motion = crate::ui::drawer_presence(
                                    "tool-drawer",
                                    self.open_tool.is_some(),
                                    window,
                                    cx,
                                );
                                let drawer_section = self.open_tool.or(self.last_open_tool);
                                container.when(drawer_motion.should_render, |container| {
                                    container.when_some(drawer_section, |c, section| {
                                        c.child(self.render_tool_drawer(section, drawer_motion, cx))
                                    })
                                })
                            })
                    })
                    // 与最左的图标栏对称，固定在最右、从不移动
                    .child(self.render_tool_rail(cx)),
            )
    }
}

/// 对比的一侧从哪来。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompareSource {
    History(Ulid),
    /// 当前标签的响应。
    Current,
}

/// 已解析好的一侧正文：当前响应在主线程就拿到了，历史正文要去后台读。
enum SideText {
    Ready(String),
    History(Ulid),
}

/// 改「保留条数」后多久才真正截断。
const HISTORY_LIMIT_DEBOUNCE: std::time::Duration = std::time::Duration::from_millis(1200);

/// 当前设置下的历史保留条数。
fn history_limit(cx: &App) -> usize {
    settings::current(cx).history.clamped().max_entries
}

/// The radio-like option rows of the clear-history dialog.
fn clear_history_options(
    selected: &Entity<HistoryRetention>,
    history: &[Arc<HistoryEntry>],
    now: i64,
    cx: &App,
) -> impl IntoElement {
    let chosen = *selected.read(cx);
    v_flex()
        .gap_2()
        .children(HistoryRetention::ALL.into_iter().map(|option| {
            let remove = option.removal_count(history, now);
            let keep = history.len() - remove;
            let label = match option {
                HistoryRetention::OlderThan7Days => tr!("dialog.clear_history.older_7d"),
                HistoryRetention::OlderThan30Days => tr!("dialog.clear_history.older_30d"),
                HistoryRetention::OlderThan90Days => tr!("dialog.clear_history.older_90d"),
                HistoryRetention::All => tr!("dialog.clear_history.all"),
            };
            let is_selected = option == chosen;
            let state = selected.clone();
            h_flex()
                .id(("clear-history-option", option as usize))
                .role(Role::RadioButton)
                .aria_label(label.clone())
                .aria_selected(is_selected)
                .gap_2()
                .px_3()
                .py_2()
                .items_center()
                .rounded(cx.theme().radius)
                .border_1()
                .border_color(if is_selected {
                    cx.theme().primary
                } else {
                    cx.theme().border
                })
                .when(is_selected, |d| d.bg(cx.theme().list_active))
                .hover(|d| d.bg(cx.theme().list_hover))
                .on_click(move |_, window, cx| {
                    state.update(cx, |s, cx| {
                        *s = option;
                        cx.notify();
                    });
                    window.refresh();
                })
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .child(label),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(tr!(
                            "dialog.clear_history.preview",
                            remove = remove,
                            keep = keep
                        )),
                )
        }))
}

#[cfg(test)]
mod tests {
    use getcat_core::model::{RequestDraft, SavedRequest, TabDraft, Ulid, WorkspaceState};

    use super::{Workspace, order_drafts};

    fn draft(id: Ulid) -> TabDraft {
        TabDraft {
            id,
            draft: RequestDraft::default(),
            saved_id: None,
            dirty: false,
            folder: None,
            environment: getcat_core::model::TabEnvironment::Inherit,
        }
    }

    #[test]
    fn order_follows_tab_order_and_appends_unlisted_by_id() {
        let a = Ulid::from_parts(1, 0);
        let b = Ulid::from_parts(2, 0);
        let c = Ulid::from_parts(3, 0);
        let missing = Ulid::from_parts(9, 0);
        let state = WorkspaceState {
            tab_order: vec![c, missing, a],
            active: Some(a),
            ..Default::default()
        };
        let (ordered, active) = order_drafts(&state, vec![draft(b), draft(a), draft(c)]);
        let ids: Vec<Ulid> = ordered.iter().map(|d| d.id).collect();
        assert_eq!(ids, vec![c, a, b]);
        assert_eq!(active, Some(a));
    }

    #[test]
    fn missing_active_falls_back_to_none() {
        let a = Ulid::from_parts(1, 0);
        let state = WorkspaceState {
            tab_order: vec![a],
            active: Some(Ulid::from_parts(5, 0)),
            ..Default::default()
        };
        let (ordered, active) = order_drafts(&state, vec![draft(a)]);
        assert_eq!(ordered.len(), 1);
        assert_eq!(active, None);
    }

    #[test]
    fn empty_state_keeps_drafts_sorted_by_id() {
        let a = Ulid::from_parts(1, 0);
        let b = Ulid::from_parts(2, 0);
        let (ordered, active) = order_drafts(&WorkspaceState::default(), vec![draft(b), draft(a)]);
        let ids: Vec<Ulid> = ordered.iter().map(|d| d.id).collect();
        assert_eq!(ids, vec![a, b]);
        assert_eq!(active, None);
    }

    #[test]
    fn titlebar_counterweights_balance_macos_windows_and_linux_decorations() {
        use super::{
            MAX_BUTTONS_PER_SIDE, WindowButton, WindowButtonLayout, WindowControls,
            compute_titlebar_counterweights, px,
        };
        let all_controls = WindowControls {
            minimize: true,
            maximize: true,
            fullscreen: true,
            window_menu: true,
        };
        // macOS: 80px left traffic lights -> 80px right counterweight.
        assert_eq!(
            compute_titlebar_counterweights(true, false, false, px(16.), false, all_controls, None),
            (px(0.), px(80.))
        );
        // Windows: 12px left padding, 3*34=102px right controls -> 90px left counterweight.
        assert_eq!(
            compute_titlebar_counterweights(
                false,
                false,
                false,
                px(16.),
                false,
                all_controls,
                None
            ),
            (px(90.), px(0.))
        );
        // Linux SSD (e.g. X11 without compositor / test window): 12px left padding, no buttons -> 12px right counterweight.
        assert_eq!(
            compute_titlebar_counterweights(false, true, false, px(16.), false, all_controls, None),
            (px(0.), px(12.))
        );
        // Linux CSD default (right min/max/close): 12px left padding, 102px right -> 90px left counterweight.
        assert_eq!(
            compute_titlebar_counterweights(false, true, false, px(16.), true, all_controls, None),
            (px(90.), px(0.))
        );
        // Linux CSD with GNOME left-side buttons ("close,minimize,maximize:"): 12+102=114px left -> 114px right counterweight.
        let left_layout = WindowButtonLayout {
            left: [
                Some(WindowButton::Close),
                Some(WindowButton::Minimize),
                Some(WindowButton::Maximize),
            ],
            right: [None; MAX_BUTTONS_PER_SIDE],
        };
        assert_eq!(
            compute_titlebar_counterweights(
                false,
                true,
                false,
                px(16.),
                true,
                all_controls,
                Some(left_layout)
            ),
            (px(0.), px(114.))
        );
        // Linux CSD tiling WM (only close supported on right): 12px left, 34px right -> 22px left counterweight.
        let close_only = WindowControls {
            minimize: false,
            maximize: false,
            fullscreen: false,
            window_menu: false,
        };
        assert_eq!(
            compute_titlebar_counterweights(false, true, false, px(16.), true, close_only, None),
            (px(22.), px(0.))
        );
    }

    #[gpui_kit::test]
    fn duplicate_saved_creates_copy_in_same_folder_and_opens_tab(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::state::collections::install(cx, None, false);
            crate::state::variables::install(cx, None, false);
            crate::state::settings::install(cx, None);
        });
        let (ws, cx) = cx.add_window_view(Workspace::new);
        let folder_id = cx.update(|_, cx| {
            ws.update(cx, |ws, cx| {
                ws.create_folder(None, "Users API", cx).unwrap()
            })
        });
        let orig_id = Ulid::generate();
        let orig = SavedRequest {
            id: orig_id,
            name: "Create User".into(),
            folder: Some(folder_id),
            group: None,
            source: None,
            draft: RequestDraft {
                url: "https://api.example.com/users".into(),
                ..RequestDraft::default()
            },
            examples: Vec::new(),
            created_at: 1000,
            updated_at: 1000,
        };
        cx.update(|_, cx| {
            ws.update(cx, |ws, cx| {
                ws.upsert_saved(orig, cx);
            });
        });

        let dup_id = cx
            .update(|window, cx| ws.update(cx, |ws, cx| ws.duplicate_saved(orig_id, window, cx)))
            .expect("duplicate_saved must return new id");
        assert_ne!(dup_id, orig_id);

        cx.read(|app| {
            let ws_ref = ws.read(app);
            assert_eq!(ws_ref.saved().len(), 2);
            let dup = ws_ref
                .saved()
                .iter()
                .find(|r| r.id == dup_id)
                .expect("duplicated request must exist");
            assert_eq!(dup.name, "Create User (Copy)");
            assert_eq!(dup.folder, Some(folder_id));
            assert_eq!(dup.draft.url, "https://api.example.com/users");
            assert_eq!(ws_ref.active_tab().read(app).saved_id, Some(dup_id));
        });
    }

    #[gpui_kit::test]
    fn multi_select_batch_move_and_delete(cx: &mut gpui_kit::TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::state::collections::install(cx, None, false);
            crate::state::variables::install(cx, None, false);
            crate::state::settings::install(cx, None);
        });
        let (ws, cx) = cx.add_window_view(Workspace::new);
        let target_folder = cx
            .update(|_, cx| ws.update(cx, |ws, cx| ws.create_folder(None, "Target", cx).unwrap()));
        let id1 = Ulid::generate();
        let id2 = Ulid::generate();
        let id3 = Ulid::generate();
        cx.update(|_, cx| {
            ws.update(cx, |ws, cx| {
                for (id, name) in [(id1, "Req 1"), (id2, "Req 2"), (id3, "Req 3")] {
                    ws.upsert_saved(
                        SavedRequest {
                            id,
                            name: name.into(),
                            folder: None,
                            group: None,
                            source: None,
                            draft: RequestDraft::default(),
                            examples: Vec::new(),
                            created_at: 1000,
                            updated_at: 1000,
                        },
                        cx,
                    );
                }
                ws.toggle_select_saved(id1, cx);
                ws.toggle_select_saved(id2, cx);
                assert_eq!(ws.selected_requests().len(), 2);
                // Toggling again removes and re-adds cleanly.
                ws.toggle_select_saved(id2, cx);
                assert_eq!(ws.selected_requests().len(), 1);
                ws.toggle_select_saved(id2, cx);
                assert_eq!(ws.selected_requests().len(), 2);

                ws.move_selected_saved_to_folder(Some(target_folder), cx);
                assert!(ws.selected_requests().is_empty());
            });
        });

        cx.read(|app| {
            let ws_ref = ws.read(app);
            assert_eq!(
                ws_ref.saved().iter().find(|r| r.id == id1).unwrap().folder,
                Some(target_folder)
            );
            assert_eq!(
                ws_ref.saved().iter().find(|r| r.id == id2).unwrap().folder,
                Some(target_folder)
            );
            assert_eq!(
                ws_ref.saved().iter().find(|r| r.id == id3).unwrap().folder,
                None
            );
        });

        cx.update(|_, cx| {
            ws.update(cx, |ws, cx| {
                ws.toggle_select_saved(id1, cx);
                ws.toggle_select_saved(id3, cx);
                ws.delete_selected_saved(cx);
                assert!(ws.selected_requests().is_empty());
            });
        });

        cx.read(|app| {
            let ws_ref = ws.read(app);
            let remaining: Vec<Ulid> = ws_ref.saved().iter().map(|r| r.id).collect();
            assert_eq!(remaining, vec![id2]);
        });
    }

    #[gpui_kit::test]
    fn pinned_tab_skips_close_active_tab_until_unpinned_and_persists(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::state::collections::install(cx, None, false);
            crate::state::variables::install(cx, None, false);
            crate::state::settings::install(cx, None);
        });
        let (ws, cx) = cx.add_window_view(Workspace::new);
        cx.update(|window, cx| {
            ws.update(cx, |ws, cx| ws.new_tab(window, cx));
        });

        let (first_id, second_id) = cx.read(|app| {
            let w = ws.read(app);
            assert_eq!(w.tab_count(), 2);
            (w.tab_at(0).read(app).id, w.tab_at(1).read(app).id)
        });

        cx.update(|window, cx| {
            ws.update(cx, |ws, cx| {
                ws.pin_tab(second_id, cx);
                assert!(ws.is_tab_pinned(second_id));
                assert_eq!(ws.workspace_state(cx).pinned_tabs, vec![second_id]);
                // Active tab is second_id (pinned): close_active_tab must skip it.
                ws.close_active_tab(window, cx);
                assert_eq!(ws.tab_count(), 2);
                assert!(ws.tab_index(second_id, cx).is_some());

                // Unpin first, then close_active_tab closes it.
                ws.unpin_tab(second_id, cx);
                assert!(!ws.is_tab_pinned(second_id));
                assert!(ws.workspace_state(cx).pinned_tabs.is_empty());
                ws.close_active_tab(window, cx);
            });
        });

        cx.read(|app| {
            let w = ws.read(app);
            assert_eq!(w.tab_count(), 1);
            assert_eq!(w.tab_at(0).read(app).id, first_id);
        });
    }
}
