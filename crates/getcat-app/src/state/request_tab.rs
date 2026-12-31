//! 一个请求 Tab 的全部状态：输入组件实体、响应状态、视图选择。

use std::cell::{Cell, RefCell};
use std::collections::{BTreeSet, HashSet};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use getcat_core::body::jsonc::pretty_jsonc;
use getcat_core::body::pretty::{pretty_json_to_text_doc, pretty_json_to_text_doc_cancellable};
use getcat_core::body::tier::{ViewTier, mib_label};
use getcat_core::body::xml_pretty::{pretty_xml_to_text_doc, pretty_xml_to_text_doc_cancellable};
use getcat_core::detect::{ContentKind, SNIFF_LEN};
use getcat_core::folders::effective::{EffectiveSources, ScriptUnit};
use getcat_core::graphql;
use getcat_core::http::{self, BodyStore, HttpResponse, RequestError, guess_content_type};
use getcat_core::model::{
    BodyKind, DiagSettings, GrpcSettings, HistoryEntry, HistoryResponse, KeyValue, LlmContentMode,
    LlmViewMode, McpSettings, Method, MqttSettings, PostOp, PreOp, RawFormat, RequestBadge,
    RequestDraft, RequestKind, RequestOptions, ResponseExample, S3Settings, ScriptSlot,
    SocketIoSettings, SplitDirection, StunTurnSettings, TabDraft, TabEnvironment, TabId, Ulid,
    WebDavSettings, WebRtcSettings, WsTemplate, now_ms,
};
use getcat_core::ops::{self, OpOutcome};
use getcat_core::pipeline;
use getcat_core::save_name;
use getcat_core::script::ScriptRunOutcome;
use getcat_core::sse::SseEventCategory;
use getcat_core::url::extract_path_params;
use getcat_core::ws;
// 显式导入而非 `use gpui_kit::*`：本文件内 `#[cfg(test)] mod tests { use super::*; #[test] .. }`
// 若通过通配符引入 `gpui_kit::test`（gpui 重导出的 `#[proc_macro_attribute]`），会与标准库的
// `#[test]` 属性同名冲突，导致该属性宏对自身生成的 `#[test]` 反复展开直至递归上限溢出。
use gpui_kit::component::dock::{BasePanel, Panel, PanelControl, PanelEvent, PanelState};
use gpui_kit::component::input::{EditorState, InputEvent, InputState, Search};
use gpui_kit::component::resizable::resizable_panel;
use gpui_kit::component::scroll::ScrollbarHandle as _;
use gpui_kit::component::text::TextViewState;
use gpui_kit::component::v_flex;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, AppContext, Axis, ClipboardItem, Context, Div, Entity, EventEmitter,
    FocusHandle, Focusable, Global, IntoElement, ParentElement, PathPromptOptions, Render,
    ScrollHandle, ScrollStrategy, SharedString, Styled, Subscription, Task,
    UniformListScrollHandle, Window, canvas, div, point, px,
};

use tokio::sync::mpsc;

use crate::bridge;
use crate::header_presets::{HeaderCategory, HeaderPreset};
use crate::i18n::{Locale, tr};
use crate::state::collections;
use crate::state::diagnostics::DiagSession;
use crate::state::graphql::{GqlSubState, GraphQlCompletions, SchemaSlot, SchemaStatus};
use crate::state::grpc::GrpcState;
use crate::state::mcp::{McpConnectRequested, McpInputs, McpLocalTab, McpSession};
use crate::state::mqtt::MqttState;
use crate::state::response::{
    CancelFlag, JSON_TABLE_SYNC_MAX_BYTES, JsonBodyMode, JsonTable, OpsReport,
    PRETTY_SYNC_REHYDRATE_MAX_BYTES, PostScriptContext, Prepared, ResponseState, ResponseView,
    SseLive, prepare_guarded_with_scripts,
};
use crate::state::response_filter::ResponseFilter;
use crate::state::settings;
use crate::state::socketio::SocketIoState;
use crate::state::storage::StorageState;
use crate::state::store::store;
use crate::state::stun_turn::StunTurnSession;
use crate::state::var_lsp::{GraphQlWithVarsCompletions, VariableLspProvider};
use crate::state::variables;
use crate::state::webrtc::WebRtcSession;
use crate::state::websocket::WsConn;
use crate::state::workspaces;
use crate::ui::auth_editor::{AuthEditor, AuthEditorEvent};
use crate::ui::kv_table::{KvPlaceholder, KvTable, KvTableEvent};
use crate::ui::ops_table::{OpsMode, OpsTable, OpsTableEvent};
use crate::ui::response_pane::SseLiveView;
use crate::ui::result_viewer::{
    MARKDOWN_RENDER_LIMIT, PreparedResult, ResultFormat, ResultViewerState, ViewMode,
    is_markdown_content_type, prepare_result,
};
use crate::ui::selectable_lines::LinesSelection;
use crate::ui::{card, card_gap_resizable, elapsed_tick_interval_for};

/// The URL scheme does not fit the request kind (shown under the URL bar, never auto-switched).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UrlKindHint {
    /// An HTTP request whose URL is ws:// or wss://.
    WsUrlInHttp,
    /// A WebSocket request whose URL is http:// or https://.
    HttpUrlInWs,
}

fn is_http_url(url: &str) -> bool {
    let bytes = url.trim_start().as_bytes();
    bytes
        .get(..7)
        .is_some_and(|p| p.eq_ignore_ascii_case(b"http://"))
        || bytes
            .get(..8)
            .is_some_and(|p| p.eq_ignore_ascii_case(b"https://"))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RequestSection {
    Params,
    Auth,
    Headers,
    Body,
    Ops,
    Scripts,
    Docs,
    Settings,
}

impl RequestSection {
    pub const ALL: [RequestSection; 8] = [
        RequestSection::Params,
        RequestSection::Auth,
        RequestSection::Headers,
        RequestSection::Body,
        RequestSection::Ops,
        RequestSection::Scripts,
        RequestSection::Docs,
        RequestSection::Settings,
    ];
    #[cfg(test)]
    pub fn index(self) -> usize {
        Self::ALL.iter().position(|s| *s == self).unwrap_or(0)
    }
    #[cfg(test)]
    pub fn from_index(ix: usize) -> Self {
        Self::ALL.get(ix).copied().unwrap_or(RequestSection::Params)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ScriptPhase {
    #[default]
    Pre,
    Post,
}

impl ScriptPhase {
    pub const ALL: [ScriptPhase; 2] = [ScriptPhase::Pre, ScriptPhase::Post];

    pub fn index(self) -> usize {
        Self::ALL.iter().position(|p| *p == self).unwrap_or(0)
    }

    pub fn from_index(ix: usize) -> Self {
        Self::ALL.get(ix).copied().unwrap_or(ScriptPhase::Pre)
    }
}

/// 鉴权模式；`ALL` 的顺序即下拉菜单里的顺序。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AuthMode {
    /// 沿文件夹祖先链继承（新请求默认）。
    #[default]
    Inherit,
    None,
    Bearer,
    Basic,
    Digest,
    ApiKey,
    AwsSigV4,
    OAuth2,
    JwtBearer,
}

impl AuthMode {
    pub const ALL: [AuthMode; 9] = [
        AuthMode::Inherit,
        AuthMode::None,
        AuthMode::Bearer,
        AuthMode::Basic,
        AuthMode::Digest,
        AuthMode::ApiKey,
        AuthMode::AwsSigV4,
        AuthMode::OAuth2,
        AuthMode::JwtBearer,
    ];
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResponseSection {
    Body,
    /// 响应头
    Headers,
    /// 高级信息：连接、连接安全、证书
    Advanced,
    Ops,
}

impl ResponseSection {
    /// 当前能看到的页签。「高级信息」只在有完成的响应时出现（连接与证书都挂在响应上）；
    /// 「操作」页签只在这次响应挂了前后置操作报告时出现（两边都没有启用的操作时不出现）。
    pub fn visible(has_advanced: bool, has_ops: bool) -> Vec<ResponseSection> {
        let mut sections = vec![ResponseSection::Body, ResponseSection::Headers];
        if has_advanced {
            sections.push(ResponseSection::Advanced);
        }
        if has_ops {
            sections.push(ResponseSection::Ops);
        }
        sections
    }
}

/// 连接安全检测的状态。
pub enum ProbeState {
    Idle,
    /// 持有任务：被替换即取消（只为持有，不读）
    Running(#[allow(dead_code)] Task<()>),
    Done(Result<http::ProbeReport, String>),
}

/// SSE response Body view modes; `ALL` matches the segmented control order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SseBodyMode {
    /// Concise extracted final answer text (falls back to `Events` for non-LLM streams).
    Text,
    /// Advanced structured inspector with collapsible left directory, split blocks, and usage.
    Advanced,
    /// Per-event list (`event` + `data`) with optional LLM category filter chips.
    Events,
    /// Raw `text/event-stream` wire payload.
    Raw,
}

impl SseBodyMode {
    pub const ALL: [SseBodyMode; 4] = [
        SseBodyMode::Text,
        SseBodyMode::Advanced,
        SseBodyMode::Events,
        SseBodyMode::Raw,
    ];

    pub fn index(self) -> usize {
        Self::ALL.iter().position(|m| *m == self).unwrap_or(0)
    }

    pub fn from_index(ix: usize) -> Self {
        Self::ALL.get(ix).copied().unwrap_or(SseBodyMode::Text)
    }

    pub fn label(self) -> SharedString {
        match self {
            SseBodyMode::Text => tr!("llm_view.mode_concise"),
            SseBodyMode::Advanced => tr!("llm_view.mode_advanced"),
            SseBodyMode::Events => tr!("response.sse_mode_events"),
            SseBodyMode::Raw => tr!("response.sse_mode_raw"),
        }
    }
}

/// Display mode for recognized non-streaming LLM JSON responses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LlmJsonMode {
    /// Extracted final answer only (rendered Markdown or plain text).
    #[default]
    Concise,
    /// Split Thinking / Tool Calls / Answer / Usage view with left directory.
    Advanced,
    /// Standard JSON source view (Pretty / Raw / Table + JSONPath filter).
    Source,
}

/// Navigation mode of the left directory rail in Advanced LLM view.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LlmOutlineNavMode {
    /// Render all sections in sequence; clicking a directory item scrolls to it.
    #[default]
    Continuous,
    /// Render only the selected section in focus.
    Focus,
}

/// Section identifier in the Advanced LLM response directory rail.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LlmSectionId {
    Thinking,
    /// 0-based index into `LlmReport::tool_calls`.
    ToolCall(usize),
    Refusal,
    Answer,
    Citations,
    Logprobs,
    Usage,
    Metadata,
    Ledger,
}

/// Ephemeral UI state for the Advanced LLM response view and Events filter chips.
#[derive(Clone)]
pub struct LlmAdvancedState {
    pub outline_collapsed: bool,
    pub nav_mode: LlmOutlineNavMode,
    pub active_section: Option<LlmSectionId>,
    pub think_raw: bool,
    pub answer_raw: bool,
    /// Tool call indices currently showing the parameter key-value table instead of JSON.
    pub tool_kv_mode: HashSet<usize>,
    /// Active category filter in the completed SSE Events list (`None` = All).
    pub event_filter: Option<SseEventCategory>,
    pub outline_scroll: ScrollHandle,
    pub content_scroll: ScrollHandle,
}

impl Default for LlmAdvancedState {
    fn default() -> Self {
        Self {
            outline_collapsed: false,
            nav_mode: LlmOutlineNavMode::Continuous,
            active_section: None,
            think_raw: false,
            answer_raw: false,
            tool_kv_mode: HashSet::new(),
            event_filter: None,
            outline_scroll: ScrollHandle::new(),
            content_scroll: ScrollHandle::new(),
        }
    }
}

impl LlmAdvancedState {
    /// Resets per-response selection/filter state while applying the default render preference.
    pub fn reset_for_response(&mut self, content_mode: LlmContentMode) {
        let plain = content_mode == LlmContentMode::Extracted;
        self.active_section = None;
        self.think_raw = plain;
        self.answer_raw = plain;
        self.tool_kv_mode.clear();
        self.event_filter = None;
        self.outline_scroll.set_offset(point(px(0.), px(0.)));
        self.content_scroll.set_offset(point(px(0.), px(0.)));
    }
}

/// Body 模式；`ALL` 的顺序就是模式条顺序（Postman 顺序）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BodyMode {
    None,
    FormData,
    FormUrlEncoded,
    Raw,
    Binary,
    GraphQl,
}

impl BodyMode {
    pub const ALL: [BodyMode; 6] = [
        BodyMode::None,
        BodyMode::FormData,
        BodyMode::FormUrlEncoded,
        BodyMode::Raw,
        BodyMode::Binary,
        BodyMode::GraphQl,
    ];
    pub fn index(self) -> usize {
        Self::ALL.iter().position(|m| *m == self).unwrap_or(0)
    }
    pub fn from_index(ix: usize) -> Self {
        Self::ALL.get(ix).copied().unwrap_or(BodyMode::None)
    }
}

/// Coalescing window for SSE live chunk delta pushes (20 Hz in default, ~30 Hz in quality).
const SSE_NOTIFY_INTERVAL: Duration = Duration::from_millis(50);
const SSE_NOTIFY_INTERVAL_QUALITY: Duration = Duration::from_millis(33);

/// Responses larger than 1 MiB schedule a debounced background heap trim when cleared or replaced.
const LARGE_RESPONSE_TRIM_BYTES: u64 = 1024 * 1024;
const HEAP_TRIM_DEBOUNCE: Duration = Duration::from_millis(300);

/// 文本 Body 超过此大小时提示改用文件 Body（spec §6.5）。
pub const BODY_HINT_BYTES: usize = 10 * 1024 * 1024;

pub fn body_hint_for(len: usize) -> Option<BodyHint> {
    (len > BODY_HINT_BYTES).then_some(BodyHint::TooLarge)
}

/// Body 区的非阻塞提示。存枚举而不是文案：切换界面语言后渲染时重新翻译。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BodyHint {
    /// raw 文本超过 [`BODY_HINT_BYTES`]。
    TooLarge,
    /// form-data 模式下用户自设了 Content-Type（发送时该头会被剔除，见 core::http）。
    FormDataContentType,
    /// 点了格式化，但 raw 请求体不是合法 JSON。下一次编辑就会被 `refresh_body_hint` 清掉。
    InvalidJson,
}

impl BodyHint {
    pub fn text(self) -> SharedString {
        match self {
            BodyHint::TooLarge => tr!(
                "request.hint_body_too_large",
                size = mib_label(BODY_HINT_BYTES as u64)
            ),
            BodyHint::FormDataContentType => tr!("request.hint_form_data_content_type"),
            BodyHint::InvalidJson => tr!("request.hint_invalid_json"),
        }
    }
}

/// 顶栏"复制"按钮的目标；tooltip 按它翻译。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CopyTarget {
    Body,
    /// 落盘响应：内存里只有前面的预览部分
    BodyPreview,
    Headers,
}

impl CopyTarget {
    pub fn tooltip(self) -> SharedString {
        match self {
            CopyTarget::Body => tr!("response.copy_body"),
            CopyTarget::BodyPreview => tr!("response.copy_body_preview"),
            CopyTarget::Headers => tr!("response.copy_headers"),
        }
    }
}

/// 工具栏右侧的一行提示。同样存枚举，渲染时翻译。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Notice {
    /// ⌘F 在 B / C 档（没有编辑器）。
    VirtualSearch,
    /// ⌘F 在 SSE 的事件列表视图（uniform_list，没有编辑器）。
    SseEventsSearch,
    NoResponse,
    BinarySearch,
    /// A 档但正文为空：`render_body_view` 这时画的是「响应体为空」占位而不是编辑器，
    /// 聚焦一个没渲染的元素没有任何反馈。
    EmptyBodySearch,
    SavedTo(PathBuf),
    SaveFailed(String),
    /// WebSocket 发送通道已满（对端收得太慢）
    WsBusy,
}

impl Notice {
    pub fn text(&self) -> SharedString {
        match self {
            Notice::VirtualSearch => tr!("notice.virtual_search"),
            Notice::SseEventsSearch => tr!("notice.sse_events_search"),
            Notice::NoResponse => tr!("notice.no_response"),
            Notice::BinarySearch => tr!("notice.binary_search"),
            Notice::EmptyBodySearch => tr!("notice.empty_body_search"),
            Notice::SavedTo(path) => tr!("notice.saved_to", path = path.display()),
            Notice::SaveFailed(error) => tr!("notice.save_failed", error = error),
            Notice::WsBusy => tr!("ws.busy"),
        }
    }
}

/// 编辑后到投递草稿的去抖：主线程只在窗口结束时做一次 `draft()` 快照（rope → String 拷贝），
/// 序列化与落盘都在写入线程；写入线程再按 500 ms 合并同一 Tab 的重复写入。
pub(crate) const DRAFT_DEBOUNCE: Duration = Duration::from_millis(300);

/// 上次"保存到文件"选择的目录（进程内记忆，不落盘）；下一次保存对话框从这里打开。
pub(crate) struct LastSaveDir(pub Option<PathBuf>);

impl Global for LastSaveDir {}

/// 保存对话框的起始目录：上次保存的目录，否则 home。
fn save_dialog_dir(cx: &App) -> PathBuf {
    cx.try_global::<LastSaveDir>()
        .and_then(|d| d.0.clone())
        .unwrap_or_else(|| std::env::home_dir().unwrap_or_default())
}

/// 当前的换行偏好 `(请求体, 响应体)`。
fn wrap_prefs(cx: &App) -> (bool, bool) {
    let s = settings::current(cx);
    (s.wrap_request_body, s.wrap_response_body)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct WsDetailKey {
    ix: usize,
    dropped: usize,
    generation: u64,
    mode: ViewMode,
    at_ms: u64,
    data_len: usize,
    kind: ws::WsKind,
}

/// 每次真正发出请求（`prepare` 通过、generation 自增）就加一的全局计数。
/// 只给「点发送时侧栏 logo 晃一下」用：logo 在 Workspace 里，而发送可能来自任意一个 Tab
/// 的按钮或快捷键，订阅每个 Tab 不如让 Workspace 观察这一个全局。
#[derive(Default)]
pub struct SendPulse(pub u64);

impl Global for SendPulse {}

/// Bumped whenever any tab crosses a layout breakpoint that affects workspace chrome
/// (such as `NARROW_PANE_WIDTH` for the tool-rail split toggle).
#[derive(Default)]
pub struct PaneLayoutPulse(pub u64);

impl Global for PaneLayoutPulse {}

/// Responsive density tier of the URL bar based on the tab's measured pane width.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum UrlBarDensity {
    Normal,
    Compact,
    Tight,
}

/// Below this pane width, the URL bar drops secondary chrome (shortcut badge, default Auto label)
/// so the URL text field keeps comfortable editing room.
pub(crate) const URL_BAR_COMPACT_WIDTH: f32 = 680.;
/// Below this pane width, the Save split button folds into a single menu trigger and the HTTP
/// options suffix moves into that menu.
pub(crate) const URL_BAR_TIGHT_WIDTH: f32 = 520.;

pub(crate) fn url_bar_density_for(width: f32) -> UrlBarDensity {
    if width <= 0. || width >= URL_BAR_COMPACT_WIDTH {
        UrlBarDensity::Normal
    } else if width >= URL_BAR_TIGHT_WIDTH {
        UrlBarDensity::Compact
    } else {
        UrlBarDensity::Tight
    }
}

/// Below this measured response-pane height, hide the inline 2-line timeline strip and empty
/// JSONPath filter bar so at least 4+ body lines stay visible on 800×520 windows.
pub(crate) const RESPONSE_COMPACT_HEIGHT: f32 = 260.;
/// Below this measured response-pane width, collapse verbose secondary labels (like "Save as Example").
pub(crate) const RESPONSE_NARROW_WIDTH: f32 = 560.;
/// Below this measured message-timeline height (WebSocket / MQTT / Socket.IO), opening a message
/// replaces the timeline list in-place instead of splitting vertically and colliding with the composer.
pub(crate) const PROTOCOL_COMPACT_TIMELINE_HEIGHT: f32 = 250.;

pub(crate) fn is_response_compact(height: f32) -> bool {
    height > 0. && height < RESPONSE_COMPACT_HEIGHT
}

pub(crate) fn is_response_narrow(width: f32) -> bool {
    width > 0. && width < RESPONSE_NARROW_WIDTH
}

pub(crate) fn use_detail_replace_mode(height: f32) -> bool {
    height > 0. && height < PROTOCOL_COMPACT_TIMELINE_HEIGHT
}

/// Lightweight provenance metadata for a tab opened from a history record; cleared once the
/// user re-sends or saves the request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryOrigin {
    pub timestamp_ms: i64,
    pub status: Option<u16>,
    pub status_label: Option<String>,
}

/// Bumped whenever something that counts as "running" starts or stops (a request goes in flight
/// or finishes, a WebSocket / MCP session opens or closes, diagnostics start or stop). The
/// workspace observes it to refresh the sidebar's running list and its elapsed-time ticker.
#[derive(Default)]
pub struct ActivityPulse(pub u64);

impl Global for ActivityPulse {}

pub(crate) fn bump_activity_pulse(cx: &mut App) {
    cx.default_global::<ActivityPulse>().0 += 1;
}

/// 最近一次已结束（成功或非取消失败）的请求历史队列：与 [`SendPulse`] 同款机制，
/// 任意 Tab 在 `apply_outcome` 里写入，`Workspace` 观察一次全局并通过只读引用
/// (`try_global` + `RefCell::borrow_mut`) 排空，避免 `global_mut` 再次触发 `observe_global` 死循环。
#[derive(Default)]
pub struct CompletedRequest(pub std::cell::RefCell<Vec<HistoryEntry>>);

impl Global for CompletedRequest {}

/// Cross-entity queue for saved response example mutations and example-vs-current diffs,
/// drained by `Workspace` using the same `try_global` + `RefCell::borrow_mut` pattern as
/// [`CompletedRequest`].
#[derive(Debug, Clone)]
pub enum ExampleAction {
    Save {
        saved_id: Ulid,
        example: ResponseExample,
    },
    Delete {
        saved_id: Ulid,
        example_id: Ulid,
    },
    CompareWithCurrent {
        example: ResponseExample,
    },
}

#[derive(Default)]
pub struct ExampleActionQueue(pub std::cell::RefCell<Vec<ExampleAction>>);

impl Global for ExampleActionQueue {}

/// Snapshot of raw (unresolved) request metadata captured before sending a non-HTTP operation,
/// so history entries always preserve `{{var}}` templates and never leak secret values.
#[derive(Clone)]
pub(crate) struct HistoryContext {
    pub draft: RequestDraft,
    pub folder: Option<Ulid>,
    pub saved_id: Option<Ulid>,
    pub saved_name: Option<String>,
    pub env_id: Option<Ulid>,
    pub env_name: Option<String>,
    pub workspace_token: workspaces::WorkspaceToken,
}

/// Optional response payload snapshot attached to a non-HTTP history entry.
pub(crate) type HistoryBody<'a> = (&'a [u8], Option<String>, Vec<(String, String)>);

/// Enqueues a non-HTTP (or dual-mode storage) history entry onto [`CompletedRequest`], honoring
/// the user's `history.save_responses` and `history.max_body_kb` settings when `body` is provided.
#[allow(clippy::too_many_arguments)]
pub(crate) fn push_protocol_history(
    ctx: HistoryContext,
    status: Option<u16>,
    status_label: Option<String>,
    detail: Option<String>,
    duration_ms: u64,
    body: Option<HistoryBody<'_>>,
    error: Option<String>,
    cx: &mut App,
) {
    if !workspaces::is_token_current(cx, ctx.workspace_token) {
        return;
    }
    let id = Ulid::generate();
    let body_len = body.as_ref().map(|(b, _, _)| b.len() as u64);
    let response = if let Some((bytes, content_type, headers)) = body {
        let history = &settings::current(cx).history;
        if history.save_responses {
            let max_bytes = history.max_body_bytes();
            let end = bytes.len().min(max_bytes);
            let slice = &bytes[..end];
            let truncated = end < bytes.len();
            let body_file = !slice.is_empty();
            if body_file && let Some(store) = store(cx) {
                store.write_history_body(id, slice.to_vec());
            }
            Some(HistoryResponse {
                content_type,
                headers,
                body_file,
                truncated,
            })
        } else {
            None
        }
    } else {
        None
    };
    let entry = HistoryEntry {
        id,
        timestamp: now_ms(),
        draft: ctx.draft,
        status,
        duration_ms,
        body_len,
        error,
        folder: ctx.folder,
        response,
        saved_id: ctx.saved_id,
        saved_name: ctx.saved_name,
        env_id: ctx.env_id,
        env_name: ctx.env_name,
        is_sse: false,
        schedule_id: None,
        schedule_name: None,
        status_label,
        detail,
    };
    cx.default_global::<CompletedRequest>()
        .0
        .borrow_mut()
        .push(entry);
}

pub struct RequestTab {
    /// Tab 的稳定标识：也是草稿文件名 `drafts/<id>.json`。
    pub id: TabId,
    /// 来自哪条已保存请求（保存 / 从侧栏打开时设置；该请求被删除时清空）。
    pub saved_id: Option<Ulid>,
    /// 已保存请求的名字：有则作为 Tab 标题。
    pub saved_name: Option<SharedString>,
    /// Set when this tab was opened as a snapshot copy from the History list; cleared on send/save.
    pub history_origin: Option<HistoryOrigin>,
    /// 还没保存的请求在标题行里起的名字：只记在这个 Tab 上（不落盘），
    /// 有则作为 Tab 标题，首次保存时作为名字对话框的默认值；保存后清空。
    pub pending_name: Option<SharedString>,
    /// 对应已保存请求所在的文件夹（文件夹变量按它的祖先链取）；未保存 / 未归类为 None。
    /// 缓存在 Tab 上是因为 ⌘⏎ 的 listener 在 `Workspace::update` 内部 `update` 本实体，
    /// 这里没法回读 Workspace（重入会 panic）。同步点与 `saved_name` 相同。
    pub saved_folder: Option<Ulid>,
    /// Environment override of this tab; by default it follows the workspace's active one.
    /// Persisted in the tab draft, not in the saved request.
    pub environment: TabEnvironment,
    /// 自上次保存以来是否有改动；Tab 标题前显示圆点。
    pub dirty: bool,
    /// HTTP method; also used for the WebSocket handshake (always GET on the wire).
    pub method: Method,
    /// Which session UI this tab shows (HTTP, WebSocket or MCP).
    pub kind: RequestKind,
    /// MCP connection settings, saved with the request.
    pub mcp_settings: McpSettings,
    /// Network diagnostics configuration, saved with the request.
    pub diag_settings: DiagSettings,
    /// URL text at the moment the user dismissed the URL/kind mismatch hint; the hint stays
    /// hidden until the URL changes.
    url_hint_dismissed: Option<String>,
    pub url: Entity<InputState>,
    /// 发送前校验失败的错误（URL 非法 / Header 非法 / 未选文件），显示在 URL 栏下方（spec §11）；
    /// 存错误本身，渲染时按当前语言翻译。
    pub prepare_error: Option<RequestError>,
    /// 上一次发送时没能解析的变量名（URL 栏下方 warning）；每次发送重算，与 `prepare_error`
    /// 同步清空（改 URL、载入草稿）。
    pub unresolved_vars: BTreeSet<String>,
    /// 前置 / 后置操作表：与 [`crate::ui::ops_table::OpsTable`] 一一对应的子实体。
    pub pre_ops: Entity<OpsTable>,
    pub post_ops: Entity<OpsTable>,
    /// JavaScript pre/post script state & lazy editors.
    pub script_phase: ScriptPhase,
    pub pre_script_enabled: bool,
    pub post_script_enabled: bool,
    pub pre_script_editor: Option<Entity<EditorState>>,
    pre_script_sub: Option<Subscription>,
    pub post_script_editor: Option<Entity<EditorState>>,
    post_script_sub: Option<Subscription>,
    /// 本次发送的前置结果，等响应到达后并进 `Done.ops` / `Failed.ops`。
    pre_results: Vec<(PreOp, OpOutcome)>,
    pre_scripts: Vec<ScriptRunOutcome>,
    /// 本次发送的后置操作快照（期望值已替换）：请求失败时 `apply_outcome` 据它把每条
    /// 标成「请求失败，未执行」。生命周期与 `pre_results` 相同（send 写入，apply_outcome /
    /// cancel / clear_response 清掉）。
    sent_post_ops: Vec<PostOp>,
    sent_post_scripts: Vec<ScriptUnit>,
    /// 本次发送前的原始草稿快照（未展开 `{{var}}`，不落盘明文 secret）与发出的时刻，
    /// 供 `apply_outcome` 组装历史记录。
    sent_draft: Option<RequestDraft>,
    sent_at: Option<Instant>,
    /// Environment the in-flight request was sent with: extracted values must land in that
    /// environment even if the tab's environment is switched while the request is running.
    sent_env: Option<Ulid>,
    /// 鉴权编辑器（与文件夹设置面板共用）。
    pub auth: Entity<AuthEditor>,
    pub path_params: Entity<KvTable>,
    pub params: Entity<KvTable>,
    pub headers: Entity<KvTable>,
    /// Workspace global header names (lowercased) disabled for this specific request.
    pub disabled_global_headers: Vec<String>,
    /// Optional Markdown documentation preserved across draft edits.
    pub description: String,
    /// Lazy Markdown documentation editor synced with `description`.
    pub docs_editor: Option<Entity<EditorState>>,
    docs_editor_sub: Option<Subscription>,
    /// Whether the Docs tab shows rendered Markdown preview instead of the raw editor.
    pub docs_preview: bool,
    /// Cached Markdown preview state for the Docs tab.
    pub docs_preview_view: Option<Entity<TextViewState>>,
    /// Scroll handle for the Docs Markdown preview.
    pub docs_preview_scroll: ScrollHandle,
    /// Saved response examples attached to the linked `SavedRequest` (empty when unsaved).
    pub saved_examples: Vec<ResponseExample>,
    /// 常用 HTTP 请求头浮层面板开关与检索状态（会话态，不落盘）。
    pub header_presets_open: bool,
    pub header_preset_category: Option<HeaderCategory>,
    pub header_preset_search: Option<Entity<InputState>>,
    header_preset_search_sub: Option<Subscription>,
    pub header_preset_scroll: ScrollHandle,
    pub form: Entity<KvTable>,
    pub form_data: Entity<KvTable>,
    pub body_mode: BodyMode,
    pub raw_format: RawFormat,
    /// 请求选项（协议 / TLS / 连接安全 / 实验性），随请求保存（进 `draft()`）。
    pub options: RequestOptions,
    /// 连接安全检测的结果（请求选项开启时，响应完成后在后台跑）。
    pub probe: ProbeState,
    /// binary Body：所选文件路径与大小（大小只用于显示）。
    pub file_path: Option<PathBuf>,
    pub file_size: Option<u64>,
    /// 非阻塞的 Body 提示：raw 模式下是文本过大提示，form-data 模式下是 Content-Type 冲突提示。
    pub body_hint: Option<BodyHint>,
    /// GraphQL 模式的查询与变量编辑器；查询编辑器挂着按 schema 补全的提供者。
    pub gql_query: Option<Entity<EditorState>>,
    gql_query_sub: Option<Subscription>,
    pub gql_variables: Option<Entity<EditorState>>,
    gql_variables_sub: Option<Subscription>,
    pub gql_operation_name: Option<Entity<InputState>>,
    pub(crate) gql_operation_name_sub: Option<Subscription>,
    pub gql_schema: SchemaStatus,
    gql_slot: SchemaSlot,
    gql_task: Option<Task<()>>,
    pub gql_sub: GqlSubState,
    /// WebSocket 会话（URL 为 ws:// / wss:// 时使用；会话内，不落盘）
    pub ws: WsConn,
    /// MCP debugging session (MCP requests; session only, not saved).
    pub mcp: Option<Entity<McpSession>>,
    mcp_subs: Vec<Subscription>,
    /// Whether the MCP console shows the settings band.
    pub mcp_settings_open: bool,
    /// Lazy Stdio & `mcp.json` import inputs for MCP tabs.
    pub mcp_inputs: Option<McpInputs>,
    /// Active sub-tab in the MCP settings band when `transport == Stdio`.
    pub mcp_local_tab: McpLocalTab,
    /// Whether the remote MCP settings band is showing the `Import JSON` sub-tab.
    pub mcp_remote_import: bool,
    /// Network diagnostics session (Diagnostics requests; session only, not saved).
    pub diag: DiagSession,
    pub grpc_settings: GrpcSettings,
    pub grpc_state: GrpcState,
    pub socketio_settings: SocketIoSettings,
    pub socketio_state: SocketIoState,
    pub mqtt_settings: MqttSettings,
    pub mqtt_state: MqttState,
    pub stun_turn_settings: StunTurnSettings,
    pub stun_turn_state: StunTurnSession,
    pub webrtc_settings: WebRtcSettings,
    pub webrtc_state: WebRtcSession,
    pub s3_settings: S3Settings,
    pub webdav_settings: WebDavSettings,
    pub storage_state: StorageState,
    /// WebSocket message timeline scroll state (vertical + horizontal).
    pub ws_timeline_scroll: UniformListScrollHandle,
    /// WebSocket handshake sidebar scroll state.
    pub ws_handshake_scroll: ScrollHandle,
    /// WebSocket 消息编辑器
    pub ws_composer: Option<Entity<EditorState>>,
    ws_composer_sub: Option<Subscription>,
    /// Non-blocking hint shown when formatting invalid JSON in the WebSocket composer.
    pub ws_composer_invalid_json: bool,
    /// Search box above the WebSocket timeline (session only).
    pub ws_filter_input: Option<Entity<InputState>>,
    ws_filter_sub: Option<Subscription>,
    /// WebSocket 消息模板（随请求落盘）
    pub ws_templates: Vec<WsTemplate>,
    /// Read-only result viewer for the selected WebSocket message.
    pub ws_detail_viewer: ResultViewerState,
    pub ws_detail_mode: ViewMode,
    /// Whether the WebSocket message detail pane is open (kept separate from `ws.selected` so
    /// "Back to messages" in compact mode preserves the highlighted row in the list).
    pub ws_detail_open: bool,
    /// Whether the WebSocket composer editor is collapsed (draft text is preserved).
    pub ws_composer_collapsed: bool,
    /// Measured height of the WebSocket timeline/detail region; drives replace-list mode.
    pub ws_timeline_height: Rc<Cell<f32>>,
    pub(crate) ws_detail_cache: RefCell<Option<(WsDetailKey, PreparedResult)>>,
    ws_detail_synced: Option<(Option<WsDetailKey>, bool)>,
    body_editor: Option<Entity<EditorState>>,
    body_editor_language: &'static str,
    body_editor_sub: Option<Subscription>,
    response_editor: Option<Entity<EditorState>>,
    response_editor_language: &'static str,
    /// Whether this tab is currently the active tab in its dock pane (defaults to true for
    /// standalone tabs outside a dock).
    is_active: bool,
    /// 已套用到编辑器上的换行开关 `(请求体, 响应体)`。偏好是全局的，但 `set_soft_wrap`
    /// 只能在有 `Window` 时调用，所以由 `render` 比对这份缓存来补齐——任何一个 Tab
    /// 改了偏好，其余 Tab 下一帧自动跟上，不需要 Workspace 逐个广播。
    pub(crate) applied_wrap: (bool, bool),
    pub request_section: RequestSection,
    pub response_section: ResponseSection,
    pub pretty: bool,
    /// True when `pretty` was automatically turned off because a JSON response exceeded
    /// `PRETTY_AUTO_MAX_BYTES`; cleared once the user explicitly toggles Pretty/Raw or when a
    /// smaller JSON response restores Pretty mode.
    pretty_auto_deferred: bool,
    /// SSE 响应 Body 区当前的视图；跨请求保持（会话内的用户偏好）。
    pub sse_mode: SseBodyMode,
    /// Whether SSE `Text` / LLM JSON `Concise` mode (and live SSE streaming) renders as Markdown.
    pub sse_markdown: bool,
    /// Active display mode for recognized non-streaming LLM JSON responses.
    pub llm_json_mode: LlmJsonMode,
    /// Ephemeral UI state for the Advanced LLM view (directory rail, focus mode, toggles).
    pub llm_adv: LlmAdvancedState,
    /// Effective `llm_parse_think_tags` resolved from per-request override + global settings.
    pub(crate) llm_parse_think_tags_cached: bool,
    /// True if the user manually switched LLM/SSE mode while the current request was in flight.
    llm_mode_touched_in_flight: bool,
    /// 请求 / 响应分栏方向；由 Workspace 统一设置（工作区级设置，随 workspace.json 持久化）。
    pub split: SplitDirection,
    /// B/C 档行视图的滚动位置；新响应到达时回到顶部。
    pub body_scroll: UniformListScrollHandle,
    /// SSE 实时流式视图的滚动句柄；新分片到达时在贴底状态下自动跟随滚动。
    pub sse_live_scroll: ScrollHandle,
    /// Scroll handle for rendered Markdown response previews.
    pub md_scroll: ScrollHandle,
    /// Headers 页面的整页滚动句柄；新响应到达 / 清空时回到顶部。
    pub headers_scroll: ScrollHandle,
    /// 高级信息页面的整页滚动句柄；新响应到达 / 清空时回到顶部。
    pub advanced_scroll: ScrollHandle,
    pub(crate) diagnostics_expanded: bool,
    /// B/C 档行视图的文本选择参与者（窗口级选择引擎的稳定句柄）
    pub lines_selection: LinesSelection,
    pub response: ResponseState,
    /// 工具栏右侧的一行提示（保存结果、搜索不可用等）；重新发送时清空。
    pub notice: Option<Notice>,
    /// Body 页的 JSONPath 过滤。
    pub(crate) filter: ResponseFilter,
    pub generation: u64,
    /// 去抖中的草稿写入任务；每次改动替换（drop 即取消旧计时器）。
    draft_save: Option<Task<()>>,
    /// On-demand background JSON pretty-printing task (for >16 MiB responses or large rehydration);
    /// dropping it cancels the worker at the next checkpoint.
    pretty_task: Option<(Task<()>, CancelFlag)>,
    json_table_task: Option<(Task<()>, CancelFlag)>,
    /// Debounced background heap-trim task after clearing or replacing a large response.
    heap_trim_task: Option<Task<()>>,
    /// Focus target of the dock panel this tab lives in.
    focus_handle: FocusHandle,
    /// Width of the pane this tab was last drawn in; written during prepaint.
    pane_width: Rc<Cell<f32>>,
    /// Width of the request pane card inside this tab; written during prepaint so section tabs
    /// can fold deterministically into a "More" menu when squeezed (e.g., side-by-side split).
    request_pane_width: Rc<Cell<f32>>,
    /// Last measured `(width, height)` of the response pane card; drives compact layout mode.
    response_pane_size: Rc<Cell<(f32, f32)>>,
    /// When true, the HTTP response card expands to fill the tab while hiding the request card.
    pub(crate) response_maximized: bool,
    /// When true in compact response mode, keeps the empty JSONPath filter bar expanded.
    pub(crate) filter_bar_expanded: bool,
    _subs: Vec<Subscription>,
}

impl RequestTab {
    pub fn new(id: TabId, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let url = cx.new(|cx| InputState::new(window, cx).placeholder(tr!("url_bar.placeholder")));
        let path_params = cx.new(|cx| KvTable::new_locked(KvPlaceholder::Param, window, cx));
        let params = cx.new(|cx| KvTable::new_empty(KvPlaceholder::Param, window, cx));
        let headers = cx.new(|cx| KvTable::new_empty(KvPlaceholder::Header, window, cx));
        let form = cx.new(|cx| KvTable::new_empty(KvPlaceholder::Field, window, cx));
        let form_data =
            cx.new(|cx| KvTable::new_empty(KvPlaceholder::Field, window, cx).file_capable(true));
        let me = cx.entity().downgrade();
        let me_for_pre_ops = me.clone();
        let me_for_post_ops = me.clone();
        let pre_ops = cx.new(|cx| {
            OpsTable::new_empty(OpsMode::Pre, window, cx).scope_availability(move |cx| {
                me_for_pre_ops.upgrade().map_or((true, true), |t| {
                    let tab = t.read(cx);
                    (
                        tab.effective_environment(cx).is_some(),
                        tab.saved_folder.is_some(),
                    )
                })
            })
        });
        let post_ops = cx.new(|cx| {
            OpsTable::new_empty(OpsMode::Post, window, cx).scope_availability(move |cx| {
                me_for_post_ops.upgrade().map_or((true, true), |t| {
                    let tab = t.read(cx);
                    (
                        tab.effective_environment(cx).is_some(),
                        tab.saved_folder.is_some(),
                    )
                })
            })
        });
        let wrap = wrap_prefs(cx);
        // 「继承」说明与「手写头顶掉鉴权」都要读本 Tab 的状态：闭包里拿弱引用回读
        let me_for_headers = me.clone();
        let auth = cx.new(|cx| {
            AuthEditor::new(window, cx)
                .inherit_note(move |cx| {
                    let folder = me.upgrade().and_then(|t| t.read(cx).saved_folder);
                    inherited_auth_note(folder, cx)
                })
                .header_written(move |name, cx| {
                    me_for_headers.upgrade().is_some_and(|t| {
                        t.read(cx)
                            .headers
                            .read(cx)
                            .has_enabled_key_ignore_ascii_case(name, cx)
                    })
                })
        });

        let gql_slot: SchemaSlot = Rc::new(RefCell::new(None));
        let ws_detail_viewer = ResultViewerState::new(window, cx);
        let filter = ResponseFilter::new();

        // 任何会改变 draft() 的用户操作都经 mark_dirty（置脏 + 去抖写草稿）
        let subs = vec![
            cx.subscribe_in(&url, window, Self::on_url_event),
            cx.subscribe_in(&path_params, window, |this, _, _: &KvTableEvent, _, cx| {
                this.mark_dirty(cx)
            }),
            cx.subscribe_in(&params, window, |this, _, _: &KvTableEvent, _, cx| {
                this.mark_dirty(cx)
            }),
            // Headers 改动可能新增 / 删除 Content-Type，form-data 的冲突提示要跟着重算
            cx.subscribe_in(&headers, window, |this, _, _: &KvTableEvent, _, cx| {
                this.refresh_body_hint(cx);
                this.mark_dirty(cx)
            }),
            cx.subscribe_in(&form, window, |this, _, _: &KvTableEvent, _, cx| {
                this.mark_dirty(cx)
            }),
            cx.subscribe_in(&form_data, window, |this, _, _: &KvTableEvent, _, cx| {
                this.mark_dirty(cx)
            }),
            cx.subscribe_in(&pre_ops, window, |this, _, _: &OpsTableEvent, _, cx| {
                this.mark_dirty(cx)
            }),
            cx.subscribe_in(&post_ops, window, |this, _, _: &OpsTableEvent, _, cx| {
                this.mark_dirty(cx)
            }),
            cx.subscribe_in(&auth, window, |this, _, _: &AuthEditorEvent, _, cx| {
                this.mark_dirty(cx)
            }),
            // Refresh placeholders cached inside materialized InputState entities on locale switch.
            cx.observe_global_in::<Locale>(window, |this, window, cx| {
                this.sync_url_placeholder(window, cx);
                if let Some(input) = &this.filter.input {
                    input.update(cx, |state, cx| {
                        state.set_placeholder(tr!("response.filter_placeholder"), window, cx)
                    });
                }
                if let Some(search) = &this.header_preset_search {
                    search.update(cx, |state, cx| {
                        state.set_placeholder(tr!("headers_presets.search_placeholder"), window, cx)
                    });
                }
                if let Some(ws_filter) = &this.ws_filter_input {
                    ws_filter.update(cx, |state, cx| {
                        state.set_placeholder(tr!("ws.filter_placeholder"), window, cx)
                    });
                }
                if let Some(mcp_inputs) = &this.mcp_inputs {
                    mcp_inputs.command_line.update(cx, |state, cx| {
                        state.set_placeholder(tr!("mcp.command_placeholder"), window, cx)
                    });
                    mcp_inputs.cwd.update(cx, |state, cx| {
                        state.set_placeholder(tr!("mcp.cwd_placeholder"), window, cx)
                    });
                }
                if let Some(editor) = &this.docs_editor {
                    editor.update(cx, |state, cx| {
                        state.set_placeholder(tr!("docs_auth_ui.docs_placeholder"), window, cx)
                    });
                }
                this.sync_graphql_placeholders(window, cx);
                this.sync_mqtt_placeholders(window, cx);
                this.sync_socketio_placeholders(window, cx);
                this.sync_stun_turn_placeholders(window, cx);
                this.sync_webrtc_placeholders(window, cx);
            }),
        ];
        // body 编辑器内的 ⌘⏎ 由全局 SendRequest 动作处理（见 main.rs 的 bind_keys），不在此订阅

        let mut tab = Self {
            id,
            saved_id: None,
            saved_name: None,
            pending_name: None,
            saved_folder: None,
            history_origin: None,
            environment: TabEnvironment::Inherit,
            dirty: false,
            method: Method::Get,
            kind: RequestKind::Http,
            mcp_settings: McpSettings::default(),
            diag_settings: DiagSettings::default(),
            grpc_settings: GrpcSettings::default(),
            grpc_state: GrpcState::default(),
            socketio_settings: SocketIoSettings::default(),
            socketio_state: SocketIoState::default(),
            mqtt_settings: MqttSettings::default(),
            mqtt_state: MqttState::default(),
            stun_turn_settings: StunTurnSettings::default(),
            stun_turn_state: StunTurnSession::default(),
            webrtc_settings: WebRtcSettings::default(),
            webrtc_state: WebRtcSession::default(),
            s3_settings: S3Settings::default(),
            webdav_settings: WebDavSettings::default(),
            storage_state: StorageState::default(),
            url_hint_dismissed: None,
            url,
            prepare_error: None,
            unresolved_vars: BTreeSet::new(),
            pre_ops,
            post_ops,
            script_phase: ScriptPhase::Pre,
            pre_script_enabled: true,
            post_script_enabled: true,
            pre_script_editor: None,
            pre_script_sub: None,
            post_script_editor: None,
            post_script_sub: None,
            pre_results: Vec::new(),
            pre_scripts: Vec::new(),
            sent_post_ops: Vec::new(),
            sent_post_scripts: Vec::new(),
            sent_draft: None,
            sent_at: None,
            sent_env: None,
            auth,
            path_params,
            params,
            headers,
            disabled_global_headers: Vec::new(),
            description: String::new(),
            docs_editor: None,
            docs_editor_sub: None,
            docs_preview: false,
            docs_preview_view: None,
            docs_preview_scroll: ScrollHandle::new(),
            saved_examples: Vec::new(),
            header_presets_open: false,
            header_preset_category: None,
            header_preset_search: None,
            header_preset_search_sub: None,
            header_preset_scroll: ScrollHandle::new(),
            form,
            form_data,
            body_mode: BodyMode::None,
            raw_format: RawFormat::Json,
            options: RequestOptions::default(),
            probe: ProbeState::Idle,
            file_path: None,
            file_size: None,
            body_hint: None,
            gql_query: None,
            gql_query_sub: None,
            gql_variables: None,
            gql_variables_sub: None,
            gql_operation_name: None,
            gql_operation_name_sub: None,
            gql_schema: SchemaStatus::Idle,
            gql_slot,
            gql_task: None,
            gql_sub: GqlSubState::default(),
            ws: WsConn::default(),
            ws_timeline_scroll: UniformListScrollHandle::new(),
            ws_handshake_scroll: ScrollHandle::new(),
            ws_composer: None,
            ws_composer_sub: None,
            ws_composer_invalid_json: false,
            ws_filter_input: None,
            ws_filter_sub: None,
            mcp: None,
            mcp_subs: Vec::new(),
            mcp_settings_open: false,
            mcp_inputs: None,
            mcp_local_tab: McpLocalTab::default(),
            mcp_remote_import: false,
            diag: DiagSession::default(),
            ws_templates: Vec::new(),
            ws_detail_viewer,
            ws_detail_mode: ViewMode::Formatted,
            ws_detail_open: false,
            ws_composer_collapsed: false,
            ws_timeline_height: Rc::new(Cell::new(0.)),
            ws_detail_cache: RefCell::new(None),
            ws_detail_synced: None,
            body_editor: None,
            body_editor_language: RawFormat::Json.editor_language(),
            body_editor_sub: None,
            response_editor: None,
            response_editor_language: "text",
            is_active: true,
            applied_wrap: wrap,
            request_section: RequestSection::Params,
            response_section: ResponseSection::Body,
            pretty: true,
            pretty_auto_deferred: false,
            sse_mode: SseBodyMode::Text,
            sse_markdown: true,
            llm_json_mode: LlmJsonMode::Concise,
            llm_adv: LlmAdvancedState::default(),
            llm_parse_think_tags_cached: true,
            llm_mode_touched_in_flight: false,
            split: SplitDirection::Vertical,
            body_scroll: UniformListScrollHandle::new(),
            sse_live_scroll: ScrollHandle::new(),
            md_scroll: ScrollHandle::new(),
            headers_scroll: ScrollHandle::new(),
            advanced_scroll: ScrollHandle::new(),
            diagnostics_expanded: false,
            lines_selection: LinesSelection::new(window, cx),
            response: ResponseState::Idle,
            notice: None,
            filter,
            generation: 0,
            draft_save: None,
            pretty_task: None,
            json_table_task: None,
            heap_trim_task: None,
            focus_handle: cx.focus_handle(),
            pane_width: Rc::new(Cell::new(0.)),
            request_pane_width: Rc::new(Cell::new(0.)),
            response_pane_size: Rc::new(Cell::new((0., 0.))),
            response_maximized: false,
            filter_bar_expanded: false,
            _subs: subs,
        };
        let pool = cx.default_global::<super::buffer::ProtocolPool>();
        tab.ws.buffered_bytes = pool.budget();
        tab.mqtt_state.buffered_bytes = pool.budget();
        tab.socketio_state.buffered_bytes = pool.budget();
        tab.grpc_state.stream_bytes = pool.budget();
        tab.webrtc_state.message_bytes = pool.budget();
        tab.webrtc_state.log_bytes = pool.budget();
        tab.apply_llm_display_defaults(cx);
        tab
    }

    pub(crate) fn on_url_event(
        &mut self,
        _: &Entity<InputState>,
        ev: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match ev {
            InputEvent::Change => {
                let names = extract_path_params(&self.url.read(cx).value());
                self.path_params
                    .update(cx, |t, cx| t.sync_keys(&names, window, cx));
                // 上一次发送的校验错误与未定义变量提示都描述旧 URL，一起清掉
                self.prepare_error = None;
                self.unresolved_vars.clear();
                // 已有的 WebSocket 连接属于旧地址
                self.ws_on_url_changed();
                // So does an MCP session.
                if self.is_mcp() {
                    self.mcp_reset(cx);
                }
                if self.is_socketio() && self.socketio_state.phase.is_active() {
                    self.socketio_disconnect(cx);
                }
                if self.is_mqtt() && self.mqtt_state.phase.is_active() {
                    self.mqtt_disconnect(cx);
                }
                if self.is_webrtc() && self.webrtc_state.phase.is_active() {
                    self.webrtc_disconnect(cx);
                }
                self.mark_dirty(cx);
            }
            // URL 栏回车只负责连接；消息由消息编辑器的 ⌘⏎ / 发送按钮发出
            InputEvent::PressEnter { .. } if self.is_websocket(cx) => self.ws_connect(cx),
            InputEvent::PressEnter { .. } if self.is_mcp() => self.mcp_primary(window, cx),
            InputEvent::PressEnter { .. } if self.is_socketio() => self.socketio_connect(cx),
            InputEvent::PressEnter { .. } if self.is_mqtt() => self.mqtt_connect(cx),
            InputEvent::PressEnter { .. } if self.is_stun_turn() => self.stun_turn_start(cx),
            InputEvent::PressEnter { .. } if self.is_webrtc() => self.webrtc_connect(cx),
            InputEvent::PressEnter { .. } if self.is_storage() => self.storage_primary_action(cx),
            InputEvent::PressEnter { .. } => self.send(window, cx),
            _ => {}
        }
    }

    /// 文本 Body 编辑器内容变化：按 rope 的字节数（O(1)）判断是否提示改用文件 Body。
    pub(crate) fn on_body_editor_event(
        &mut self,
        editor: &Entity<EditorState>,
        ev: &InputEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !matches!(ev, InputEvent::Change) {
            return;
        }
        if self.body_editor.as_ref() != Some(editor) {
            return;
        }
        self.refresh_body_hint(cx);
        self.mark_dirty(cx);
    }

    /// 按当前 body_mode 重新计算 Body 区的非阻塞提示（raw 的超大文本提示、form-data 的
    /// Content-Type 冲突提示共用 `body_hint`）：不在这两个模式时清空。
    /// 切换 raw_format / body_mode、以及 Headers 改动后都要调用，否则会残留上一个模式的提示，
    /// 或者漏掉一个通过 `set_value`（不发 Change 事件）灌入内容的编辑器。
    pub(crate) fn refresh_body_hint(&mut self, cx: &mut Context<Self>) {
        let hint = match self.body_mode {
            BodyMode::Raw => self
                .body_editor
                .as_ref()
                .and_then(|e| body_hint_for(e.read(cx).text().len())),
            BodyMode::FormData if self.has_user_content_type(cx) => {
                Some(BodyHint::FormDataContentType)
            }
            _ => None,
        };
        if hint != self.body_hint {
            self.body_hint = hint;
            cx.notify();
        }
    }

    /// Headers 里是否有启用的 Content-Type（form-data 发送时会被剔除）。
    fn has_user_content_type(&self, cx: &App) -> bool {
        self.headers
            .read(cx)
            .has_enabled_key_ignore_ascii_case("content-type", cx)
    }

    /// 打开或收起常用 HTTP 请求头浮层面板。打开时聚焦搜索框，方便直接键入筛选。
    pub fn toggle_header_presets(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.header_presets_open = !self.header_presets_open;
        if self.header_presets_open {
            self.mcp_remote_import = false;
            self.request_section = RequestSection::Headers;
            self.header_preset_scroll.set_offset(point(px(0.), px(0.)));
            let search = self.ensure_header_preset_search(window, cx);
            window.on_next_frame(move |window, cx| {
                search.update(cx, |s, cx| s.focus(window, cx));
            });
        }
        cx.notify();
    }

    pub fn close_header_presets(&mut self, cx: &mut Context<Self>) {
        if self.header_presets_open {
            self.header_presets_open = false;
            cx.notify();
        }
    }

    pub fn select_header_preset_category(
        &mut self,
        category: Option<HeaderCategory>,
        cx: &mut Context<Self>,
    ) {
        if self.header_preset_category != category {
            self.header_preset_category = category;
            self.header_preset_scroll.set_offset(point(px(0.), px(0.)));
            cx.notify();
        }
    }

    /// 点选一条预设头：若当前表里已有同名头则更新其值并启用，否则追加一行；面板保持打开方便连选。
    pub fn apply_header_preset(
        &mut self,
        preset: &'static HeaderPreset,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.headers.update(cx, |t, cx| {
            t.upsert_row(preset.name, preset.value, "", window, cx)
        });
    }

    /// "选择文件"：系统打开对话框 → 后台读 metadata → 切到 file 模式。
    pub fn choose_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(tr!("common.choose")),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = rx.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let size = cx
                .background_spawn({
                    let path = path.clone();
                    async move { std::fs::metadata(&path).map(|m| m.len()).ok() }
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.file_path = Some(path);
                this.file_size = size;
                this.body_mode = BodyMode::Binary;
                this.mark_dirty(cx);
            });
        })
        .detach();
    }

    pub fn clear_file(&mut self, cx: &mut Context<Self>) {
        // body_mode 保持 Binary 不变：清除只是"未选文件"，draft() 据此报告"未选择文件"，
        // 而不是悄悄退回 none/raw 让用户以为 Body 被清空了。
        self.file_path = None;
        self.file_size = None;
        self.mark_dirty(cx);
    }

    pub fn focus_url(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.url.update(cx, |s, cx| s.focus(window, cx));
    }

    /// The badge shown for this tab in the tab strip.
    pub fn badge(&self, _cx: &App) -> RequestBadge {
        match self.kind {
            RequestKind::Http => RequestBadge::Method(self.method),
            RequestKind::WebSocket => RequestBadge::WebSocket,
            RequestKind::Mcp => RequestBadge::Mcp,
            RequestKind::Diagnostics => RequestBadge::Diagnostics,
            RequestKind::Grpc => RequestBadge::Grpc,
            RequestKind::SocketIo => RequestBadge::SocketIo,
            RequestKind::Mqtt => RequestBadge::Mqtt,
            RequestKind::StunTurn => RequestBadge::StunTurn,
            RequestKind::WebRtc => RequestBadge::WebRtc,
            RequestKind::S3 => RequestBadge::S3,
            RequestKind::WebDav => RequestBadge::WebDav,
        }
    }

    pub fn is_mcp(&self) -> bool {
        self.kind == RequestKind::Mcp
    }

    /// Picks an HTTP method; doing so always makes the tab an HTTP request.
    pub fn set_method(&mut self, method: Method, cx: &mut Context<Self>) {
        let changed = self.method != method || self.kind != RequestKind::Http;
        self.method = method;
        if self.kind != RequestKind::Http {
            self.leave_kind(cx);
            self.kind = RequestKind::Http;
        }
        if changed {
            self.mark_dirty(cx);
        }
    }

    /// Switches the session UI. Body, params and headers stay in the request untouched, so
    /// switching back restores them; a live WebSocket or MCP session ends first.
    pub fn set_kind(&mut self, kind: RequestKind, window: &mut Window, cx: &mut Context<Self>) {
        if self.kind == kind {
            return;
        }
        self.leave_kind(cx);
        self.kind = kind;
        self.header_presets_open = false;
        self.header_preset_category = None;
        if kind != RequestKind::Http
            && matches!(
                self.request_section,
                RequestSection::Body
                    | RequestSection::Ops
                    | RequestSection::Scripts
                    | RequestSection::Docs
            )
        {
            self.request_section = RequestSection::Headers;
        }
        if kind == RequestKind::Mcp
            && self.mcp_settings.transport == getcat_core::mcp::McpTransport::Stdio
        {
            self.ensure_mcp_inputs(window, cx);
        }
        self.sync_url_placeholder(window, cx);
        self.prepare_error = None;
        self.mark_dirty(cx);
    }

    /// Ends the session that belongs to the current kind.
    fn leave_kind(&mut self, cx: &mut Context<Self>) {
        match self.kind {
            RequestKind::WebSocket => {
                self.ws_on_url_changed();
                self.ws.clear_messages();
                self.ws_detail_cache.borrow_mut().take();
                self.ws_composer_invalid_json = false;
                self.ws_timeline_scroll.set_offset(point(px(0.), px(0.)));
            }
            RequestKind::Mcp => self.mcp_reset(cx),
            RequestKind::Diagnostics => self.diag_reset(cx),
            RequestKind::Grpc => self.grpc_reset(cx),
            RequestKind::SocketIo => self.socketio_reset(cx),
            RequestKind::Mqtt => self.mqtt_reset(cx),
            RequestKind::StunTurn => self.stun_turn_reset(cx),
            RequestKind::WebRtc => self.webrtc_reset(cx),
            RequestKind::S3 | RequestKind::WebDav => self.storage_reset(cx),
            RequestKind::Http => self.gql_sub.reset(),
        }
    }

    /// The SSE entry of the kind menu: a GET that asks for an event stream. It stays an HTTP
    /// request; the response view already switches to the stream view by Content-Type.
    pub fn apply_sse_preset(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.set_kind(RequestKind::Http, window, cx);
        self.set_method(Method::Get, cx);
        let mut headers = self.headers.read(cx).values(cx);
        let has_accept = headers
            .iter()
            .any(|h| h.enabled && h.key.trim().eq_ignore_ascii_case("accept"));
        if !has_accept {
            headers.push(KeyValue::new("Accept", "text/event-stream"));
            self.headers
                .update(cx, |t, cx| t.set_values(&headers, window, cx));
            self.mark_dirty(cx);
        }
    }

    /// The "Get a Cat" Easter egg preset in the kind menu: sets up a ready-to-send
    /// `GET https://getcat.io/cat` request with editable breed / treat / format query params.
    pub fn apply_get_cat_preset(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.set_kind(RequestKind::Http, window, cx);
        self.set_method(Method::Get, cx);
        self.url_hint_dismissed = None;
        self.prepare_error = None;
        self.url
            .update(cx, |u, cx| u.set_value("https://getcat.io/cat", window, cx));
        let params = vec![
            KeyValue {
                key: "breed".into(),
                value: "auto".into(),
                enabled: true,
                description: "auto | orange | tuxedo | black | calico | tabby | white".into(),
            },
            KeyValue {
                key: "treat".into(),
                value: "fish".into(),
                enabled: true,
                description: "fish | catnip | shrimp".into(),
            },
            KeyValue {
                key: "format".into(),
                value: "ascii".into(),
                enabled: true,
                description: "ascii | json | sse".into(),
            },
        ];
        self.params
            .update(cx, |t, cx| t.set_values(&params, window, cx));
        self.request_section = RequestSection::Params;
        self.sync_url_placeholder(window, cx);
        self.mark_dirty(cx);
    }

    /// A hint shown under the URL bar when the URL scheme does not fit the request kind.
    pub fn url_kind_hint(&self, cx: &App) -> Option<UrlKindHint> {
        let url = self.url.read(cx).value();
        if self.url_hint_dismissed.as_deref() == Some(url.as_ref()) {
            return None;
        }
        match self.kind {
            RequestKind::Http if ws::is_websocket_url(&url) => Some(UrlKindHint::WsUrlInHttp),
            RequestKind::WebSocket if is_http_url(&url) => Some(UrlKindHint::HttpUrlInWs),
            _ => None,
        }
    }

    pub fn dismiss_url_hint(&mut self, cx: &mut Context<Self>) {
        self.url_hint_dismissed = Some(self.url.read(cx).value().to_string());
        cx.notify();
    }

    /// Rewrites http:// to ws:// and https:// to wss:// (the "Use wss://" hint action).
    pub fn fix_ws_scheme(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let url = self.url.read(cx).value().to_string();
        let trimmed = url.trim_start();
        let lower = trimmed.to_ascii_lowercase();
        let fixed = if lower.starts_with("https://") {
            format!("wss://{}", &trimmed["https://".len()..])
        } else if lower.starts_with("http://") {
            format!("ws://{}", &trimmed["http://".len()..])
        } else {
            return;
        };
        self.url.update(cx, |u, cx| u.set_value(fixed, window, cx));
        self.prepare_error = None;
        self.ws_on_url_changed();
        self.mark_dirty(cx);
    }

    pub fn current_method(&self, _cx: &App) -> Method {
        self.method
    }

    fn attach_variable_lsp(&self, editor: &Entity<EditorState>, cx: &mut Context<Self>) {
        let provider = Rc::new(VariableLspProvider::new(cx.entity().downgrade()));
        editor.update(cx, |e, _| {
            let lsp = e.lsp_mut();
            lsp.completion_provider = Some(provider.clone());
            lsp.hover_provider = Some(provider);
            lsp.completion_menu.max_width = px(440.);
            lsp.set_completion_highlighter(Rc::new(gpui_kit::component::input::highlight_contains));
        });
    }

    #[cfg(test)]
    pub fn body_editor(&self) -> Option<&Entity<EditorState>> {
        self.body_editor.as_ref()
    }

    /// Lazily materializes the single raw-body editor and keeps its syntax highlighter synced with
    /// `self.raw_format`, preserving content and cursor position across format switches.
    pub fn ensure_body_editor(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<EditorState> {
        let lang = self.raw_format.editor_language();
        if let Some(editor) = &self.body_editor {
            if self.body_editor_language != lang {
                editor.update(cx, |e, cx| e.set_highlighter(lang, cx));
                self.body_editor_language = lang;
            }
            return editor.clone();
        }
        let wrap = self.applied_wrap.0;
        let editor = cx.new(|cx| {
            EditorState::new(window, cx)
                .language(lang)
                .line_number(true)
                .soft_wrap(wrap)
        });
        self.attach_variable_lsp(&editor, cx);
        self.body_editor_sub = Some(cx.subscribe_in(&editor, window, Self::on_body_editor_event));
        self.body_editor_language = lang;
        self.body_editor = Some(editor.clone());
        editor
    }

    /// Switches raw body format and updates the active highlighter in place when materialized.
    pub fn set_raw_format(&mut self, format: RawFormat, cx: &mut Context<Self>) {
        if self.raw_format == format {
            return;
        }
        self.raw_format = format;
        let lang = format.editor_language();
        if let Some(editor) = &self.body_editor
            && self.body_editor_language != lang
        {
            editor.update(cx, |e, cx| e.set_highlighter(lang, cx));
            self.body_editor_language = lang;
        }
        self.refresh_body_hint(cx);
        self.mark_dirty(cx);
    }

    pub fn response_editor(&self) -> Option<&Entity<EditorState>> {
        self.response_editor.as_ref()
    }

    /// Lazily materializes the single read-only response editor (only needed for A-tier responses)
    /// and switches its highlighter language when needed.
    pub fn ensure_response_editor(
        &mut self,
        language: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<EditorState> {
        if let Some(editor) = &self.response_editor {
            if self.response_editor_language != language {
                editor.update(cx, |e, cx| e.set_highlighter(language, cx));
                self.response_editor_language = language;
            }
            return editor.clone();
        }
        let wrap = self.applied_wrap.1;
        let editor = cx.new(|cx| {
            EditorState::new(window, cx)
                .language(language)
                .line_number(true)
                .soft_wrap(wrap)
                .searchable(true)
        });
        self.response_editor_language = language;
        self.response_editor = Some(editor.clone());
        editor
    }

    pub fn ensure_pre_script_editor(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<EditorState> {
        if let Some(editor) = &self.pre_script_editor {
            return editor.clone();
        }
        let wrap = self.applied_wrap.0;
        let editor = cx.new(|cx| {
            EditorState::new(window, cx)
                .language("javascript")
                .line_number(true)
                .soft_wrap(wrap)
        });
        self.attach_variable_lsp(&editor, cx);
        self.pre_script_sub =
            Some(
                cx.subscribe_in(&editor, window, |this, _, ev: &InputEvent, _, cx| {
                    if matches!(ev, InputEvent::Change) {
                        this.mark_dirty(cx);
                    }
                }),
            );
        self.pre_script_editor = Some(editor.clone());
        editor
    }

    pub fn ensure_post_script_editor(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<EditorState> {
        if let Some(editor) = &self.post_script_editor {
            return editor.clone();
        }
        let wrap = self.applied_wrap.0;
        let editor = cx.new(|cx| {
            EditorState::new(window, cx)
                .language("javascript")
                .line_number(true)
                .soft_wrap(wrap)
        });
        self.attach_variable_lsp(&editor, cx);
        self.post_script_sub =
            Some(
                cx.subscribe_in(&editor, window, |this, _, ev: &InputEvent, _, cx| {
                    if matches!(ev, InputEvent::Change) {
                        this.mark_dirty(cx);
                    }
                }),
            );
        self.post_script_editor = Some(editor.clone());
        editor
    }

    /// Lazily materializes the Markdown documentation editor synced with `self.description`.
    pub fn ensure_docs_editor(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<EditorState> {
        if let Some(editor) = &self.docs_editor {
            return editor.clone();
        }
        let initial = self.description.clone();
        let editor = cx.new(|cx| {
            let mut state = EditorState::new(window, cx)
                .language("markdown")
                .line_number(true)
                .soft_wrap(true)
                .placeholder(tr!("docs_auth_ui.docs_placeholder"));
            if !initial.is_empty() {
                state.set_value(initial, window, cx);
            }
            state
        });
        self.docs_editor_sub =
            Some(
                cx.subscribe_in(&editor, window, |this, editor, ev: &InputEvent, _, cx| {
                    if matches!(ev, InputEvent::Change) {
                        this.description = editor.read(cx).text().to_string();
                        if this.docs_preview {
                            this.refresh_docs_preview(cx);
                        }
                        this.mark_dirty(cx);
                    }
                }),
            );
        self.docs_editor = Some(editor.clone());
        editor
    }

    /// Switches the Docs tab between raw Markdown editing and live rendered preview.
    pub fn set_docs_preview(&mut self, preview: bool, cx: &mut Context<Self>) {
        if self.docs_preview != preview || (preview && self.docs_preview_view.is_none()) {
            self.docs_preview = preview;
            if preview {
                self.refresh_docs_preview(cx);
            }
            cx.notify();
        }
    }

    pub(crate) fn refresh_docs_preview(&mut self, cx: &mut Context<Self>) {
        let text = self
            .docs_editor
            .as_ref()
            .map(|e| e.read(cx).text().to_string())
            .unwrap_or_else(|| self.description.clone());
        self.description = text.clone();
        if let Some(tv) = &self.docs_preview_view {
            tv.update(cx, |state, cx| state.set_text(&text, cx));
        } else {
            self.docs_preview_view =
                Some(cx.new(|cx| TextViewState::markdown(&text, cx).selectable(true)));
        }
    }

    /// Updates the request Markdown documentation, keeping editor, preview, and dirty flag synced.
    #[cfg(test)]
    pub fn set_description(
        &mut self,
        text: impl Into<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let text = text.into();
        self.description = text.clone();
        if let Some(editor) = &self.docs_editor {
            editor.update(cx, |e, cx| e.set_value(text, window, cx));
        }
        if self.docs_preview || self.docs_preview_view.is_some() {
            self.refresh_docs_preview(cx);
        }
        self.mark_dirty(cx);
    }

    /// Builds a [`ResponseExample`] snapshot from the current completed response, if any.
    pub fn build_response_example(&self, name: Option<String>) -> Option<ResponseExample> {
        let ResponseState::Done { body, view, .. } = &self.response else {
            return None;
        };
        let body_text = match body.memory() {
            Some(bytes) => String::from_utf8_lossy(bytes).into_owned(),
            None => String::new(),
        };
        let default_name = if view.meta.status_text.is_empty() {
            view.meta.status.to_string()
        } else {
            format!("{} {}", view.meta.status, view.meta.status_text)
        };
        let clean_name = name
            .map(|n| n.trim().to_string())
            .filter(|n| !n.is_empty())
            .unwrap_or(default_name);
        Some(ResponseExample {
            id: Ulid::generate(),
            name: clean_name,
            status: view.meta.status,
            status_text: view.meta.status_text.clone(),
            headers: view.meta.headers.clone(),
            body: body_text,
            created_at: now_ms(),
        })
    }

    /// Appends the current completed response as a [`ResponseExample`] on the linked saved request.
    pub fn save_current_as_example(
        &mut self,
        name: Option<String>,
        cx: &mut Context<Self>,
    ) -> Option<ResponseExample> {
        let saved_id = self.saved_id?;
        let example = self.build_response_example(name)?;
        self.saved_examples.push(example.clone());
        cx.default_global::<ExampleActionQueue>()
            .0
            .borrow_mut()
            .push(ExampleAction::Save {
                saved_id,
                example: example.clone(),
            });
        cx.notify();
        Some(example)
    }

    /// Removes a saved response example from the linked saved request.
    pub fn delete_saved_example(&mut self, example_id: Ulid, cx: &mut Context<Self>) -> bool {
        let Some(saved_id) = self.saved_id else {
            return false;
        };
        let before = self.saved_examples.len();
        self.saved_examples.retain(|e| e.id != example_id);
        if self.saved_examples.len() == before {
            return false;
        }
        cx.default_global::<ExampleActionQueue>()
            .0
            .borrow_mut()
            .push(ExampleAction::Delete {
                saved_id,
                example_id,
            });
        cx.notify();
        true
    }

    /// Queues a diff comparing a saved [`ResponseExample`] against the current tab's response.
    pub fn compare_example_with_current(
        &mut self,
        example: ResponseExample,
        cx: &mut Context<Self>,
    ) {
        cx.default_global::<ExampleActionQueue>()
            .0
            .borrow_mut()
            .push(ExampleAction::CompareWithCurrent { example });
        cx.notify();
    }

    pub fn ensure_gql_query(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<EditorState> {
        if let Some(editor) = &self.gql_query {
            return editor.clone();
        }
        let wrap = self.applied_wrap.0;
        let editor = cx.new(|cx| {
            EditorState::new(window, cx)
                .language("text")
                .line_number(true)
                .soft_wrap(wrap)
        });
        let schema = self.gql_slot.clone();
        let tab = cx.entity().downgrade();
        editor.update(cx, |e, _| {
            let lsp = e.lsp_mut();
            lsp.completion_provider = Some(Rc::new(GraphQlWithVarsCompletions {
                graphql: GraphQlCompletions { schema },
                vars: VariableLspProvider::new(tab.clone()),
            }));
            lsp.hover_provider = Some(Rc::new(VariableLspProvider::new(tab)));
            lsp.completion_menu.max_width = px(440.);
        });
        self.gql_query_sub =
            Some(
                cx.subscribe_in(&editor, window, |this, _, ev: &InputEvent, _, cx| {
                    if matches!(ev, InputEvent::Change) {
                        this.mark_dirty(cx);
                    }
                }),
            );
        self.gql_query = Some(editor.clone());
        editor
    }

    pub fn ensure_gql_variables(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<EditorState> {
        if let Some(editor) = &self.gql_variables {
            return editor.clone();
        }
        let wrap = self.applied_wrap.0;
        let editor = cx.new(|cx| {
            EditorState::new(window, cx)
                .language("json")
                .line_number(true)
                .soft_wrap(wrap)
        });
        self.attach_variable_lsp(&editor, cx);
        self.gql_variables_sub =
            Some(
                cx.subscribe_in(&editor, window, |this, _, ev: &InputEvent, _, cx| {
                    if matches!(ev, InputEvent::Change) {
                        this.mark_dirty(cx);
                    }
                }),
            );
        self.gql_variables = Some(editor.clone());
        editor
    }

    pub fn ensure_ws_composer(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<EditorState> {
        if let Some(editor) = &self.ws_composer {
            return editor.clone();
        }
        let editor = cx.new(|cx| {
            // Keep soft wrap off by default so the WebSocket composer exposes both vertical and
            // horizontal scrollbars for wide JSON payloads.
            EditorState::new(window, cx)
                .language("json")
                .line_number(true)
                .soft_wrap(false)
        });
        self.attach_variable_lsp(&editor, cx);
        // Composer text is session-only (templates are persisted), so edits do not mark the tab
        // dirty, but they clear any stale invalid-JSON formatting hint.
        self.ws_composer_sub =
            Some(
                cx.subscribe_in(&editor, window, |this, _, ev: &InputEvent, _, cx| {
                    if matches!(ev, InputEvent::Change) && this.ws_composer_invalid_json {
                        this.ws_composer_invalid_json = false;
                        cx.notify();
                    }
                }),
            );
        self.ws_composer = Some(editor.clone());
        editor
    }

    pub fn ensure_ws_filter_input(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<InputState> {
        if let Some(input) = &self.ws_filter_input {
            return input.clone();
        }
        let input =
            cx.new(|cx| InputState::new(window, cx).placeholder(tr!("ws.filter_placeholder")));
        self.ws_filter_sub =
            Some(
                cx.subscribe_in(&input, window, |this, _, ev: &InputEvent, _, cx| {
                    if matches!(ev, InputEvent::Change) {
                        this.ws.selected = None;
                        if this.ws_handle_is_at_bottom(cx) {
                            this.ws_scroll_to_bottom_inner(cx);
                        }
                        cx.notify();
                    }
                }),
            );
        self.ws_filter_input = Some(input.clone());
        input
    }

    pub fn ensure_mcp(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<McpSession> {
        if let Some(mcp) = &self.mcp {
            return mcp.clone();
        }
        let mcp = cx.new(|cx| McpSession::new(window, cx));
        self.mcp_subs = vec![
            cx.observe(&mcp, |_, _, cx| cx.notify()),
            cx.subscribe_in(
                &mcp,
                window,
                |this, _, _: &McpConnectRequested, window, cx| this.mcp_connect(window, cx),
            ),
        ];
        self.mcp = Some(mcp.clone());
        mcp
    }

    pub fn ensure_header_preset_search(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<InputState> {
        if let Some(search) = &self.header_preset_search {
            return search.clone();
        }
        let search = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr!("headers_presets.search_placeholder"))
        });
        self.header_preset_search_sub =
            Some(
                cx.subscribe_in(&search, window, |this, _, ev: &InputEvent, _, cx| {
                    if matches!(ev, InputEvent::Change) {
                        this.header_preset_scroll.set_offset(point(px(0.), px(0.)));
                        cx.notify();
                    }
                }),
            );
        self.header_preset_search = Some(search.clone());
        search
    }

    /// Drops response editor, selection doc, filter cache, and formatted `pretty` doc when this
    /// tab is deactivated so background tabs do not retain C-heap tree-sitter state or duplicate
    /// response buffers. `BodyStore` stays intact for instant re-hydration on reactivation.
    pub(crate) fn dehydrate_response(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let had_pretty_task = self.pretty_task.take().is_some();
        self.json_table_task = None;
        self.response_editor = None;
        self.lines_selection.set_doc(None, window, cx);
        self.filter.dehydrate();
        if let ResponseState::Done { view, .. } = &mut self.response {
            view.dehydrate();
            if had_pretty_task && view.can_pretty {
                view.pretty_dehydrated = true;
            }
        }
    }

    /// Re-hydrates a dehydrated `Done` response (rebuilding `pretty`, `json_table`, the read-only
    /// A-tier `response_editor`, `lines_selection`, and any active JSONPath filter output) when
    /// the tab becomes active again or is rendered.
    pub(crate) fn rehydrate_response(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut needs_async_pretty = false;
        let mut needs_async_table = false;
        if let ResponseState::Done { body, view, .. } = &mut self.response {
            if view.pretty_dehydrated {
                needs_async_pretty = view.rehydrate(body);
            }
            if self.pretty && view.can_pretty && view.pretty.is_none() && self.pretty_task.is_none()
            {
                needs_async_pretty = true;
            }
            if view.json_mode == JsonBodyMode::Table
                && view.json_table.is_none()
                && view.can_json_table
                && self.json_table_task.is_none()
            {
                if body
                    .memory()
                    .is_some_and(|b| b.len() <= JSON_TABLE_SYNC_MAX_BYTES)
                {
                    view.ensure_json_table(body);
                } else {
                    needs_async_table = true;
                }
            }
            if (!self.pretty || needs_async_pretty || view.pretty.is_none()) && view.raw.is_none() {
                view.ensure_raw(body);
            }
        }
        if needs_async_pretty && self.pretty && self.pretty_task.is_none() {
            self.start_pretty_task(window, cx);
        }
        if needs_async_table && self.json_table_task.is_none() {
            self.start_json_table_task(window, cx);
        }
        if let ResponseState::Done { view, .. } = &self.response {
            if let Some(doc) = self.current_doc(view) {
                if doc.tier == ViewTier::Editor {
                    if !self.is_markdown_preview_for(view) && self.response_editor.is_none() {
                        let text = doc.shared_text();
                        let lang = self.editor_language_for_current_doc(view);
                        let editor = self.ensure_response_editor(lang, window, cx);
                        editor.update(cx, |e, cx| e.set_value(text, window, cx));
                    }
                } else {
                    self.sync_lines_selection(window, cx);
                }
            }
            if self.filter.dehydrated {
                if !self.filter.expression(cx).is_empty() {
                    self.apply_response_filter(window, cx);
                } else {
                    self.filter.dehydrated = false;
                }
            }
        }
    }

    fn should_trim_previous_response(&self) -> bool {
        matches!(
            &self.response,
            ResponseState::Done { body, .. } if body.len() > LARGE_RESPONSE_TRIM_BYTES
        )
    }

    /// Schedules a debounced background allocator purge after releasing a large response so freed
    /// pages return to the OS without stalling the UI thread.
    fn schedule_heap_trim(&mut self, cx: &mut Context<Self>) {
        if cfg!(test) || !crate::mem::HAS_HEAP_TRIM {
            return;
        }
        self.heap_trim_task = Some(cx.spawn(async move |_, cx| {
            cx.background_executor().timer(HEAP_TRIM_DEBOUNCE).await;
            cx.background_spawn(async { crate::mem::trim_heap() }).await;
        }));
    }

    /// Whether an on-demand background pretty-printing task is currently running.
    pub fn is_pretty_formatting(&self) -> bool {
        self.pretty_task.is_some()
    }

    /// Whether a lazy background `JsonTable` extraction task is currently running.
    pub fn is_json_table_loading(&self) -> bool {
        self.json_table_task.is_some()
    }

    /// Formats an in-memory JSON, XML, or HTML response on a background thread (used for >16 MiB
    /// responses when toggled to Pretty on demand, or when re-hydrating a >2 MiB tab).
    fn start_pretty_task(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((bytes, kind)) = (match &self.response {
            ResponseState::Done { body, view, .. } if view.can_pretty && view.pretty.is_none() => {
                body.memory_bytes().map(|bytes| (bytes, view.kind))
            }
            _ => None,
        }) else {
            return;
        };
        let generation = self.generation;
        let cancel = CancelFlag::new();
        let cancelled = cancel.handle();
        let task = cx.spawn_in(window, async move |this, cx| {
            let doc = cx
                .background_spawn(async move {
                    if matches!(kind, ContentKind::Xml | ContentKind::Html) {
                        pretty_xml_to_text_doc_cancellable(&bytes, &cancelled)
                    } else {
                        pretty_json_to_text_doc_cancellable(&bytes, &cancelled)
                    }
                })
                .await;
            let Some(doc) = doc else {
                return;
            };
            let _ = this.update_in(cx, |this, window, cx| {
                if this.generation != generation {
                    return;
                }
                this.pretty_task = None;
                if let ResponseState::Done { view, .. } = &mut this.response {
                    view.set_pretty_doc(doc);
                }
                if this.pretty && this.is_active {
                    this.sync_response_editor(window, cx);
                    this.sync_lines_selection(window, cx);
                } else {
                    cx.notify();
                }
            });
        });
        self.pretty_task = Some((task, cancel));
        cx.notify();
    }

    /// Switches between JSON `Text` and lazy `Table` projection modes.
    pub fn set_json_mode(
        &mut self,
        mode: JsonBodyMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut start_async_table = false;
        if let ResponseState::Done { body, view, .. } = &mut self.response {
            if mode == JsonBodyMode::Text {
                self.json_table_task = None;
                view.json_mode = JsonBodyMode::Text;
                cx.notify();
                return;
            }
            if !view.has_json_table() {
                return;
            }
            view.json_mode = JsonBodyMode::Table;
            self.body_scroll.scroll_to_item(0, ScrollStrategy::Top);
            self.md_scroll.set_offset(point(px(0.), px(0.)));
            if view.json_table.is_none() && view.can_json_table {
                if body
                    .memory()
                    .is_some_and(|b| b.len() <= JSON_TABLE_SYNC_MAX_BYTES)
                {
                    view.ensure_json_table(body);
                } else if self.json_table_task.is_none() {
                    start_async_table = true;
                }
            }
        }
        if start_async_table {
            self.start_json_table_task(window, cx);
        }
        cx.notify();
    }

    /// Extracts a `JsonTable` on a background thread with generation and cancellation guards so
    /// switching responses or closing the tab can never install stale tabular data.
    fn start_json_table_task(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(bytes) = (match &self.response {
            ResponseState::Done { body, view, .. }
                if view.can_json_table && view.json_table.is_none() =>
            {
                body.memory_bytes()
            }
            _ => None,
        }) else {
            return;
        };
        let generation = self.generation;
        let cancel = CancelFlag::new();
        let cancelled = cancel.handle();
        let task = cx.spawn_in(window, async move |this, cx| {
            let extracted = cx
                .background_spawn(async move {
                    JsonTable::extract_cancellable(&bytes, || cancelled.load(Ordering::Relaxed))
                })
                .await;
            let Some(maybe_table) = extracted else {
                return;
            };
            let _ = this.update_in(cx, |this, window, cx| {
                if this.generation != generation {
                    return;
                }
                this.json_table_task = None;
                let mut reverted_to_text = false;
                if let ResponseState::Done { view, .. } = &mut this.response {
                    match maybe_table {
                        Some(table) => {
                            view.json_table = Some(table);
                        }
                        None => {
                            view.can_json_table = false;
                            if view.json_mode == JsonBodyMode::Table {
                                view.json_mode = JsonBodyMode::Text;
                                reverted_to_text = true;
                            }
                        }
                    }
                }
                if reverted_to_text && this.is_active {
                    this.sync_response_editor(window, cx);
                    this.sync_lines_selection(window, cx);
                } else {
                    cx.notify();
                }
            });
        });
        self.json_table_task = Some((task, cancel));
        cx.notify();
    }

    pub fn has_path_params(&self, cx: &App) -> bool {
        !extract_path_params(&self.url.read(cx).value()).is_empty()
    }

    /// 从各输入组件快照出纯数据的 RequestDraft。
    pub fn draft(&self, cx: &App) -> RequestDraft {
        let body = match self.body_mode {
            BodyMode::None => BodyKind::None,
            BodyMode::Raw => BodyKind::Raw {
                format: self.raw_format,
                text: self
                    .body_editor
                    .as_ref()
                    .map(|e| e.read(cx).text().to_string())
                    .unwrap_or_default(),
            },
            BodyMode::FormData => BodyKind::FormData {
                fields: self.form_data.read(cx).form_fields(cx),
            },
            BodyMode::FormUrlEncoded => BodyKind::FormUrlEncoded {
                fields: self.form.read(cx).values(cx),
            },
            BodyMode::GraphQl => BodyKind::GraphQl {
                query: self
                    .gql_query
                    .as_ref()
                    .map(|e| e.read(cx).text().to_string())
                    .unwrap_or_default(),
                variables: self
                    .gql_variables
                    .as_ref()
                    .map(|e| e.read(cx).text().to_string())
                    .unwrap_or_default(),
                operation_name: self
                    .gql_operation_name
                    .as_ref()
                    .map(|e| e.read(cx).value().to_string())
                    .unwrap_or_default(),
            },
            BodyMode::Binary => BodyKind::Binary {
                path: self.file_path.clone().unwrap_or_default(),
                content_type: self
                    .file_path
                    .as_deref()
                    .map(|p| guess_content_type(p).to_string()),
            },
        };
        let auth = self.auth.read(cx).config(cx);
        RequestDraft {
            method: self.current_method(cx),
            url: self.url.read(cx).value().to_string(),
            path_params: self.path_params.read(cx).values(cx),
            params: self.params.read(cx).values(cx),
            headers: self.headers.read(cx).values(cx),
            disabled_global_headers: self.disabled_global_headers.clone(),
            auth,
            body,
            pre_ops: self.pre_ops.read(cx).pre_ops(cx),
            post_ops: self.post_ops.read(cx).post_ops(cx),
            pre_script: ScriptSlot {
                enabled: self.pre_script_enabled,
                code: self
                    .pre_script_editor
                    .as_ref()
                    .map(|e| e.read(cx).text().to_string())
                    .unwrap_or_default(),
            },
            post_script: ScriptSlot {
                enabled: self.post_script_enabled,
                code: self
                    .post_script_editor
                    .as_ref()
                    .map(|e| e.read(cx).text().to_string())
                    .unwrap_or_default(),
            },
            kind: self.kind,
            mcp: {
                let mut mcp = self.mcp_settings.clone();
                if let Some(inputs) = &self.mcp_inputs {
                    mcp.stdio.env = inputs.env.read(cx).values(cx);
                }
                mcp
            },
            diag: self.diag_settings.clone(),
            grpc: self.grpc_settings.clone(),
            socketio: self.socketio_settings.clone(),
            mqtt: self.mqtt_settings.clone(),
            stun_turn: self.stun_turn_settings.clone(),
            webrtc: self.webrtc_settings.clone(),
            s3: self.s3_settings.clone(),
            webdav: self.webdav_settings.clone(),
            ws_messages: self.ws_templates.clone(),
            options: self.options.clone(),
            description: self
                .docs_editor
                .as_ref()
                .map(|e| e.read(cx).text().to_string())
                .unwrap_or_else(|| self.description.clone()),
        }
    }

    /// 当前编辑内容会从工作区全局与文件夹继承什么（只看 URL、请求头与鉴权，不读正文，渲染路径上调用也便宜）。
    pub fn inheritance_preview(&self, cx: &App) -> EffectiveSources {
        if self.saved_folder.is_none() && workspaces::global_headers(cx).is_empty() {
            return EffectiveSources::default();
        }
        let draft = RequestDraft {
            url: self.url.read(cx).value().to_string(),
            headers: self.headers.read(cx).values(cx),
            disabled_global_headers: self.disabled_global_headers.clone(),
            auth: self.auth.read(cx).config(cx),
            ..RequestDraft::default()
        };
        collections::effective_draft(cx, self.saved_folder, draft).1
    }

    /// Enables or disables a workspace global header for this specific request tab.
    pub fn toggle_global_header(&mut self, key: &str, enabled: bool, cx: &mut Context<Self>) {
        let key_lower = key.trim().to_ascii_lowercase();
        if key_lower.is_empty() {
            return;
        }
        let changed = if enabled {
            let before = self.disabled_global_headers.len();
            self.disabled_global_headers
                .retain(|d| !d.trim().eq_ignore_ascii_case(&key_lower));
            self.disabled_global_headers.len() != before
        } else if !self
            .disabled_global_headers
            .iter()
            .any(|d| d.trim().eq_ignore_ascii_case(&key_lower))
        {
            self.disabled_global_headers.push(key_lower);
            true
        } else {
            false
        };
        if changed {
            self.mark_dirty(cx);
        }
    }

    /// Resolves folder inheritance and `{{variables}}` read-only without running pre/post ops
    /// or mutating global variable state.
    fn resolve_effective_draft_readonly(
        &self,
        mut raw: RequestDraft,
        cx: &App,
    ) -> (getcat_core::vars::Resolved, Option<Ulid>) {
        raw.pre_ops.clear();
        raw.post_ops.clear();
        let chain = collections::chain(cx, self.saved_folder);
        let (mut effective, _) = collections::effective_draft(cx, self.saved_folder, raw);
        effective.pre_ops.clear();
        effective.post_ops.clear();
        let env_id = self.effective_environment(cx);
        let resolved = variables::resolve_for_env(cx, &chain, env_id, effective);
        (resolved, env_id)
    }

    /// Read-only resolution that also records unresolved variable names on the tab (used by
    /// non-HTTP protocols: WebSocket, MCP, and Diagnostics).
    pub(crate) fn resolve_effective_draft(
        &mut self,
        raw: RequestDraft,
        cx: &App,
    ) -> (RequestDraft, Option<Ulid>) {
        let (resolved, env_id) = self.resolve_effective_draft_readonly(raw, cx);
        self.unresolved_vars = resolved.unresolved;
        (resolved.draft, env_id)
    }

    /// Tab 标题：已保存请求名优先，其次是未保存时起的名字，否则取 URL 末段（spec §7.1）。
    pub fn title(&self, cx: &App) -> SharedString {
        self.saved_name
            .clone()
            .or_else(|| self.pending_name.clone())
            .unwrap_or_else(|| tab_title(&self.url.read(cx).value()))
    }

    /// Whether the displayed title is derived from the request URL rather than a saved/pending
    /// name or the untitled placeholder. Used to choose middle/start ellipsis for long URLs.
    pub fn is_url_derived_title(&self, cx: &App) -> bool {
        self.saved_name.is_none()
            && self.pending_name.is_none()
            && url_title_segment(&self.url.read(cx).value()).is_some()
    }

    /// Short badge text identifying a tab opened from history (e.g. `"From history · 14:23 · 404"`).
    pub fn history_origin_badge(&self) -> Option<SharedString> {
        let origin = self.history_origin.as_ref()?;
        let (time, _) =
            crate::ui::format_history_time(origin.timestamp_ms, getcat_core::model::now_ms());
        let status = origin
            .status
            .map(|code| code.to_string())
            .or_else(|| origin.status_label.clone());
        Some(match status {
            Some(s) => tr!("tab.from_history_status", time = time, status = s),
            None => tr!("tab.from_history", time = time),
        })
    }

    /// Tooltip text for tab strips: shows the full trimmed URL when unnamed so truncated long
    /// endpoints remain inspectable on hover; appends history provenance when opened from History.
    pub fn tab_tooltip(&self, cx: &App) -> SharedString {
        let base = if self.saved_name.is_none() && self.pending_name.is_none() {
            let url = self.url.read(cx).value();
            let trimmed = url.trim();
            if !trimmed.is_empty() && url_title_segment(trimmed).is_some() {
                SharedString::from(trimmed.to_string())
            } else {
                self.title(cx)
            }
        } else {
            self.title(cx)
        };
        if let Some(origin) = self.history_origin_badge() {
            format!("{base} · {origin}").into()
        } else {
            base
        }
    }

    pub fn set_pretty(&mut self, pretty: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.pretty_auto_deferred = false;
        if self.pretty == pretty {
            return;
        }
        self.pretty = pretty;
        let mut start_async_pretty = false;
        if let ResponseState::Done { body, view, .. } = &mut self.response {
            if !pretty {
                self.pretty_task = None;
                view.ensure_raw(body);
            } else if view.pretty.is_none()
                && view.can_pretty
                && let Some(bytes) = body.memory()
            {
                if bytes.len() <= PRETTY_SYNC_REHYDRATE_MAX_BYTES {
                    let doc = if matches!(view.kind, ContentKind::Xml | ContentKind::Html) {
                        pretty_xml_to_text_doc(bytes)
                    } else {
                        pretty_json_to_text_doc(bytes)
                    };
                    view.set_pretty_doc(doc);
                } else {
                    start_async_pretty = true;
                }
            }
        }
        if start_async_pretty {
            self.start_pretty_task(window, cx);
        }
        self.sync_response_editor(window, cx);
        self.sync_lines_selection(window, cx);
    }

    /// Resolves effective LLM display defaults from per-request overrides + global settings
    /// and updates the transient response view modes accordingly (never marks the request dirty).
    pub fn apply_llm_display_defaults(&mut self, cx: &App) {
        let global = settings::current(cx);
        let content_mode = self.options.effective_llm_content_mode(global);
        let view_mode = self.options.effective_llm_view_mode(global);
        self.llm_parse_think_tags_cached = self.options.effective_llm_parse_think_tags(global);
        match content_mode {
            LlmContentMode::Raw => {
                self.sse_mode = SseBodyMode::Raw;
                self.sse_markdown = false;
                self.llm_json_mode = LlmJsonMode::Source;
            }
            LlmContentMode::Extracted => {
                self.sse_mode = match view_mode {
                    LlmViewMode::Concise => SseBodyMode::Text,
                    LlmViewMode::Advanced => SseBodyMode::Advanced,
                };
                self.sse_markdown = false;
                self.llm_json_mode = match view_mode {
                    LlmViewMode::Concise => LlmJsonMode::Concise,
                    LlmViewMode::Advanced => LlmJsonMode::Advanced,
                };
            }
            LlmContentMode::Rendered => {
                self.sse_mode = match view_mode {
                    LlmViewMode::Concise => SseBodyMode::Text,
                    LlmViewMode::Advanced => SseBodyMode::Advanced,
                };
                self.sse_markdown = true;
                self.llm_json_mode = match view_mode {
                    LlmViewMode::Concise => LlmJsonMode::Concise,
                    LlmViewMode::Advanced => LlmJsonMode::Advanced,
                };
            }
        }
        self.llm_adv.reset_for_response(content_mode);
    }

    /// Switches live/completed SSE Markdown rendering mode and syncs any active `SseLiveView`.
    pub fn set_sse_markdown(&mut self, markdown: bool, cx: &mut Context<Self>) {
        if self.sse_markdown == markdown {
            return;
        }
        self.sse_markdown = markdown;
        if let ResponseState::InFlight {
            live: Some(live),
            live_view: Some(view),
            ..
        } = &self.response
        {
            self.llm_mode_touched_in_flight = true;
            let mode = self.sse_mode;
            let parse_think = self.llm_parse_think_tags_cached;
            view.update(cx, |v, cx| {
                v.sync_live(live, mode, markdown, parse_think, cx)
            });
        } else {
            cx.notify();
        }
    }

    /// Switches completed SSE/LLM JSON Markdown rendering mode and syncs the lazy `response_editor`
    /// (dropping it when entering Markdown preview, or materializing it when switching to plain text).
    pub fn set_done_sse_markdown(
        &mut self,
        markdown: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.sse_markdown == markdown {
            return;
        }
        self.sse_markdown = markdown;
        self.sync_response_editor(window, cx);
    }

    /// Pushes accumulated SSE live deltas to the isolated `SseLiveView` and updates sticky-bottom
    /// scroll only when actually flushing (rather than on every chunk batch).
    fn flush_sse_live(&self, cx: &mut Context<Self>) {
        if let ResponseState::InFlight {
            live: Some(live),
            live_view: Some(view),
            ..
        } = &self.response
        {
            let mode = self.sse_mode;
            let markdown = self.sse_markdown;
            let parse_think = self.llm_parse_think_tags_cached;
            view.update(cx, |v, cx| {
                v.sync_live(live, mode, markdown, parse_think, cx)
            });
            let offset = self.sse_live_scroll.offset();
            let max = self.sse_live_scroll.max_offset();
            if max.y <= px(0.) || (-offset.y + px(24.)) >= max.y {
                self.sse_live_scroll.scroll_to_bottom();
            }
        }
    }

    /// Switches SSE live streaming view mode (Concise / Advanced / Raw) without mutating saved options.
    pub fn set_sse_live_mode(&mut self, mode: SseBodyMode, cx: &mut Context<Self>) {
        let mode = match mode {
            SseBodyMode::Events => SseBodyMode::Raw,
            other => other,
        };
        if self.sse_mode == mode {
            return;
        }
        self.sse_mode = mode;
        let markdown = self.sse_markdown;
        let parse_think = self.llm_parse_think_tags_cached;
        if let ResponseState::InFlight {
            live: Some(live),
            live_view: Some(view),
            ..
        } = &mut self.response
        {
            self.llm_mode_touched_in_flight = true;
            if mode == SseBodyMode::Raw {
                live.enable_keep_raw();
            }
            let view = view.clone();
            let live_ref: &SseLive = live;
            view.update(cx, |v, cx| {
                v.sync_live(live_ref, mode, markdown, parse_think, cx)
            });
        }
        cx.notify();
    }

    /// Switches completed SSE Body view mode (Concise / Advanced / Events / Raw) temporarily.
    pub fn set_sse_mode(&mut self, mode: SseBodyMode, window: &mut Window, cx: &mut Context<Self>) {
        if self.sse_mode == mode {
            return;
        }
        self.sse_mode = mode;
        self.sync_response_editor(window, cx);
        self.sync_lines_selection(window, cx);
    }

    /// Switches non-streaming LLM JSON Body view mode (Concise / Advanced / Source) temporarily.
    pub fn set_llm_json_mode(
        &mut self,
        mode: LlmJsonMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.llm_json_mode == mode {
            return;
        }
        self.llm_json_mode = mode;
        self.sync_response_editor(window, cx);
        self.sync_lines_selection(window, cx);
    }

    /// Toggles the left directory rail visibility in Advanced LLM view.
    pub fn toggle_llm_outline_collapsed(&mut self, cx: &mut Context<Self>) {
        self.llm_adv.outline_collapsed = !self.llm_adv.outline_collapsed;
        cx.notify();
    }

    /// Switches Advanced LLM directory navigation between Continuous scroll and single-section Focus.
    pub fn set_llm_nav_mode(&mut self, mode: LlmOutlineNavMode, cx: &mut Context<Self>) {
        if self.llm_adv.nav_mode == mode {
            return;
        }
        self.llm_adv.nav_mode = mode;
        if mode == LlmOutlineNavMode::Focus {
            self.llm_adv
                .content_scroll
                .set_offset(point(px(0.), px(0.)));
        }
        cx.notify();
    }

    /// Selects a section from the left directory rail: scrolls to `child_ix` in Continuous mode
    /// or switches the single focused card in Focus mode.
    pub fn select_llm_section(
        &mut self,
        section: LlmSectionId,
        child_ix: usize,
        cx: &mut Context<Self>,
    ) {
        self.llm_adv.active_section = Some(section);
        match self.llm_adv.nav_mode {
            LlmOutlineNavMode::Continuous => {
                self.llm_adv.content_scroll.scroll_to_item(child_ix);
            }
            LlmOutlineNavMode::Focus => {
                self.llm_adv
                    .content_scroll
                    .set_offset(point(px(0.), px(0.)));
            }
        }
        cx.notify();
    }

    /// Toggles raw vs rendered view for the Thinking card in Advanced LLM view.
    pub fn set_llm_think_raw(&mut self, raw: bool, cx: &mut Context<Self>) {
        if self.llm_adv.think_raw != raw {
            self.llm_adv.think_raw = raw;
            cx.notify();
        }
    }

    /// Toggles raw vs rendered view for the Final Answer card in Advanced LLM view.
    pub fn set_llm_answer_raw(&mut self, raw: bool, cx: &mut Context<Self>) {
        if self.llm_adv.answer_raw != raw {
            self.llm_adv.answer_raw = raw;
            cx.notify();
        }
    }

    /// Toggles JSON vs parameter key-value table for a specific tool call card.
    pub fn set_llm_tool_kv_mode(&mut self, tool_ix: usize, table: bool, cx: &mut Context<Self>) {
        let changed = if table {
            self.llm_adv.tool_kv_mode.insert(tool_ix)
        } else {
            self.llm_adv.tool_kv_mode.remove(&tool_ix)
        };
        if changed {
            cx.notify();
        }
    }

    /// Sets the SSE Events category filter chip (`None` = All).
    pub fn set_llm_event_filter(
        &mut self,
        filter: Option<SseEventCategory>,
        cx: &mut Context<Self>,
    ) {
        if self.llm_adv.event_filter != filter {
            self.llm_adv.event_filter = filter;
            self.body_scroll.scroll_to_item(0, ScrollStrategy::Top);
            cx.notify();
        }
    }

    /// Effective SSE Body view mode: non-LLM SSE streams without any recognized LLM content fall
    /// back from Concise / Advanced to Events.
    pub fn effective_sse_mode(&self, sse: &crate::state::response::SseView) -> SseBodyMode {
        if matches!(self.sse_mode, SseBodyMode::Text | SseBodyMode::Advanced)
            && !sse.report.has_any_llm_data()
        {
            SseBodyMode::Events
        } else {
            self.sse_mode
        }
    }

    /// Body document currently rendered by the editor / virtual line list, if any.
    pub fn current_doc<'a>(
        &self,
        view: &'a ResponseView,
    ) -> Option<&'a crate::state::response::PreparedDoc> {
        match &view.sse {
            Some(sse) => match self.effective_sse_mode(sse) {
                SseBodyMode::Text => sse.answer_doc(self.llm_parse_think_tags_cached),
                SseBodyMode::Raw => view.raw.as_ref(),
                SseBodyMode::Advanced | SseBodyMode::Events => None,
            },
            None => {
                if let Some(llm_json) = &view.llm_json {
                    match self.llm_json_mode {
                        LlmJsonMode::Concise => {
                            llm_json.answer_doc(self.llm_parse_think_tags_cached)
                        }
                        LlmJsonMode::Advanced => None,
                        LlmJsonMode::Source => view.doc(self.pretty),
                    }
                } else {
                    view.doc(self.pretty)
                }
            }
        }
    }

    fn editor_language_for_current_doc(&self, view: &ResponseView) -> &'static str {
        if let Some(sse) = &view.sse {
            if self.effective_sse_mode(sse) == SseBodyMode::Text {
                return "text";
            }
        } else if view.llm_json.is_some() && self.llm_json_mode == LlmJsonMode::Concise {
            return "text";
        }
        view.kind.editor_language()
    }

    /// Pretty/Raw 或 SSE 视图切换后，把新选中的文档写回只读编辑器（仅 A 档且非 Markdown 预览时需要）。
    fn sync_response_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let editor_payload = match &self.response {
            ResponseState::Done { view, .. } if !self.is_markdown_preview_for(view) => self
                .current_doc(view)
                .filter(|doc| doc.tier == ViewTier::Editor)
                .map(|doc| {
                    (
                        self.editor_language_for_current_doc(view),
                        doc.shared_text(),
                    )
                }),
            _ => None,
        };
        if let Some((lang, text)) = editor_payload {
            let editor = self.ensure_response_editor(lang, window, cx);
            editor.update(cx, |e, cx| e.set_value(text, window, cx));
        } else {
            self.response_editor = None;
        }
        self.body_scroll.scroll_to_item(0, ScrollStrategy::Top);
        cx.notify();
    }

    /// 把 raw JSON 请求体重新缩进。非法 JSON 不动内容，只在编辑器下方给一行提示。
    ///
    /// 用 core 自己的 `pretty_json` 而不是 serde：它是单遍字节流实现，不解析成 `Value`，
    /// 所以**不会把对象的 key 按字母序重排**——请求体的字段顺序是用户写的，不能动。
    pub fn format_body(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.body_mode != BodyMode::Raw || self.raw_format != RawFormat::Json {
            return;
        }
        let Some(editor) = self.body_editor.clone() else {
            return;
        };
        let text = editor.read(cx).text().to_string();
        // 空请求体：什么也不做，别拿「不是合法 JSON」去烦用户
        if text.trim().is_empty() {
            return;
        }
        let Some(formatted_bytes) = pretty_jsonc(text.as_bytes()) else {
            self.body_hint = Some(BodyHint::InvalidJson);
            cx.notify();
            return;
        };
        let formatted = String::from_utf8_lossy(&formatted_bytes).into_owned();
        // 已经是格式化好的：不产生一次无意义的脏标记
        if formatted == text {
            return;
        }
        // replace_all 保留 undo 历史（一次 ⌘Z 撤销整个格式化），并且会发 Change 事件，
        // 于是 on_body_editor_event 会接着做 refresh_body_hint + mark_dirty
        editor.update(cx, |e, cx| e.replace_all(formatted, window, cx));
    }

    /// 用户改动的唯一入口：置脏、重绘、去抖写草稿。
    /// 对 `url` 的主机跑连接安全检测（后台），结果写进 `probe`；重发 / 新响应时作废。
    pub fn start_probe(&mut self, url: &str, cx: &mut Context<Self>) {
        let Ok(url) = url::Url::parse(url) else {
            return;
        };
        if url.scheme() != "https" {
            self.probe = ProbeState::Idle;
            return;
        }
        let proxy = bridge::resolved_proxy(cx);
        let generation = self.generation;
        let task =
            gpui_tokio::Tokio::spawn_result(
                cx,
                async move { Ok(http::probe_tls(&url, &proxy).await) },
            );
        self.probe = ProbeState::Running(cx.spawn(async move |this, cx| {
            let result = match task.await {
                Ok(Ok(report)) => Ok(report),
                Ok(Err(http::ProbeError::Proxied)) => {
                    Err(tr!("security.probe_proxied").to_string())
                }
                Ok(Err(e)) => Err(e.to_string()),
                Err(e) => Err(e.to_string()),
            };
            let _ = this.update(cx, |this, cx| {
                if this.generation == generation {
                    this.probe = ProbeState::Done(result);
                    cx.notify();
                }
            });
        }));
        cx.notify();
    }

    /// 「高级信息」里的「立即检测」：顺手打开请求选项里的开关，之后的请求自动检测。
    pub fn enable_probe_now(&mut self, cx: &mut Context<Self>) {
        let url = match &self.response {
            ResponseState::Done { view, .. } => {
                view.meta.connection.as_ref().map(|c| c.final_url.clone())
            }
            _ => None,
        };
        self.set_options(
            RequestOptions {
                security_probe: true,
                ..self.options.clone()
            },
            cx,
        );
        if let Some(url) = url {
            self.start_probe(&url, cx);
        }
    }

    pub fn toggle_timeline(&mut self, cx: &mut Context<Self>) {
        settings::update(cx, |s| s.timeline_expanded = !s.timeline_expanded);
        cx.notify();
    }

    /// 改请求选项：随请求保存，所以置脏。
    pub fn set_options(&mut self, options: RequestOptions, cx: &mut Context<Self>) {
        if self.options == options {
            return;
        }
        let llm_changed = self.options.llm_content_mode != options.llm_content_mode
            || self.options.llm_view_mode != options.llm_view_mode
            || self.options.llm_parse_think_tags != options.llm_parse_think_tags;
        self.options = options;
        if llm_changed {
            self.apply_llm_display_defaults(cx);
            // Drop cached editor so `rehydrate_response` rebuilds it for the updated view if needed.
            self.response_editor = None;
        }
        self.mark_dirty(cx);
        cx.notify();
    }

    pub(crate) fn mark_dirty(&mut self, cx: &mut Context<Self>) {
        self.dirty = true;
        self.schedule_draft_save(cx);
        cx.notify();
    }

    /// 保存成功后调用。
    pub(crate) fn mark_clean(&mut self, cx: &mut Context<Self>) {
        self.dirty = false;
        cx.notify();
    }

    fn schedule_draft_save(&mut self, cx: &mut Context<Self>) {
        if store(cx).is_none() {
            return;
        }
        // 替换旧任务即取消旧计时器
        self.draft_save = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(DRAFT_DEBOUNCE).await;
            let _ = this.update(cx, |this, cx| this.save_draft_now(cx));
        }));
    }

    /// 立即投递一份草稿快照（跳过去抖）；序列化在写入线程完成。
    pub(crate) fn save_draft_now(&mut self, cx: &mut Context<Self>) {
        self.draft_save = None;
        if let Some(store) = store(cx) {
            store.write_draft(self.tab_draft(cx));
        }
    }

    /// The environment this tab really uses right now: its own override, or the workspace's
    /// active environment when it has none. A pinned environment that was deleted yields `None`.
    pub fn effective_environment(&self, cx: &App) -> Option<Ulid> {
        self.environment.resolve(variables::variables(cx))
    }

    /// Display name of [`Self::effective_environment`], or "No environment".
    pub fn environment_label(&self, cx: &App) -> SharedString {
        variables::variables(cx)
            .env(self.effective_environment(cx))
            .map(|e| SharedString::from(e.name.clone()))
            .unwrap_or_else(|| tr!("env_switcher.none"))
    }

    /// Pins this tab to `env` (or releases it back to the global environment) and saves the draft.
    pub fn set_environment(&mut self, env: TabEnvironment, cx: &mut Context<Self>) {
        if self.environment == env {
            return;
        }
        self.environment = env;
        self.auth.update(cx, |auth, _| auth.set_environment(env));
        self.save_draft_now(cx);
        cx.notify();
    }

    /// 草稿文件的内容：draft 快照 + 来源 + 是否有改动。
    pub fn tab_draft(&self, cx: &App) -> TabDraft {
        TabDraft {
            id: self.id,
            draft: self.draft(cx),
            saved_id: self.saved_id,
            dirty: self.dirty,
            folder: self.saved_folder,
            environment: self.environment,
        }
    }

    /// 用一份 RequestDraft 重建所有输入组件（恢复草稿 / 打开已保存请求）。
    /// 只走不发事件的程序化写入，因此不会置脏；`saved_id` / `saved_name` / `dirty` 由调用方设置。
    pub fn load_draft(
        &mut self,
        draft: &RequestDraft,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.method = draft.method;
        self.kind = draft.resolved_kind();
        self.mcp_settings = draft.mcp.clone();
        self.sync_mcp_inputs_from_settings(window, cx);
        self.diag_settings = draft.diag.clone();
        self.diag.reset();
        self.grpc_settings = draft.grpc.clone();
        self.grpc_state.reset();
        if let Some(ed) = &self.grpc_state.message_editor {
            ed.update(cx, |e, cx| {
                e.set_value(draft.grpc.message.clone(), window, cx)
            });
        }
        if draft.resolved_kind() == RequestKind::Grpc && !draft.grpc.proto_files.is_empty() {
            self.grpc_reload_protos(cx);
        }
        self.socketio_settings = draft.socketio.clone();
        self.socketio_state.reset();
        self.sync_socketio_inputs_from_settings(window, cx);
        self.mqtt_settings = draft.mqtt.clone();
        self.mqtt_state.reset();
        self.sync_mqtt_inputs_from_settings(window, cx);
        self.stun_turn_settings = draft.stun_turn.clone();
        self.stun_turn_state.reset();
        self.sync_stun_turn_inputs_from_settings(window, cx);
        self.webrtc_settings = draft.webrtc.clone();
        self.webrtc_state.reset();
        self.sync_webrtc_inputs_from_settings(window, cx);
        self.s3_settings = draft.s3.clone();
        self.webdav_settings = draft.webdav.clone();
        self.storage_state.reset();
        self.sync_storage_inputs_from_settings(window, cx);
        self.gql_sub.reset();
        self.sync_url_placeholder(window, cx);
        self.url_hint_dismissed = None;
        self.url
            .update(cx, |u, cx| u.set_value(draft.url.clone(), window, cx));
        self.path_params
            .update(cx, |t, cx| t.set_values(&draft.path_params, window, cx));
        self.params
            .update(cx, |t, cx| t.set_values(&draft.params, window, cx));
        self.headers
            .update(cx, |t, cx| t.set_values(&draft.headers, window, cx));
        self.disabled_global_headers = draft.disabled_global_headers.clone();
        self.description = draft.description.clone();
        if let Some(editor) = &self.docs_editor {
            editor.update(cx, |e, cx| {
                e.set_value(draft.description.clone(), window, cx)
            });
        }
        if let Some(tv) = &self.docs_preview_view {
            tv.update(cx, |s, cx| s.set_text(&draft.description, cx));
        }
        self.auth
            .update(cx, |a, cx| a.set_config(&draft.auth, window, cx));
        self.file_path = None;
        self.file_size = None;
        match &draft.body {
            BodyKind::None => self.body_mode = BodyMode::None,
            BodyKind::Raw { format, text } => {
                self.body_mode = BodyMode::Raw;
                self.raw_format = *format;
                if !text.is_empty() || self.body_editor.is_some() {
                    let editor = self.ensure_body_editor(window, cx);
                    editor.update(cx, |e, cx| e.set_value(text.clone(), window, cx));
                }
            }
            BodyKind::FormData { fields } => {
                self.body_mode = BodyMode::FormData;
                self.form_data
                    .update(cx, |t, cx| t.set_form_fields(fields, window, cx));
            }
            BodyKind::FormUrlEncoded { fields } => {
                self.body_mode = BodyMode::FormUrlEncoded;
                self.form
                    .update(cx, |t, cx| t.set_values(fields, window, cx));
            }
            BodyKind::GraphQl {
                query,
                variables,
                operation_name,
            } => {
                self.body_mode = BodyMode::GraphQl;
                if !query.is_empty() || self.gql_query.is_some() {
                    let editor = self.ensure_gql_query(window, cx);
                    editor.update(cx, |e, cx| e.set_value(query.clone(), window, cx));
                }
                if !variables.is_empty() || self.gql_variables.is_some() {
                    let editor = self.ensure_gql_variables(window, cx);
                    editor.update(cx, |e, cx| e.set_value(variables.clone(), window, cx));
                }
                if !operation_name.is_empty() || self.gql_operation_name.is_some() {
                    let inp = self.ensure_gql_operation_name(window, cx);
                    inp.update(cx, |i, cx| i.set_value(operation_name.clone(), window, cx));
                }
            }
            BodyKind::Binary { path, .. } => {
                self.body_mode = BodyMode::Binary;
                if !path.as_os_str().is_empty() {
                    self.file_path = Some(path.clone());
                    self.refresh_file_size(cx);
                }
            }
        }
        self.pre_ops
            .update(cx, |t, cx| t.set_pre_ops(&draft.pre_ops, window, cx));
        self.post_ops
            .update(cx, |t, cx| t.set_post_ops(&draft.post_ops, window, cx));
        self.pre_script_enabled = draft.pre_script.enabled;
        self.post_script_enabled = draft.post_script.enabled;
        if !draft.pre_script.code.is_empty() || self.pre_script_editor.is_some() {
            let editor = self.ensure_pre_script_editor(window, cx);
            editor.update(cx, |e, cx| {
                e.set_value(draft.pre_script.code.clone(), window, cx)
            });
        }
        if !draft.post_script.code.is_empty() || self.post_script_editor.is_some() {
            let editor = self.ensure_post_script_editor(window, cx);
            editor.update(cx, |e, cx| {
                e.set_value(draft.post_script.code.clone(), window, cx)
            });
        }
        self.ws_templates = draft.ws_messages.clone();
        self.options = draft.options.clone();
        self.apply_llm_display_defaults(cx);
        self.prepare_error = None;
        self.unresolved_vars.clear();
        self.refresh_body_hint(cx);
        cx.notify();
    }

    /// Appends a built-in JS snippet to the selected phase script editor.
    pub fn insert_script_snippet(
        &mut self,
        phase: ScriptPhase,
        snippet: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match phase {
            ScriptPhase::Pre => {
                let editor = self.ensure_pre_script_editor(window, cx);
                crate::script_snippets::insert_into_editor(
                    &editor,
                    &mut self.pre_script_enabled,
                    snippet,
                    window,
                    cx,
                );
            }
            ScriptPhase::Post => {
                let editor = self.ensure_post_script_editor(window, cx);
                crate::script_snippets::insert_into_editor(
                    &editor,
                    &mut self.post_script_enabled,
                    snippet,
                    window,
                    cx,
                );
            }
        }
        self.mark_dirty(cx);
    }

    /// 后台读取文件 Body 的大小（只用于显示）。
    fn refresh_file_size(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.file_path.clone() else {
            return;
        };
        cx.spawn(async move |this, cx| {
            let size = cx
                .background_spawn(async move { std::fs::metadata(&path).map(|m| m.len()).ok() })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.file_size = size;
                cx.notify();
            });
        })
        .detach();
    }
}

impl RequestTab {
    /// 用当前请求的地址、请求头、鉴权（含文件夹继承与变量）发 introspection 查询，
    /// 结果只放在本 Tab（会话内）。不执行任何前置 / 后置操作，也不写历史。
    pub fn fetch_graphql_schema(&mut self, cx: &mut Context<Self>) {
        if matches!(self.gql_schema, SchemaStatus::Loading) {
            return;
        }
        let mut raw = self.draft(cx);
        raw.method = Method::Post;
        raw.body = BodyKind::GraphQl {
            query: graphql::INTROSPECTION_QUERY.to_string(),
            variables: String::new(),
            operation_name: String::new(),
        };
        let (resolved, env_id) = self.resolve_effective_draft_readonly(raw, cx);
        let req = match http::prepare(&resolved.draft) {
            Ok(req) => req,
            Err(e) => {
                self.gql_schema = SchemaStatus::Failed(e.to_string());
                cx.notify();
                return;
            }
        };
        let request = bridge::send_with_env(cx, req, self.options.clone(), env_id, None);
        self.gql_schema = SchemaStatus::Loading;
        self.gql_task = Some(cx.spawn(async move |this, cx| {
            let outcome = request.await;
            let result = match outcome {
                Ok(Ok(resp)) => {
                    if resp.body.memory().is_none() {
                        Err(tr!("request.graphql_schema_too_large").to_string())
                    } else {
                        cx.background_spawn(async move {
                            match resp.body.memory() {
                                Some(bytes) => {
                                    graphql::schema_from_response(bytes).map_err(|e| e.to_string())
                                }
                                None => Err(String::new()),
                            }
                        })
                        .await
                    }
                }
                Ok(Err(e)) => Err(e.to_string()),
                Err(e) => Err(e.to_string()),
            };
            let _ = this.update(cx, |this, cx| {
                this.gql_task = None;
                match result {
                    Ok(schema) => {
                        this.gql_schema = SchemaStatus::Ready {
                            types: schema.type_count(),
                        };
                        *this.gql_slot.borrow_mut() = Some(Rc::new(schema));
                    }
                    Err(e) => this.gql_schema = SchemaStatus::Failed(e),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// 当前 Tab 已加载的 schema。
    #[cfg(test)]
    pub fn graphql_schema(&self) -> Option<Rc<getcat_core::graphql::Schema>> {
        self.gql_slot.borrow().clone()
    }

    pub fn send(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Reject new sends while switching workspaces or while an HTTP request is already in flight.
        if workspaces::is_switching(cx) || self.response.is_in_flight() {
            return;
        }
        // WebSocket 地址：未连接则连接；已连接时 ⌘⏎ 发送编辑器里的消息
        if self.is_websocket(cx) {
            if self.ws.can_send() {
                self.ws_send(window, cx);
            } else {
                self.ws_connect(cx);
            }
            return;
        }
        if self.is_mcp() {
            self.mcp_primary(window, cx);
            return;
        }
        if self.is_diagnostics() {
            self.diag_start(cx);
            return;
        }
        if self.is_grpc() {
            self.grpc_primary(window, cx);
            return;
        }
        if self.is_socketio() {
            if self.socketio_state.can_emit() {
                self.socketio_emit(window, cx);
            } else {
                self.socketio_connect(cx);
            }
            return;
        }
        if self.is_mqtt() {
            if self.mqtt_state.can_publish() {
                self.mqtt_publish(window, cx);
            } else {
                self.mqtt_connect(cx);
            }
            return;
        }
        if self.is_stun_turn() {
            self.stun_turn_start(cx);
            return;
        }
        if self.is_webrtc() {
            if self.webrtc_state.can_send() {
                self.webrtc_send_data(window, cx);
            } else {
                self.webrtc_connect(cx);
            }
            return;
        }
        if self.is_storage() {
            self.storage_primary_action(cx);
            return;
        }
        if self.is_graphql_subscription(cx) {
            self.gql_subscribe(cx);
            return;
        }
        self.gql_sub.reset();
        // 时间轴的起点：前置操作与变量替换也算进「准备」阶段
        let origin = Instant::now();
        // 保留一份发送前的原文草稿（未展开 `{{var}}`，不落盘明文 secret）用于历史记录
        let raw_draft = self.draft(cx);
        // 前置操作在变量表副本上执行，再按副本替换
        let chain = collections::chain(cx, self.saved_folder);
        // 先按文件夹配置合成有效请求（继承鉴权 / 请求头 / base URL / 前后置操作），再走变量
        let (effective, sources) =
            collections::effective_draft(cx, self.saved_folder, raw_draft.clone());
        let pre_scripts = sources.effective_pre_scripts(&effective.pre_script);
        let post_scripts = sources.effective_post_scripts(&effective.post_script);
        let env_id = self.effective_environment(cx);

        if pre_scripts.is_empty() {
            let prepared = variables::prepare_send_for_env(cx, &chain, env_id, effective);
            self.unresolved_vars = prepared.resolved.unresolved;
            let mut draft = prepared.resolved.draft;
            let req = match http::prepare(&draft) {
                Ok(r) => r,
                Err(e) => {
                    // 请求发不出去：丢掉副本，前置操作的写入不进全局、不落盘（反复点发送也不会反复写）
                    self.pre_results.clear();
                    self.pre_scripts.clear();
                    self.sent_post_ops.clear();
                    self.sent_post_scripts.clear();
                    self.sent_draft = None;
                    self.sent_env = None;
                    self.sent_at = None;
                    let empty_url = matches!(e, RequestError::EmptyUrl);
                    self.prepare_error = Some(e);
                    if empty_url {
                        self.focus_url(window, cx);
                    }
                    cx.notify();
                    return;
                }
            };
            self.history_origin = None;
            self.probe = ProbeState::Idle;
            // 请求确定会发出：提交前置操作的写入（值没变时 update 不写盘）
            if let Some(next) = prepared.next {
                variables::update(cx, |sets| *sets = next);
            }
            self.pre_results = prepared.pre_results;
            self.pre_scripts.clear();
            // 断言的期望值在上面已经替换完：一份随完成任务进后台执行，一份留给请求失败时标记「未执行」
            let post_ops: Vec<PostOp> = std::mem::take(&mut draft.post_ops);
            self.sent_post_ops = post_ops.clone();
            self.sent_post_scripts = post_scripts.clone();
            self.sent_draft = Some(raw_draft);
            self.sent_at = Some(Instant::now());
            self.sent_env = env_id;
            self.prepare_error = None;
            self.notice = None;
            self.sse_live_scroll.set_offset(point(px(0.), px(0.)));
            self.generation += 1;
            let generation = self.generation;
            self.dispatch_http_request(
                generation,
                origin,
                req,
                env_id,
                chain,
                post_ops,
                post_scripts,
                window,
                cx,
            );
            return;
        }

        // With active pre-request JS scripts, run the pre-send pipeline on a background thread
        // so slow or looping scripts never block the GPUI UI thread and can be cancelled cleanly.
        self.probe = ProbeState::Idle;
        self.prepare_error = None;
        self.notice = None;
        self.pretty_task = None;
        self.json_table_task = None;
        self.lines_selection.set_doc(None, window, cx);
        self.apply_llm_display_defaults(cx);
        self.llm_mode_touched_in_flight = false;
        if self.should_trim_previous_response() {
            self.schedule_heap_trim(cx);
        }
        self.sse_live_scroll.set_offset(point(px(0.), px(0.)));
        self.generation += 1;
        let generation = self.generation;
        let workspace_token = workspaces::current_token(cx);
        let cancel = CancelFlag::new();
        let cancelled = cancel.handle();
        let sets_snapshot = variables::effective_sets(cx, None);
        let chain_bg = chain.clone();
        let pre_task = cx.spawn_in(window, async move |this, cx| {
            let cancel_bg = cancelled.clone();
            let bg = cx
                .background_spawn(async move {
                    catch_unwind(AssertUnwindSafe(|| {
                        pipeline::prepare_send_with_scripts(
                            effective,
                            &pre_scripts,
                            &sets_snapshot,
                            &chain_bg,
                            env_id,
                            &[],
                            Some(cancel_bg),
                        )
                    }))
                })
                .await;
            if cancelled.load(Ordering::Relaxed) {
                return;
            }
            let _ = this.update_in(cx, |this, window, cx| {
                if this.generation != generation
                    || !workspaces::is_token_current(cx, workspace_token)
                {
                    return;
                }
                let prepared = match bg {
                    Ok(p) => p,
                    Err(payload) => {
                        let msg = if let Some(s) = payload.downcast_ref::<&str>() {
                            (*s).to_string()
                        } else if let Some(s) = payload.downcast_ref::<String>() {
                            s.clone()
                        } else {
                            "unknown panic".to_string()
                        };
                        this.pre_results.clear();
                        this.pre_scripts.clear();
                        this.sent_post_ops.clear();
                        this.sent_post_scripts.clear();
                        this.sent_draft = None;
                        this.sent_env = None;
                        this.sent_at = None;
                        this.response = ResponseState::Failed {
                            error: RequestError::PreScript(msg),
                            timeline: None,
                            ops: None,
                        };
                        bump_activity_pulse(cx);
                        cx.notify();
                        return;
                    }
                };
                if let Some(err) = prepared.pre_script_error {
                    let post_ops: Vec<PostOp> = prepared.resolved.draft.post_ops;
                    let ops_report = OpsReport {
                        pre: prepared.pre_results,
                        pre_scripts: prepared.pre_scripts,
                        post: ops::skip_all(&post_ops),
                    };
                    this.pre_results.clear();
                    this.pre_scripts.clear();
                    this.sent_post_ops.clear();
                    this.sent_post_scripts.clear();
                    this.sent_draft = None;
                    this.sent_env = None;
                    this.sent_at = None;
                    this.response = ResponseState::Failed {
                        error: RequestError::PreScript(err),
                        timeline: None,
                        ops: ops_report.has_content().then(|| Box::new(ops_report)),
                    };
                    bump_activity_pulse(cx);
                    cx.notify();
                    return;
                }
                this.unresolved_vars = prepared.resolved.unresolved;
                let mut draft = prepared.resolved.draft;
                let post_ops: Vec<PostOp> = std::mem::take(&mut draft.post_ops);
                let req = match http::prepare(&draft) {
                    Ok(r) => r,
                    Err(e) => {
                        this.pre_results.clear();
                        this.pre_scripts.clear();
                        this.sent_post_ops.clear();
                        this.sent_post_scripts.clear();
                        this.sent_draft = None;
                        this.sent_env = None;
                        this.sent_at = None;
                        let empty_url = matches!(e, RequestError::EmptyUrl);
                        this.prepare_error = Some(e);
                        this.response = ResponseState::Idle;
                        if empty_url {
                            this.focus_url(window, cx);
                        }
                        bump_activity_pulse(cx);
                        cx.notify();
                        return;
                    }
                };
                this.history_origin = None;
                if let Some(next) = prepared.next {
                    variables::update(cx, |sets| *sets = next);
                }
                this.pre_results = prepared.pre_results;
                this.pre_scripts = prepared.pre_scripts;
                this.sent_post_ops = post_ops.clone();
                this.sent_post_scripts = post_scripts.clone();
                this.sent_draft = Some(raw_draft);
                this.sent_at = Some(Instant::now());
                this.sent_env = env_id;
                this.dispatch_http_request(
                    generation,
                    origin,
                    req,
                    env_id,
                    chain,
                    post_ops,
                    post_scripts,
                    window,
                    cx,
                );
            });
        });
        self.response = ResponseState::InFlight {
            started: Instant::now(),
            received: 0,
            total: None,
            live: None,
            live_view: None,
            timeline: None,
            _tasks: vec![pre_task],
            _cancel: cancel,
        };
        bump_activity_pulse(cx);
        cx.notify();
    }

    #[allow(clippy::too_many_arguments)]
    fn dispatch_http_request(
        &mut self,
        generation: u64,
        origin: Instant,
        req: http::HttpRequest,
        env_id: Option<Ulid>,
        chain: Vec<Ulid>,
        post_ops: Vec<PostOp>,
        post_scripts: Vec<ScriptUnit>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.pretty_task = None;
        self.json_table_task = None;
        self.lines_selection.set_doc(None, window, cx);
        self.apply_llm_display_defaults(cx);
        self.llm_mode_touched_in_flight = false;
        if self.should_trim_previous_response() {
            self.schedule_heap_trim(cx);
        }
        let workspace_token = workspaces::current_token(cx);
        cx.default_global::<SendPulse>().0 += 1;

        let post_script_sets = (!post_scripts.is_empty())
            .then(|| variables::effective_sets(cx, Some(req.url.as_str())));
        let (tx, mut rx) = mpsc::channel::<http::StreamEvent>(64);
        let request_task =
            bridge::send_since_with_env(cx, req, self.options.clone(), env_id, Some(tx), origin);

        // Shared timestamp of the last `RequestTab` notify emitted by `progress_task` so
        // `tick_task` skips redundant full-tab redraws within the same tick window.
        let last_progress_notify: Rc<Cell<Option<Instant>>> = Rc::new(Cell::new(None));
        let last_progress_for_progress = last_progress_notify.clone();

        // Stream event receiver: SSE chunk bursts are pushed incrementally into the isolated
        // `SseLiveView` child entity at `SSE_NOTIFY_INTERVAL` (20 Hz Default / 30 Hz Quality)
        // without triggering full `RequestTab::render()` frames.
        let progress_task = cx.spawn_in(window, async move |this, cx| {
            enum Wake {
                Event(Option<http::StreamEvent>),
                Flush,
            }
            enum BatchOutcome {
                Stop,
                Unchanged,
                Notified { pushed_chunk: bool },
                Deferred { remaining: Duration },
            }
            let mut last_sse_notify = None;
            let mut flush_timer: Option<Task<()>> = None;
            loop {
                let wake = match flush_timer.as_mut() {
                    Some(timer) => tokio::select! {
                        biased;
                        ev = rx.recv() => Wake::Event(ev),
                        _ = timer => Wake::Flush,
                    },
                    None => Wake::Event(rx.recv().await),
                };
                match wake {
                    Wake::Flush => {
                        flush_timer = None;
                        let now = cx.background_executor().now();
                        let keep_going = this
                            .update(cx, |this, cx| {
                                if this.generation != generation {
                                    return false;
                                }
                                this.flush_sse_live(cx);
                                true
                            })
                            .unwrap_or(false);
                        last_sse_notify = Some(now);
                        if !keep_going {
                            break;
                        }
                    }
                    Wake::Event(None) => {
                        if flush_timer.take().is_some() {
                            let _ = this.update(cx, |this, cx| {
                                if this.generation == generation {
                                    this.flush_sse_live(cx);
                                }
                            });
                        }
                        break;
                    }
                    Wake::Event(Some(first)) => {
                        let mut batch = vec![first];
                        while let Ok(ev) = rx.try_recv() {
                            batch.push(ev);
                        }
                        let now = cx.background_executor().now();
                        let last_progress = last_progress_for_progress.clone();
                        let outcome = this
                            .update(cx, |this, cx| {
                                if this.generation != generation {
                                    return BatchOutcome::Stop;
                                }
                                let sse_mode = this.sse_mode;
                                let sse_markdown = this.sse_markdown;
                                let parse_think_tags = this.llm_parse_think_tags_cached;
                                let sse_scroll = this.sse_live_scroll.clone();
                                let tab_weak = cx.entity().downgrade();
                                let ResponseState::InFlight {
                                    started,
                                    received,
                                    total,
                                    live,
                                    live_view,
                                    timeline,
                                    ..
                                } = &mut this.response
                                else {
                                    return BatchOutcome::Unchanged;
                                };
                                let mut changed = false;
                                let mut pushed_chunk = false;
                                let mut non_chunk_changed = false;
                                for ev in batch {
                                    match ev {
                                        http::StreamEvent::Head { content_type, .. } => {
                                            if getcat_core::sse::is_sse(content_type.as_deref()) {
                                                let keep_raw = sse_mode == SseBodyMode::Raw;
                                                *live = Some(SseLive::with_keep_raw(keep_raw));
                                                *live_view = Some(cx.new(|_| {
                                                    SseLiveView::new(
                                                        sse_mode,
                                                        sse_markdown,
                                                        parse_think_tags,
                                                        tab_weak.clone(),
                                                        sse_scroll.clone(),
                                                    )
                                                }));
                                                changed = true;
                                                non_chunk_changed = true;
                                            }
                                        }
                                        http::StreamEvent::Chunk(chunk) => {
                                            if let Some(live) = live {
                                                let elapsed = started.elapsed();
                                                *received =
                                                    received.saturating_add(chunk.len() as u64);
                                                live.push(&chunk, elapsed);
                                                pushed_chunk = true;
                                                changed = true;
                                            }
                                        }
                                        http::StreamEvent::Progress(p) => {
                                            *received = p.received;
                                            *total = p.total;
                                            changed = true;
                                            non_chunk_changed = true;
                                        }
                                        http::StreamEvent::Timeline(t) => {
                                            *timeline = Some(t);
                                            changed = true;
                                            non_chunk_changed = true;
                                        }
                                    }
                                }
                                if !changed {
                                    return BatchOutcome::Unchanged;
                                }
                                let sse_interval = match settings::current(cx).render_mode {
                                    getcat_core::model::RenderMode::Default => SSE_NOTIFY_INTERVAL,
                                    getcat_core::model::RenderMode::Quality => {
                                        SSE_NOTIFY_INTERVAL_QUALITY
                                    }
                                };
                                let elapsed_since_notify =
                                    last_sse_notify.map(|prev| now.saturating_duration_since(prev));
                                if !non_chunk_changed
                                    && pushed_chunk
                                    && let Some(elapsed) = elapsed_since_notify
                                    && elapsed < sse_interval
                                {
                                    return BatchOutcome::Deferred {
                                        remaining: sse_interval - elapsed,
                                    };
                                }
                                if pushed_chunk {
                                    this.flush_sse_live(cx);
                                }
                                if non_chunk_changed {
                                    last_progress.set(Some(now));
                                    cx.notify();
                                }
                                BatchOutcome::Notified { pushed_chunk }
                            })
                            .unwrap_or(BatchOutcome::Stop);
                        match outcome {
                            BatchOutcome::Stop => break,
                            BatchOutcome::Unchanged => {}
                            BatchOutcome::Notified { pushed_chunk } => {
                                flush_timer = None;
                                last_sse_notify = if pushed_chunk { Some(now) } else { None };
                            }
                            BatchOutcome::Deferred { remaining } => {
                                if flush_timer.is_none() {
                                    flush_timer = Some(cx.background_executor().timer(remaining));
                                }
                            }
                        }
                    }
                }
            }
        });

        // 计时任务：每 TICK_INTERVAL 触发一次重绘，让状态行的耗时实时更新；generation 变化即退出。
        // Relaxes from 100 ms (< 10 s) to 1000 ms (>= 10 s) to match `format_live_elapsed`, and
        // skips its notify when `progress_task` already notified `RequestTab` within the interval.
        let tick_started = cx.background_executor().now();
        let tick_task = cx.spawn(async move |this, cx| {
            loop {
                let elapsed = cx
                    .background_executor()
                    .now()
                    .saturating_duration_since(tick_started);
                let mode = this
                    .read_with(cx, |_, cx| settings::current(cx).render_mode)
                    .unwrap_or_default();
                let tick_interval = elapsed_tick_interval_for(elapsed, mode);
                cx.background_executor().timer(tick_interval).await;
                let now = cx.background_executor().now();
                let keep_going = this
                    .update(cx, |this, cx| {
                        if this.generation != generation {
                            return false;
                        }
                        let recently_notified = last_progress_notify.get().is_some_and(|prev| {
                            now.saturating_duration_since(prev) < tick_interval
                        });
                        if !recently_notified {
                            cx.notify();
                        }
                        true
                    })
                    .unwrap_or(false);
                if !keep_going {
                    break;
                }
            }
        });

        // 后台准备阶段的取消旗标：随 InFlight 一起 drop 即置位
        let cancel = CancelFlag::new();
        let cancelled = cancel.handle();
        let post_scripts_ctx = post_script_sets.map(|sets| PostScriptContext {
            units: post_scripts,
            sets,
            chain,
            env_id,
            cancel: Some(cancelled.clone()),
        });

        // 完成任务：等待请求 → 后台准备视图（可取消）→ 回主线程写入（generation 不匹配则丢弃）。
        let completion_task = cx.spawn_in(window, async move |this, cx| {
            let outcome: Result<HttpResponse, RequestError> = match request_task.await {
                Ok(inner) => inner,
                Err(e) => Err(RequestError::Other(e.to_string())),
            };
            let prepared = match outcome {
                Ok(HttpResponse { meta, body }) => {
                    // prepare_guarded_with_scripts 把后台 panic 转成 Err（spec §11），取消仍是 None
                    let guarded = cx
                        .background_spawn(async move {
                            prepare_guarded_with_scripts(
                                meta,
                                body,
                                post_ops,
                                post_scripts_ctx,
                                || cancelled.load(Ordering::Relaxed),
                            )
                        })
                        .await;
                    match guarded {
                        Some(result) => result,
                        // 已取消：不回写任何东西
                        None => return,
                    }
                }
                Err(e) => Err(e),
            };
            let _ = this.update_in(cx, |this, window, cx| {
                if !workspaces::is_token_current(cx, workspace_token) {
                    return;
                }
                this.apply_outcome(generation, prepared, window, cx)
            });
        });

        self.response = ResponseState::InFlight {
            started: Instant::now(),
            received: 0,
            total: None,
            live: None,
            live_view: None,
            timeline: None,
            _tasks: vec![progress_task, tick_task, completion_task],
            _cancel: cancel,
        };
        bump_activity_pulse(cx);
        cx.notify();
    }

    /// Captures the raw (unexpanded) request draft and environment/folder metadata before a
    /// non-HTTP operation runs, so recorded history never persists expanded secrets.
    pub(crate) fn snapshot_history_context(&self, cx: &App) -> HistoryContext {
        let env_id = self.effective_environment(cx);
        let env_name = env_id.and_then(|id| {
            variables::variables(cx)
                .environments
                .iter()
                .find(|e| e.id == id)
                .map(|e| e.name.clone())
        });
        HistoryContext {
            draft: self.draft(cx),
            folder: self.saved_folder,
            saved_id: self.saved_id,
            saved_name: self.saved_name.as_ref().map(|s| s.to_string()),
            env_id,
            env_name,
            workspace_token: workspaces::current_token(cx),
        }
    }

    /// 开了「保存响应」时把响应摘要挂到历史条目上、正文（截到上限）交给写入线程。
    /// 正文在这里写而不是等 Workspace 记录：BodyStore 只在这一刻还在手里。
    fn keep_history_response(
        entry: &mut HistoryEntry,
        body: &BodyStore,
        view: &ResponseView,
        cx: &App,
    ) {
        let history = &settings::current(cx).history;
        if !history.save_responses {
            return;
        }
        let bytes = body.head(history.max_body_bytes());
        let truncated = (bytes.len() as u64) < body.len();
        let body_file = !bytes.is_empty();
        if body_file && let Some(store) = store(cx) {
            store.write_history_body(entry.id, bytes.to_vec());
        }
        entry.response = Some(HistoryResponse {
            content_type: view.meta.content_type.clone(),
            headers: view.meta.headers.clone(),
            body_file,
            truncated,
        });
    }

    /// 请求结果的唯一写入口（取消由 `cancel()` 直接写 Failed）：
    /// generation 不匹配（已取消或已重发）则直接丢弃，过期响应不得覆盖新状态。
    pub(crate) fn apply_outcome(
        &mut self,
        generation: u64,
        outcome: Result<Prepared, RequestError>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.generation != generation || workspaces::is_switching(cx) {
            return;
        }
        // 本次发送的前置结果与后置快照：无论成败都在这里取走
        let pre = std::mem::take(&mut self.pre_results);
        let pre_scripts = std::mem::take(&mut self.pre_scripts);
        let sent_post_ops = std::mem::take(&mut self.sent_post_ops);
        self.sent_post_scripts.clear();
        let sent_draft = self.sent_draft.take();
        let sent_at = self.sent_at.take();
        let sent_env = self.sent_env.take();
        let sent_env_name = sent_env.and_then(|id| {
            variables::variables(cx)
                .environments
                .iter()
                .find(|e| e.id == id)
                .map(|e| e.name.clone())
        });
        let saved_id = self.saved_id;
        let saved_name = self.saved_name.as_ref().map(|s| s.to_string());
        self.pretty_task = None;
        self.json_table_task = None;
        let had_large_prev = self.should_trim_previous_response();
        let mut history_entry = None;
        let mut keep_response_editor = false;
        match outcome {
            Ok((body, mut view, report)) => {
                // For JSON responses above `PRETTY_AUTO_MAX_BYTES`, eager pretty-printing was
                // skipped: temporarily switch the tab to Raw so Virtual Raw opens immediately,
                // and remember to restore Pretty on the next smaller JSON response unless the user
                // explicitly toggles Pretty/Raw.
                if view.pretty.is_none() && view.can_pretty {
                    if self.pretty {
                        self.pretty = false;
                        self.pretty_auto_deferred = true;
                    }
                } else if view.pretty.is_some() && self.pretty_auto_deferred {
                    self.pretty = true;
                    self.pretty_auto_deferred = false;
                } else if !self.pretty && view.raw.is_none() {
                    view.ensure_raw(&body);
                }
                if let Some(raw_draft) = sent_draft {
                    history_entry = Some(HistoryEntry {
                        id: Ulid::generate(),
                        timestamp: now_ms(),
                        draft: raw_draft,
                        status: Some(view.meta.status),
                        duration_ms: view.meta.duration.as_millis() as u64,
                        body_len: Some(view.meta.body_len),
                        error: None,
                        folder: self.saved_folder,
                        response: None,
                        saved_id,
                        saved_name: saved_name.clone(),
                        env_id: sent_env,
                        env_name: sent_env_name.clone(),
                        is_sse: view.sse.is_some(),
                        schedule_id: None,
                        schedule_name: None,
                        status_label: None,
                        detail: None,
                    });
                }
                if let Some(entry) = history_entry.as_mut() {
                    Self::keep_history_response(entry, &body, &view, cx);
                }
                // Merge live streaming timestamps (TTFT, first thinking, first answer) captured in flight.
                if let Some(sse) = view.sse.as_mut()
                    && let ResponseState::InFlight {
                        live: Some(live), ..
                    } = &self.response
                {
                    sse.apply_live_timings(
                        live.first_delta,
                        live.first_thinking,
                        live.first_answer,
                    );
                }
                if !self.llm_mode_touched_in_flight {
                    self.apply_llm_display_defaults(cx);
                }
                self.llm_mode_touched_in_flight = false;
                if self.is_active {
                    // A-tier: load into the single lazy read-only editor (unless rendered as a
                    // Markdown preview); B/C-tier render directly from the virtualized line list.
                    if !self.is_markdown_preview_for(&view)
                        && let Some(doc) = self.current_doc(&view)
                        && doc.tier == ViewTier::Editor
                    {
                        let lang = self.editor_language_for_current_doc(&view);
                        let text = doc.shared_text();
                        let editor = self.ensure_response_editor(lang, window, cx);
                        editor.update(cx, |e, cx| e.set_value(text, window, cx));
                        keep_response_editor = true;
                    }
                } else {
                    // Response finished in a background tab: dehydrate formatted docs immediately
                    // and hydrate on demand when the tab is reactivated.
                    view.dehydrate();
                }
                self.body_scroll.scroll_to_item(0, ScrollStrategy::Top);
                self.md_scroll.set_offset(point(px(0.), px(0.)));
                self.headers_scroll.set_offset(point(px(0.), px(0.)));
                self.advanced_scroll.set_offset(point(px(0.), px(0.)));
                self.llm_adv
                    .outline_scroll
                    .set_offset(point(px(0.), px(0.)));
                self.llm_adv
                    .content_scroll
                    .set_offset(point(px(0.), px(0.)));
                let mut report = report;
                if let Some(report) = report.as_mut() {
                    // generation 已在函数开头校验：过期回调不会走到这里，提取值也就不会写盘。
                    // 必须在组装 OpsReport 之前调：写不进去的提取行在这里才被改写为「跳过」。
                    // 文件夹取响应到达时的 saved_folder 是有意的：请求在途中被移动 / 文件夹被删时
                    // 会同步 Tab 的 saved_folder，发送时的文件夹可能已经不存在了
                    let chain = collections::chain(cx, self.saved_folder);
                    variables::apply_extracted_for_env(cx, &chain, sent_env, report);
                }
                let ops_report = OpsReport {
                    pre,
                    pre_scripts,
                    post: report.unwrap_or_default(),
                };
                let ops = ops_report.has_content().then(|| Box::new(ops_report));
                let probe_url = view.meta.connection.as_ref().map(|c| c.final_url.clone());
                self.response = ResponseState::Done { body, view, ops };
                self.response_section = ResponseSection::Body;
                if self.options.security_probe
                    && let Some(url) = probe_url
                {
                    self.start_probe(&url, cx);
                }
                if self.is_active {
                    self.sync_lines_selection(window, cx);
                } else {
                    self.lines_selection.set_doc(None, window, cx);
                }
            }
            Err(error) => {
                // 取消是用户主动放弃，结果丢弃；其余失败（网络错误、后台处理异常）保留前置结果
                // （写入已在发送时提交），后置操作一律记为「请求失败，未执行」（spec 前后置操作 · 限制）
                let ops = if matches!(error, RequestError::Cancelled) {
                    None
                } else {
                    if let Some(raw_draft) = sent_draft {
                        history_entry = Some(HistoryEntry {
                            id: Ulid::generate(),
                            timestamp: now_ms(),
                            draft: raw_draft,
                            status: None,
                            duration_ms: sent_at
                                .map(|s| s.elapsed().as_millis() as u64)
                                .unwrap_or(0),
                            body_len: None,
                            error: Some(error.to_string()),
                            folder: self.saved_folder,
                            response: None,
                            saved_id,
                            saved_name,
                            env_id: sent_env,
                            env_name: sent_env_name,
                            is_sse: false,
                            schedule_id: None,
                            schedule_name: None,
                            status_label: None,
                            detail: None,
                        });
                    }
                    let post = ops::skip_all(&sent_post_ops);
                    let ops_report = OpsReport {
                        pre,
                        pre_scripts,
                        post,
                    };
                    ops_report.has_content().then(|| Box::new(ops_report))
                };
                // 失败前最后一份时间轴（带失败阶段）在 InFlight 里；取消不保留
                let timeline = match &mut self.response {
                    ResponseState::InFlight { timeline, .. }
                        if !matches!(error, RequestError::Cancelled) =>
                    {
                        timeline.take()
                    }
                    _ => None,
                };
                self.response = ResponseState::Failed {
                    error,
                    timeline,
                    ops,
                };
                self.lines_selection.set_doc(None, window, cx);
            }
        }
        if had_large_prev {
            self.schedule_heap_trim(cx);
        }
        // Drop the response editor whenever the new state does not need one (background tab,
        // B/C-tier, binary, or error) so its tree-sitter parser and Rope are reclaimed immediately.
        if !keep_response_editor {
            self.response_editor = None;
        }
        if let Some(entry) = history_entry {
            cx.default_global::<CompletedRequest>()
                .0
                .borrow_mut()
                .push(entry);
        }
        bump_activity_pulse(cx);
        self.reset_filter_source(window, cx);
        cx.notify();
    }

    /// 取消进行中的请求：递增 generation 让在途任务的回调失效，drop 掉任务本身，状态显示"已取消"。
    pub fn cancel(&mut self, cx: &mut Context<Self>) {
        if self.gql_sub.phase.is_active() {
            self.gql_sub_stop(cx);
            return;
        }
        if !self.response.is_in_flight() {
            return;
        }
        self.generation += 1;
        self.pretty_task = None;
        self.json_table_task = None;
        self.lines_selection.clear_doc();
        self.pre_results.clear();
        self.pre_scripts.clear();
        self.sent_post_ops.clear();
        self.sent_post_scripts.clear();
        self.sent_draft = None;
        self.sent_env = None;
        self.sent_at = None;
        // 取消是用户主动放弃：前后置结果一并丢弃（spec 前后置操作 · 限制）
        self.response = ResponseState::Failed {
            error: RequestError::Cancelled,
            timeline: None,
            ops: None,
        };
        bump_activity_pulse(cx);
        cx.notify();
    }

    /// 清空响应：整块回到「未发送」，不只是抹掉正文。
    ///
    /// 目的是**释放**——大响应的 `BodyStore` 可能是 `Spilled`，换掉 `response` 才会 drop
    /// 掉 `SpillFile`、把临时文件删干净。也正因如此这一步不可逆，但响应重发即可拿回，
    /// 所以不弹确认框。
    pub fn clear_response(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.lines_selection.set_doc(None, window, cx);
        self.pretty_task = None;
        self.json_table_task = None;
        if matches!(self.response, ResponseState::Idle) {
            return;
        }
        // 必须先自增：在途的进度 / 完成回调靠 generation 判断自己是否过期（见 apply_outcome），
        // 先把号改掉，换 response 时被 drop 的任务就再也写不回来了
        self.generation += 1;
        let was_in_flight = self.response.is_in_flight();
        let had_done = matches!(self.response, ResponseState::Done { .. });
        self.response = ResponseState::Idle;
        if had_done {
            self.schedule_heap_trim(cx);
        }
        if was_in_flight {
            bump_activity_pulse(cx);
        }
        // 在途请求的前置结果与后置快照随它一起作废（完成回调已因 generation 失效，不会再来取）
        self.pre_results.clear();
        self.pre_scripts.clear();
        self.sent_post_ops.clear();
        self.sent_post_scripts.clear();
        self.sent_draft = None;
        self.sent_env = None;
        self.sent_at = None;
        // Drop the lazy response editor so its Rope and tree-sitter state are reclaimed cleanly
        // and stale text cannot reappear in a later search.
        self.response_editor = None;
        self.notice = None;
        self.reset_filter_source(window, cx);
        // 未解析变量提示挂在这次响应上（发送时算的），响应被清空后一起清掉
        self.unresolved_vars.clear();
        // 「证书」页签在 Idle 下不再出现，停在那一页会落到空态分支
        self.response_section = ResponseSection::Body;
        self.body_scroll.scroll_to_item(0, ScrollStrategy::Top);
        self.sse_live_scroll.set_offset(point(px(0.), px(0.)));
        self.md_scroll.set_offset(point(px(0.), px(0.)));
        self.headers_scroll.set_offset(point(px(0.), px(0.)));
        self.advanced_scroll.set_offset(point(px(0.), px(0.)));
        cx.notify();
    }

    /// ⌘F / 工具栏搜索按钮：按协议分派到 MCP 结果区、WebSocket 详情/过滤框，或 HTTP 只读编辑器。
    pub fn find_in_response(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_mcp() {
            let mcp = self.ensure_mcp(window, cx);
            mcp.update(cx, |m, cx| m.open_find(window, cx));
            return;
        }
        if self.is_websocket(cx) {
            if self.ws.selected.is_some() {
                self.ws_open_find(window, cx);
            } else {
                let input = self.ensure_ws_filter_input(window, cx);
                input.update(cx, |i, cx| i.focus(window, cx));
            }
            return;
        }
        self.rehydrate_response(window, cx);
        // When in Advanced structured LLM view, switch to Raw / Source so Cmd+F can search the
        // complete wire payload in the read-only editor.
        let mut switched_from_advanced = false;
        if let ResponseState::Done { view, .. } = &self.response {
            if let Some(sse) = &view.sse
                && self.effective_sse_mode(sse) == SseBodyMode::Advanced
            {
                self.set_sse_mode(SseBodyMode::Raw, window, cx);
                switched_from_advanced = true;
            } else if view.llm_json.is_some() && self.llm_json_mode == LlmJsonMode::Advanced {
                self.set_llm_json_mode(LlmJsonMode::Source, window, cx);
                switched_from_advanced = true;
            }
        }
        let was_markdown = self.is_http_markdown_active();
        let (lang, is_llm_md) = {
            let ResponseState::Done { view, .. } = &self.response else {
                self.notice = Some(Notice::NoResponse);
                cx.notify();
                return;
            };
            // SSE 的事件列表视图与 B/C 档一样没有编辑器可搜
            if view.sse.is_some() && self.current_doc(view).is_none() {
                self.notice = Some(Notice::SseEventsSearch);
                cx.notify();
                return;
            }
            let Some(doc) = self.current_doc(view) else {
                self.notice = Some(Notice::BinarySearch);
                cx.notify();
                return;
            };
            if doc.tier != ViewTier::Editor {
                self.notice = Some(Notice::VirtualSearch);
                cx.notify();
                return;
            }
            if doc.doc.line_count() == 0 {
                self.notice = Some(Notice::EmptyBodySearch);
                cx.notify();
                return;
            }
            (
                self.editor_language_for_current_doc(view),
                view.sse.is_some()
                    || (view.llm_json.is_some() && self.llm_json_mode == LlmJsonMode::Concise),
            )
        };
        let switched = self.response_section != ResponseSection::Body
            || was_markdown
            || switched_from_advanced;
        if was_markdown {
            if is_llm_md {
                self.set_done_sse_markdown(false, window, cx);
            } else {
                self.set_pretty(false, window, cx);
            }
        }
        let editor = self.ensure_response_editor(lang, window, cx);
        self.response_section = ResponseSection::Body;
        self.notice = None;
        // 立即聚焦：调用返回时焦点就该在编辑器上（"已在 Body"路径紧接着就要 `dispatch_action`，
        // 切换路径也靠这一次让状态同步可见）。切换路径下面还会再聚焦一次，两次各有各的必要：
        // 这一帧编辑器还没进分发树，`window.draw` 会把不在树里的焦点丢掉。
        editor.update(cx, |e, cx| e.focus(window, cx));
        if switched {
            // `dispatch_action` 按「上一帧渲染出的分发树」找焦点节点，而刚从 Headers 或 Markdown
            // 切回编辑器时它这一帧才出现。gpui 的帧处理把 `pending_next_frame_callbacks` 跑在
            // `window.draw` 之前，所以嵌两层 `on_next_frame`，等编辑器真的画出来之后再聚焦并派发。
            window.on_next_frame(move |window, _| {
                window.on_next_frame(move |window, cx| {
                    editor.update(cx, |e, cx| e.focus(window, cx));
                    window.dispatch_action(Box::new(Search), cx);
                });
            });
        } else {
            window.dispatch_action(Box::new(Search), cx);
        }
        cx.notify();
    }

    /// "保存到文件"：弹系统保存对话框（从上次保存的目录打开），选中后在 tokio 上原子写入 / 拷贝，
    /// 完成后在工具栏显示结果并记住目录。
    ///
    /// The suggested name comes from `Content-Disposition`, the URL, or
    /// `response-<local time>.<ext>`; if the user drops the extension in the dialog, the
    /// bridge appends it back.
    pub fn save_body(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let ResponseState::Done { body, view, .. } = &self.response else {
            return;
        };
        let body = body.clone();
        let stamp = jiff::ZonedDateTime::now()
            .strftime("%Y%m%d-%H%M%S")
            .to_string();
        let suggested = save_name::suggested_name(&view.meta, body.head(SNIFF_LEN), &stamp);
        let generation = self.generation;
        let dir = save_dialog_dir(cx);
        let rx = cx.prompt_for_new_path(&dir, Some(suggested.as_str()));
        cx.spawn_in(window, async move |this, cx| {
            // 对话框取消 / 出错都静默返回
            let Ok(Ok(Some(chosen))) = rx.await else {
                return;
            };
            let result = match cx.update(|_, cx| bridge::save_body(cx, body, chosen, suggested)) {
                Ok(task) => task.await,
                Err(e) => Err(e),
            };
            let _ = this.update(cx, |this, cx| {
                if let Ok(dest) = &result {
                    cx.set_global(LastSaveDir(dest.parent().map(Path::to_path_buf)));
                }
                // 已重发：不再展示旧响应的保存结果
                if this.generation != generation {
                    return;
                }
                this.notice = Some(match result {
                    Ok(dest) => Notice::SavedTo(dest),
                    Err(e) => Notice::SaveFailed(e.to_string()),
                });
                cx.notify();
            });
        })
        .detach();
    }

    /// "用系统程序打开"：只有落盘响应才有文件可开。
    pub fn open_body_with_system(&self, cx: &mut Context<Self>) {
        if let ResponseState::Done { body, .. } = &self.response
            && let Some(path) = body.path()
        {
            cx.open_with_system(path);
        }
    }

    /// 把全局换行偏好补到本 Tab 的编辑器上；由 `render` 每帧调用，值没变时是空操作。
    ///
    /// 走「render 时比对」而不是「改设置时广播」：`set_soft_wrap` 需要 `Window`，
    /// 而 `settings::update` 只拿得到 `App`。在自己的 `render` 里 update 子实体不会
    /// 触发 gpui 的重入 panic——被借的是 `EditorState`，不是 `RequestTab` 自己。
    fn sync_body_wrap(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let wanted = wrap_prefs(cx);
        if wanted == self.applied_wrap {
            return;
        }
        if wanted.0 != self.applied_wrap.0 {
            for editor in [
                &self.body_editor,
                &self.gql_query,
                &self.gql_variables,
                &self.pre_script_editor,
                &self.post_script_editor,
            ]
            .into_iter()
            .flatten()
            {
                editor.update(cx, |e, cx| e.set_soft_wrap(wanted.0, window, cx));
            }
        }
        if wanted.1 != self.applied_wrap.1
            && let Some(editor) = &self.response_editor
        {
            editor.update(cx, |e, cx| e.set_soft_wrap(wanted.1, window, cx));
        }
        self.applied_wrap = wanted;
    }

    /// 测试用：已套用到编辑器上的换行开关 `(请求体, 响应体)`。
    #[cfg(test)]
    pub fn applied_wrap(&self) -> (bool, bool) {
        self.applied_wrap
    }

    /// 请求体「自动换行」开关。偏好是全局的，落 `settings.json`。
    pub fn toggle_request_wrap(&mut self, cx: &mut Context<Self>) {
        settings::update(cx, |s| s.wrap_request_body = !s.wrap_request_body);
        cx.notify();
    }

    /// 响应体「自动换行」开关。只对 A 档（只读 Editor）有意义，B/C 档按行虚拟化，
    /// 调用点负责在那两档下禁用按钮。
    /// 顶栏"复制"按钮当前会复制什么（渲染时只判断有无，不真拼文本——响应体可能有几十 MB）。
    pub fn copy_target(&self) -> Option<CopyTarget> {
        let ResponseState::Done { view, .. } = &self.response else {
            return None;
        };
        match self.response_section {
            ResponseSection::Body => {
                if let Some(d) = self.current_doc(view) {
                    Some(if d.tier == ViewTier::Preview {
                        CopyTarget::BodyPreview
                    } else {
                        CopyTarget::Body
                    })
                } else if view
                    .sse
                    .as_ref()
                    .is_some_and(|sse| self.effective_sse_mode(sse) == SseBodyMode::Advanced)
                    || (view.llm_json.is_some() && self.llm_json_mode == LlmJsonMode::Advanced)
                {
                    Some(CopyTarget::Body)
                } else {
                    None
                }
            }
            ResponseSection::Headers => Some(CopyTarget::Headers),
            ResponseSection::Advanced | ResponseSection::Ops => None,
        }
    }

    /// 顶栏"复制"按钮要复制的文本：Body 页是当前显示的文档（Pretty / Raw、SSE 的文本 / 原始视图；
    /// 落盘响应只有内存里的预览部分），Headers 页是全部响应头（每行 `Name: value`），证书页没有。
    pub fn copy_target_text(&self) -> Option<String> {
        let ResponseState::Done { body, view, .. } = &self.response else {
            return None;
        };
        match self.copy_target()? {
            CopyTarget::Body | CopyTarget::BodyPreview => {
                if let Some(sse) = &view.sse
                    && self.effective_sse_mode(sse) == SseBodyMode::Advanced
                {
                    let proj = sse.report.project(self.llm_parse_think_tags_cached);
                    return Some(if !proj.answer.is_empty() {
                        proj.answer.to_string()
                    } else {
                        sse.report.summary_json(self.llm_parse_think_tags_cached)
                    });
                }
                if let Some(llm_json) = &view.llm_json
                    && self.llm_json_mode == LlmJsonMode::Advanced
                {
                    let proj = llm_json.report.project(self.llm_parse_think_tags_cached);
                    return Some(if !proj.answer.is_empty() {
                        proj.answer.to_string()
                    } else {
                        llm_json
                            .report
                            .summary_json(self.llm_parse_think_tags_cached)
                    });
                }
                if !self.pretty
                    && view.sse.is_none()
                    && view.raw.is_none()
                    && (view.llm_json.is_none() || self.llm_json_mode == LlmJsonMode::Source)
                {
                    body.memory()
                        .map(|b| String::from_utf8_lossy(b).into_owned())
                } else {
                    self.current_doc(view).map(|d| d.doc.text().to_string())
                }
            }
            CopyTarget::Headers => Some(
                view.header_rows
                    .iter()
                    .map(|(name, value)| format!("{name}: {value}"))
                    .collect::<Vec<_>>()
                    .join("\n"),
            ),
        }
    }

    /// ⌘A 落在 B/C 档行视图上：整份响应体进入选中态，⌘C 复制全文。
    pub fn select_all_response_lines(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.lines_selection.select_all(window, cx);
    }

    /// 让选择参与者知道 B/C 档当前显示的是哪份文档（A 档走只读编辑器，不归它管）；
    /// 文档换了就清掉旧选区。响应到达、Pretty/Raw 与 SSE 视图切换、清空响应后都要调一次。
    fn sync_lines_selection(&self, window: &mut Window, cx: &mut Context<Self>) {
        let doc = match &self.response {
            ResponseState::Done { view, .. } => self
                .current_doc(view)
                .filter(|d| d.tier != ViewTier::Editor)
                .map(|d| d.doc.clone()),
            _ => None,
        };
        self.lines_selection.set_doc(doc, window, cx);
    }

    pub fn toggle_response_wrap(&mut self, cx: &mut Context<Self>) {
        settings::update(cx, |s| s.wrap_response_body = !s.wrap_response_body);
        if let Some(mcp) = &self.mcp {
            mcp.update(cx, |_, cx| cx.notify());
        }
        cx.notify();
    }

    /// ⌘⇧C / Ctrl+Shift+C: copies whatever the active protocol's result view currently displays.
    pub fn copy_active_response(&self, cx: &mut Context<Self>) {
        let text = if self.is_mcp() {
            self.mcp
                .as_ref()
                .and_then(|m| m.read(cx).current_displayed_text())
        } else if self.is_websocket(cx) {
            self.ws_current_displayed_text()
        } else {
            self.copy_target_text()
        };
        if let Some(text) = text {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
    }

    /// ⌥⇧F / Alt+Shift+F: toggles Pretty/Raw or Markdown/Raw in the active protocol's result view.
    pub fn toggle_active_pretty(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_mcp() {
            if let Some(mcp) = &self.mcp {
                mcp.update(cx, |m, cx| m.toggle_view_mode(cx));
            }
            return;
        }
        if self.is_websocket(cx) {
            if let Some(ix) = self.ws.selected
                && let Some(msg) = self.ws.messages.get(ix)
                && msg.kind == ws::WsKind::Text
            {
                self.ws_detail_mode = match self.ws_detail_mode {
                    ViewMode::Formatted => ViewMode::Raw,
                    ViewMode::Raw => ViewMode::Formatted,
                };
                cx.notify();
            }
            return;
        }
        match &self.response {
            ResponseState::InFlight { live: Some(_), .. } => {
                self.set_sse_markdown(!self.sse_markdown, cx);
            }
            ResponseState::Done { view, .. } => {
                if let Some(sse) = &view.sse {
                    if self.effective_sse_mode(sse) == SseBodyMode::Text {
                        self.set_done_sse_markdown(!self.sse_markdown, window, cx);
                    }
                } else if view.llm_json.is_some() && self.llm_json_mode == LlmJsonMode::Concise {
                    self.set_done_sse_markdown(!self.sse_markdown, window, cx);
                } else if view.has_pretty()
                    || is_markdown_content_type(view.meta.content_type.as_deref())
                {
                    self.set_pretty(!self.pretty, window, cx);
                }
            }
            _ => {}
        }
    }

    /// Whether `view` should currently render as a rich Markdown preview (avoiding eager
    /// `EditorState` allocation until the user switches to Raw or triggers Find).
    fn is_markdown_preview_for(&self, view: &ResponseView) -> bool {
        if let Some(sse) = &view.sse {
            self.effective_sse_mode(sse) == SseBodyMode::Text
                && self.sse_markdown
                && sse
                    .answer_doc(self.llm_parse_think_tags_cached)
                    .is_some_and(|d| {
                        d.tier == ViewTier::Editor && d.doc.text().len() <= MARKDOWN_RENDER_LIMIT
                    })
        } else if let Some(llm_json) = &view.llm_json {
            self.llm_json_mode == LlmJsonMode::Concise
                && self.sse_markdown
                && llm_json
                    .answer_doc(self.llm_parse_think_tags_cached)
                    .is_some_and(|d| {
                        d.tier == ViewTier::Editor && d.doc.text().len() <= MARKDOWN_RENDER_LIMIT
                    })
        } else {
            is_markdown_content_type(view.meta.content_type.as_deref())
                && self.pretty
                && view.doc(false).is_some_and(|d| {
                    d.tier == ViewTier::Editor && d.doc.text().len() <= MARKDOWN_RENDER_LIMIT
                })
        }
    }

    /// Whether the HTTP response pane is currently rendering a rich Markdown view.
    pub fn is_http_markdown_active(&self) -> bool {
        if self.response_section != ResponseSection::Body {
            return false;
        }
        let ResponseState::Done { view, .. } = &self.response else {
            return false;
        };
        self.is_markdown_preview_for(view)
    }

    fn ws_detail_key(&self) -> Option<WsDetailKey> {
        let ix = self.ws.selected?;
        let msg = self.ws.messages.get(ix)?;
        Some(WsDetailKey {
            ix,
            dropped: self.ws.omitted(),
            generation: self.ws.generation(),
            mode: self.ws_detail_mode,
            at_ms: msg.at_ms,
            data_len: msg.data.len(),
            kind: msg.kind,
        })
    }

    pub fn ws_selected_prepared(&self) -> Option<PreparedResult> {
        let key = self.ws_detail_key()?;
        if let Some((cached_key, cached)) = self.ws_detail_cache.borrow().as_ref()
            && *cached_key == key
        {
            return Some(cached.clone());
        }
        let msg = self.ws.messages.get(key.ix)?;
        let raw = crate::ui::ws_view::detail(msg);
        let prepared = prepare_result(&raw, self.ws_detail_mode, msg.kind == ws::WsKind::Binary);
        *self.ws_detail_cache.borrow_mut() = Some((key, prepared.clone()));
        Some(prepared)
    }

    pub fn ws_current_displayed_text(&self) -> Option<String> {
        self.ws_selected_prepared().map(|p| p.displayed.to_string())
    }

    pub fn sync_ws_detail(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.is_websocket(cx) {
            if self.ws_detail_synced.take().is_some() {
                let wrap = settings::current(cx).wrap_response_body;
                self.ws_detail_viewer.sync(None, wrap, window, cx);
            }
            return;
        }
        let key = self.ws_detail_key();
        let wrap = settings::current(cx).wrap_response_body;
        if self.ws_detail_synced == Some((key, wrap)) {
            return;
        }
        let prepared = self.ws_selected_prepared();
        if prepared.is_none() {
            self.ws_detail_cache.borrow_mut().take();
        }
        self.ws_detail_viewer
            .sync(prepared.as_ref(), wrap, window, cx);
        self.ws_detail_synced = Some((key, wrap));
    }

    pub fn ws_open_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(prepared) = self.ws_selected_prepared() else {
            return;
        };
        let switched_from_markdown = prepared.render_markdown;
        if switched_from_markdown {
            self.ws_detail_mode = ViewMode::Raw;
            self.sync_ws_detail(window, cx);
            cx.notify();
        }
        self.ws_detail_viewer.open_search(
            prepared.format == ResultFormat::Json,
            switched_from_markdown,
            window,
            cx,
        );
    }

    /// 当前响应上的前后置操作报告（Done 与 Failed 都可能有；Idle / InFlight / 取消没有）。
    pub fn ops_report(&self) -> Option<&OpsReport> {
        match &self.response {
            ResponseState::Done { ops, .. } | ResponseState::Failed { ops, .. } => ops.as_deref(),
            _ => None,
        }
    }

    /// 响应体当前这一档是否支持换行：只有 A 档的只读 Editor 支持（Markdown 视图原生折行，无需切换）。
    /// B/C 档走 `uniform_list`，它要求所有行等高，换行会直接打破这个前提。
    pub fn response_wrap_available(&self) -> bool {
        if self.is_http_markdown_active() {
            return false;
        }
        match &self.response {
            ResponseState::Done { view, .. } => self
                .current_doc(view)
                .is_some_and(|d| d.tier == ViewTier::Editor),
            _ => false,
        }
    }
}

impl EventEmitter<PanelEvent> for RequestTab {}

impl Focusable for RequestTab {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

/// A request tab is a dockable panel: the dock area owns where it sits (pane, order, zoom) while
/// the workspace owns its lifecycle. Activation hooks dehydrate background tabs and re-hydrate on
/// demand so inactive tabs do not keep C-heap tree-sitter state or duplicate response copies alive.
impl BasePanel for RequestTab {
    fn panel_name(&self) -> &'static str {
        "RequestTab"
    }

    fn set_active(&mut self, active: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_active == active {
            return;
        }
        self.is_active = active;
        if active {
            self.rehydrate_response(window, cx);
            cx.notify();
        } else {
            self.dehydrate_response(window, cx);
        }
    }

    fn on_removed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.is_active = false;
        self.pretty_task = None;
        self.json_table_task = None;
        self.response_editor = None;
        self.body_editor = None;
        self.body_editor_sub = None;
        self.lines_selection.set_doc(None, window, cx);
        self.filter.dehydrate();
        if let ResponseState::Done { view, .. } = &mut self.response {
            view.clear_docs_for_removal();
        }
    }

    /// The dumped dock layout names each panel by tab id; the workspace reads it back into the
    /// persisted layout.
    fn dump(&self, _: &App) -> PanelState {
        crate::state::dock_sync::panel_state_for_tab(self.panel_name(), self.id)
    }
}

impl Panel for RequestTab {
    /// Only shown in drag previews: the panes draw their own GetCat tab strips.
    fn title(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let badge = self.badge(cx);
        div()
            .flex()
            .items_center()
            .gap_1()
            .child(
                div()
                    .text_xs()
                    .text_color(crate::ui::badge_color(badge, cx))
                    .child(badge.short()),
            )
            .child(div().truncate().child(RequestTab::title(self, cx)))
    }

    /// The pane frame and title row are drawn by the dock renderer, so no padding or title bar.
    fn inner_padding(&self, _: &App) -> bool {
        false
    }

    fn title_bar(&self, _: &App) -> bool {
        false
    }

    fn zoom_control(&self, _: &App) -> Option<PanelControl> {
        Some(PanelControl::Both)
    }
}

/// Below this pane width a left/right request/response split stacks top/bottom instead, so
/// panes squeezed by a side-by-side comparison stay readable.
const NARROW_PANE_WIDTH: f32 = 760.;

fn is_narrow_pane(width: f32) -> bool {
    width > 0. && width < NARROW_PANE_WIDTH
}

impl RequestTab {
    /// The request/response split actually drawn: the workspace preference, except that a
    /// left/right split falls back to top/bottom in a narrow pane.
    pub fn effective_split(&self) -> SplitDirection {
        if self.split == SplitDirection::Horizontal && is_narrow_pane(self.pane_width.get()) {
            SplitDirection::Vertical
        } else {
            self.split
        }
    }

    /// True when the user prefers side-by-side layout but this pane is currently auto-stacked
    /// top/bottom because its width is below `NARROW_PANE_WIDTH`.
    pub fn is_auto_stacked(&self) -> bool {
        self.split == SplitDirection::Horizontal && is_narrow_pane(self.pane_width.get())
    }

    pub(crate) fn url_bar_density(&self) -> UrlBarDensity {
        url_bar_density_for(self.pane_width.get())
    }

    pub(crate) fn request_pane_width(&self) -> f32 {
        self.request_pane_width.get()
    }

    pub(crate) fn is_response_compact(&self) -> bool {
        is_response_compact(self.response_pane_size.get().1)
    }

    pub(crate) fn is_response_narrow(&self) -> bool {
        is_response_narrow(self.response_pane_size.get().0)
    }

    pub(crate) fn toggle_response_maximized(&mut self, cx: &mut Context<Self>) {
        self.response_maximized = !self.response_maximized;
        if self.response_maximized {
            self.header_presets_open = false;
        }
        cx.notify();
    }

    /// Moves URL-embedded query parameters to the front of the Params table while preserving wire
    /// order and `#fragment`. Returns `false` if migration could alter raw encoding or split
    /// `{{var}}` placeholders (the URL is left untouched).
    pub fn move_url_query_params_to_table(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let raw_url = self.url.read(cx).value().to_string();
        let table = self.params.read(cx).values(cx);
        let Some((next_url, next_params)) =
            getcat_core::url::move_url_query_to_table(&raw_url, &table, self.options.encode_url)
        else {
            return false;
        };
        self.url
            .update(cx, |input, cx| input.set_value(next_url, window, cx));
        self.params
            .update(cx, |params, cx| params.set_values(&next_params, window, cx));
        self.mark_dirty(cx);
        cx.notify();
        true
    }

    /// Zero-size probe measuring the response pane card's width and height so compact mode
    /// hides the 2-line timeline and empty filter bar when vertical space is tight.
    pub(crate) fn measure_response_pane_size(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let size_cell = self.response_pane_size.clone();
        let weak = cx.entity().downgrade();
        canvas(
            move |bounds, window, cx| {
                let next = (bounds.size.width.into(), bounds.size.height.into());
                let prev = size_cell.get();
                let changed = is_response_compact(prev.1) != is_response_compact(next.1)
                    || is_response_narrow(prev.0) != is_response_narrow(next.0);
                size_cell.set(next);
                if changed {
                    let weak = weak.clone();
                    window.defer(cx, move |_, cx| {
                        let _ = weak.update(cx, |_, cx| cx.notify());
                    });
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full()
    }

    #[cfg(test)]
    pub(crate) fn set_response_pane_size_for_test(&self, width: f32, height: f32) {
        self.response_pane_size.set((width, height));
    }

    #[cfg(test)]
    pub(crate) fn set_pane_width_for_test(&self, width: f32) {
        self.pane_width.set(width);
    }

    /// Zero-size probe measuring the request card width so section tabs fold into a "More"
    /// dropdown cleanly when the request pane is narrow.
    pub(crate) fn measure_request_pane_width(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let width = self.request_pane_width.clone();
        let weak = cx.entity().downgrade();
        canvas(
            move |bounds, window, cx| {
                let next: f32 = bounds.size.width.into();
                let prev_tier = crate::ui::request_pane::request_sections_tier(width.get());
                let next_tier = crate::ui::request_pane::request_sections_tier(next);
                width.set(next);
                if prev_tier != next_tier {
                    let weak = weak.clone();
                    window.defer(cx, move |_, cx| {
                        let _ = weak.update(cx, |_, cx| cx.notify());
                    });
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full()
    }

    /// Zero-size probe that records the pane width during prepaint. Crossing the narrow or
    /// URL-bar density thresholds schedules one re-render (writing a `Cell` never notifies by
    /// itself) and notifies the workspace when the auto-split state changes.
    fn measure_pane_width(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let width = self.pane_width.clone();
        let weak = cx.entity().downgrade();
        canvas(
            move |bounds, window, cx| {
                let next: f32 = bounds.size.width.into();
                let prev = width.get();
                let narrow_changed = is_narrow_pane(prev) != is_narrow_pane(next);
                let density_changed = url_bar_density_for(prev) != url_bar_density_for(next);
                width.set(next);
                if narrow_changed || density_changed {
                    let weak = weak.clone();
                    window.defer(cx, move |_, cx| {
                        if narrow_changed {
                            cx.default_global::<PaneLayoutPulse>().0 += 1;
                        }
                        let _ = weak.update(cx, |_, cx| cx.notify());
                    });
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full()
    }
}

impl Render for RequestTab {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // 换行是全局偏好，但只有这里同时拿得到 `Window` 与所有编辑器实体
        self.sync_body_wrap(window, cx);
        self.sync_ws_detail(window, cx);
        // 两个方向各用一个 id：ResizablePanelGroup 按 id 记住拖出来的尺寸，上下与左右互不串扰
        let split = self.effective_split();
        let group = match split {
            SplitDirection::Vertical => card_gap_resizable(
                SharedString::from(format!("request-response-v-{}", self.id)),
                Axis::Vertical,
            ),
            SplitDirection::Horizontal => card_gap_resizable(
                SharedString::from(format!("request-response-h-{}", self.id)),
                Axis::Horizontal,
            ),
        };
        // 请求 / 响应默认各占一半：两块面板都不给初始像素尺寸，而是把 flex-basis 压到 0，
        // 剩余空间由同为 flex-grow 1 的两者均分（basis 留 auto 时会按内容宽度分，不均）。
        // 首帧量到的尺寸会被 ResizableState 记下，之后拖动与等比缩放照旧。
        // 垂直分栏下限放宽到 96 px，小窗口拖动分隔条时能为响应正文让出更多高度。
        let horizontal = split == SplitDirection::Horizontal;
        let min_extent = if horizontal { px(140.) } else { px(96.) };
        let half = || {
            resizable_panel()
                .flex_basis(px(0.))
                .size_range(min_extent..px(4000.))
        };
        // 两张卡片之间的缝（12 px）由各自朝对方那侧的半缝拼成，分栏手柄正好落在缝的中线上
        let first_gap = |d: Div| if horizontal { d.pr_1p5() } else { d.pb_1p5() };
        let second_gap = |d: Div| if horizontal { d.pl_1p5() } else { d.pt_1p5() };
        let main_content: AnyElement =
            if self.is_websocket(cx) {
                let ws_session = self.render_ws_session(window, cx);
                div()
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .child(card(cx).child(ws_session))
                    .into_any_element()
            } else if self.is_mcp() {
                let mcp_console = self.render_mcp_console(window, cx);
                div()
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .child(card(cx).child(mcp_console))
                    .into_any_element()
            } else if self.is_grpc() {
                self.render_grpc_session(split, window, cx)
            } else if self.is_socketio() {
                let sio_session = self.render_socketio_session(window, cx);
                div()
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .child(card(cx).child(sio_session))
                    .into_any_element()
            } else if self.is_mqtt() {
                let mqtt_session = self.render_mqtt_session(window, cx);
                div()
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .child(card(cx).child(mqtt_session))
                    .into_any_element()
            } else if self.is_webrtc() {
                let rtc_session = self.render_webrtc_session(window, cx);
                div()
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .child(card(cx).child(rtc_session))
                    .into_any_element()
            } else if self.is_storage() {
                let storage_session = self.render_storage_session(window, cx);
                div()
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .child(card(cx).child(storage_session))
                    .into_any_element()
            } else if self.is_stun_turn() {
                let stun_group = match split {
                    SplitDirection::Vertical => card_gap_resizable(
                        SharedString::from(format!("stun-split-v-{}", self.id)),
                        Axis::Vertical,
                    ),
                    SplitDirection::Horizontal => card_gap_resizable(
                        SharedString::from(format!("stun-split-h-{}", self.id)),
                        Axis::Horizontal,
                    ),
                };
                let summary_panel = if horizontal {
                    resizable_panel()
                        .size(px(340.))
                        .size_range(px(240.)..px(680.))
                } else {
                    resizable_panel()
                        .size(px(220.))
                        .size_range(px(140.)..px(520.))
                };
                let detail_panel = resizable_panel()
                    .flex_basis(px(0.))
                    .size_range(px(220.)..px(4000.));
                div()
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .child(
                        stun_group
                            .child(summary_panel.child(first_gap(div().size_full()).child(
                                card(cx).child(self.render_stun_turn_summary_pane(window, cx)),
                            )))
                            .child(
                                detail_panel.child(
                                    second_gap(div().size_full()).child(
                                        card(cx).child(self.render_stun_turn_detail_pane(cx)),
                                    ),
                                ),
                            ),
                    )
                    .into_any_element()
            } else if self.is_diagnostics() {
                // Reuse the workspace split direction so the bottom-right layout toggle switches
                // Diagnostics between left/right and top/bottom just like HTTP tabs.
                let diag_group = match split {
                    SplitDirection::Vertical => card_gap_resizable(
                        SharedString::from(format!("diag-split-v-{}", self.id)),
                        Axis::Vertical,
                    ),
                    SplitDirection::Horizontal => card_gap_resizable(
                        SharedString::from(format!("diag-split-h-{}", self.id)),
                        Axis::Horizontal,
                    ),
                };
                let summary_panel = if horizontal {
                    resizable_panel()
                        .size(px(340.))
                        .size_range(px(240.)..px(680.))
                } else {
                    resizable_panel()
                        .size(px(210.))
                        .size_range(px(140.)..px(520.))
                };
                let detail_panel = resizable_panel()
                    .flex_basis(px(0.))
                    .size_range(px(220.)..px(4000.));
                div()
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .child(
                        diag_group
                            .child(summary_panel.child(first_gap(div().size_full()).child(
                                card(cx).child(self.render_diag_summary_pane(horizontal, cx)),
                            )))
                            .child(
                                detail_panel.child(
                                    second_gap(div().size_full())
                                        .child(card(cx).child(self.render_diag_detail_pane(cx))),
                                ),
                            ),
                    )
                    .into_any_element()
            } else if self.response_maximized {
                let response_pane = self.render_response_pane(window, cx);
                div()
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .child(card(cx).relative().child(response_pane))
                    .into_any_element()
            } else {
                let request_pane = self.render_request_pane(window, cx);
                let response_pane = self.render_response_pane(window, cx);
                let header_presets_motion = crate::ui::drawer_presence(
                    gpui_kit::ElementId::from(("header-presets", cx.entity_id().as_u64())),
                    self.header_presets_open && self.request_section == RequestSection::Headers,
                    window,
                    cx,
                );
                let header_presets = header_presets_motion.should_render.then(|| {
                    self.render_header_presets_panel(horizontal, header_presets_motion, window, cx)
                });
                div()
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .child(
                        group
                            .child(half().child(
                                first_gap(div().size_full()).child(card(cx).child(request_pane)),
                            ))
                            .child(
                                half().child(
                                    second_gap(div().size_full()).child(
                                        card(cx)
                                            .relative()
                                            .child(response_pane)
                                            // 常用 Headers 浮层弹在相邻面板（左右分栏时在请求区右侧、
                                            // 上下分栏时在请求区下方），完全不遮挡左侧/上方现有的 Headers 表。
                                            .when_some(header_presets, |c, panel| c.child(panel)),
                                    ),
                                ),
                            ),
                    )
                    .into_any_element()
            };
        v_flex()
            .size_full()
            .relative()
            .gap_3()
            // Measures this pane's width (no notify while painting) so a narrow pane can stack
            // the request above the response; see `effective_split`.
            .child(self.measure_pane_width(cx))
            // 左右紧贴两侧的图标栏（它们自带留白），下面留出与卡片间同宽的缝
            .pb_3()
            .child(self.render_url_bar(cx))
            .child(main_content)
    }
}

/// Extracts the display segment of a URL for tab titles (path if present, otherwise host),
/// returning `None` for empty URLs or bare schemes like `"https://"`.
pub(crate) fn url_title_segment(url: &str) -> Option<&str> {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return None;
    }
    // Strip query before scheme so `localhost:8080/cb?to=https://x` does not split on query `://`.
    let without_query = trimmed.split('?').next().unwrap_or(trimmed);
    let without_scheme = without_query
        .split_once("://")
        .map(|(_, rest)| rest)
        .unwrap_or(without_query);
    if without_scheme.is_empty() {
        return None;
    }
    match without_scheme.find('/') {
        Some(ix) if ix + 1 < without_scheme.len() => Some(&without_scheme[ix..]),
        Some(ix) => Some(&without_scheme[..ix]),
        None => Some(without_scheme),
    }
}

/// Tab 标题：有路径取路径，否则取主机名；空 URL 显示「新请求」。
pub fn tab_title(url: &str) -> SharedString {
    url_title_segment(url)
        .map(|segment| SharedString::from(segment.to_string()))
        .unwrap_or_else(|| tr!("tab.untitled"))
}

/// 「继承」模式的说明：生效的鉴权来自哪个文件夹、是哪种；没有可继承的就说明会以无鉴权发送。
pub(crate) fn inherited_auth_note(folder: Option<Ulid>, cx: &App) -> SharedString {
    let tree = collections::collections(cx);
    let chain = tree.config_chain(folder);
    match getcat_core::folders::effective::inherited_auth(&chain) {
        Some((id, auth)) => tr!(
            "request.auth_inherited_from",
            folder = tree.path_label(id),
            kind = crate::ui::request_pane::auth_kind_label(auth)
        ),
        None => tr!("request.auth_inherit_none"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn body_hint_threshold() {
        assert!(body_hint_for(0).is_none());
        assert!(body_hint_for(BODY_HINT_BYTES).is_none());
        assert!(
            body_hint_for(BODY_HINT_BYTES + 1)
                .unwrap()
                .text()
                .contains("10 MB")
        );
    }

    #[test]
    fn body_mode_round_trips_through_index() {
        for (ix, mode) in BodyMode::ALL.iter().enumerate() {
            assert_eq!(mode.index(), ix);
            assert_eq!(BodyMode::from_index(ix), *mode);
        }
        assert_eq!(BodyMode::from_index(99), BodyMode::None);
    }

    #[test]
    fn body_modes_follow_postman_order() {
        assert_eq!(
            BodyMode::ALL,
            [
                BodyMode::None,
                BodyMode::FormData,
                BodyMode::FormUrlEncoded,
                BodyMode::Raw,
                BodyMode::Binary,
                BodyMode::GraphQl
            ]
        );
    }

    #[test]
    fn title_from_url() {
        // 测试进程的 locale 是 en（见 i18n::locale_test_lock）
        let _locale = crate::i18n::locale_test_lock();
        assert_eq!(tab_title("").as_ref(), "New request");
        assert_eq!(
            tab_title("https://api.example.com/users/42?x=1").as_ref(),
            "/users/42"
        );
        assert_eq!(
            tab_title("https://api.example.com").as_ref(),
            "api.example.com"
        );
        assert_eq!(tab_title("api.example.com/").as_ref(), "api.example.com");
        assert_eq!(tab_title("not a url").as_ref(), "not a url");
        assert_eq!(tab_title("https://").as_ref(), "New request");
        assert_eq!(tab_title("http://").as_ref(), "New request");
        // query 里的 "://" 不是 scheme
        assert_eq!(tab_title("localhost:8080/cb?to=https://x").as_ref(), "/cb");
        assert_eq!(tab_title("x.com?a=1").as_ref(), "x.com");
    }

    #[test]
    fn url_title_segment_handles_long_vertex_and_empty_urls() {
        let _locale = crate::i18n::locale_test_lock();
        let long_url = "{{API_ENDPOINT}}/v1/projects/{{GOOGLE_CLOUD_PROJECT}}/locations/{{GOOGLE_CLOUD_LOCATION}}/publishers/google/models/{{MODEL_ID}}:generateContent";
        assert_eq!(
            url_title_segment(long_url),
            Some(
                "/v1/projects/{{GOOGLE_CLOUD_PROJECT}}/locations/{{GOOGLE_CLOUD_LOCATION}}/publishers/google/models/{{MODEL_ID}}:generateContent"
            )
        );
        assert_eq!(
            tab_title(long_url).as_ref(),
            "/v1/projects/{{GOOGLE_CLOUD_PROJECT}}/locations/{{GOOGLE_CLOUD_LOCATION}}/publishers/google/models/{{MODEL_ID}}:generateContent"
        );
        assert_eq!(url_title_segment(""), None);
        assert_eq!(url_title_segment("   "), None);
        assert_eq!(url_title_segment("https://"), None);
    }

    #[gpui_kit::test]
    fn docs_section_description_round_trip_and_preview(cx: &mut gpui_kit::TestAppContext) {
        let _locale = crate::i18n::locale_test_lock();
        cx.update(|cx| {
            crate::i18n::init();
            gpui_kit::init(cx);
            crate::theme::install(cx);
            crate::bridge::init(cx);
            crate::state::settings::install(cx, None);
            crate::state::collections::install(
                cx,
                Some(getcat_core::folders::Collections::default()),
                false,
            );
            crate::state::variables::install(
                cx,
                Some(getcat_core::model::VariableSets::default()),
                false,
            );
        });
        let (tab, visual_cx) =
            cx.add_window_view(|window, cx| RequestTab::new(Ulid::generate(), window, cx));

        visual_cx.update(|window, cx| {
            tab.update(cx, |t, cx| {
                t.request_section = RequestSection::Docs;
                let _ = t.ensure_docs_editor(window, cx);
                t.set_description("# Users Endpoint\n\nReturns active users.", window, cx);
                assert_eq!(
                    t.draft(cx).description,
                    "# Users Endpoint\n\nReturns active users."
                );
                assert!(t.dirty);
            });
        });

        // Render both Edit and Preview modes in Light & Dark themes.
        for preview in [false, true] {
            visual_cx.update(|_, cx| {
                tab.update(cx, |t, cx| t.set_docs_preview(preview, cx));
            });
            for mode in [
                gpui_kit::component::ThemeMode::Light,
                gpui_kit::component::ThemeMode::Dark,
            ] {
                visual_cx.update(|_, cx| gpui_kit::component::Theme::change(mode, None, cx));
                visual_cx.draw(
                    point(px(0.), px(0.)),
                    gpui_kit::size(px(900.), px(600.)),
                    |_, _| tab.clone().into_any_element(),
                );
            }
        }

        // Loading a new draft replaces the Docs editor and draft description.
        let loaded = RequestDraft {
            description: "## Updated Docs".into(),
            ..RequestDraft::default()
        };
        visual_cx.update(|window, cx| {
            tab.update(cx, |t, cx| {
                t.load_draft(&loaded, window, cx);
                assert_eq!(t.draft(cx).description, "## Updated Docs");
                assert_eq!(
                    t.docs_editor.as_ref().unwrap().read(cx).text().to_string(),
                    "## Updated Docs"
                );
            });
        });
    }

    #[gpui_kit::test]
    fn save_response_as_example_persists_to_saved_request_and_compares(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        let _locale = crate::i18n::locale_test_lock();
        cx.executor().allow_parking();
        let dir = tempfile::tempdir().unwrap();
        let store_handle = getcat_core::store::Store::open(dir.path().to_path_buf()).unwrap();
        let saved_req = getcat_core::model::SavedRequest::new(
            "Get Health",
            RequestDraft {
                method: Method::Get,
                url: "https://api.example.com/health".into(),
                ..RequestDraft::default()
            },
        );
        let saved_id = saved_req.id;
        store_handle.write_request(saved_req.clone());
        let mut loaded = getcat_core::store::Loaded::default();
        loaded.requests.push(saved_req);

        cx.update(|cx| {
            crate::i18n::init();
            gpui_kit::init(cx);
            crate::theme::install(cx);
            crate::bridge::init(cx);
            crate::state::store::install(cx, Ok(store_handle));
            crate::state::settings::install(cx, None);
            crate::state::collections::install(cx, loaded.collections.clone(), false);
            crate::state::variables::install(cx, loaded.variables.clone(), false);
        });

        let (ws, visual_cx) = cx.add_window_view(|window, cx| {
            crate::state::workspace::Workspace::restore(loaded, window, cx)
        });

        visual_cx.update(|window, cx| {
            ws.update(cx, |ws, cx| ws.open_saved(saved_id, window, cx));
        });

        // Attach a completed HTTP response to the active tab and save it as an example.
        let body_bytes = br#"{"status":"ok","version":1}"#.to_vec();
        let meta = getcat_core::model::ResponseMeta {
            status: 200,
            status_text: "OK".into(),
            headers: vec![("content-type".into(), "application/json".into())],
            body_len: body_bytes.len() as u64,
            content_type: Some("application/json".into()),
            ..getcat_core::model::ResponseMeta::default()
        };
        let body_store = BodyStore::Memory(body_bytes.into());
        let view = crate::state::response::ResponseView::prepare(meta, &body_store);
        let example_id = visual_cx.update(|_, cx| {
            let tab = ws.read(cx).active_tab();
            tab.update(cx, |t, cx| {
                t.response = ResponseState::Done {
                    body: body_store,
                    view,
                    ops: None,
                };
                t.save_current_as_example(Some("200 Healthy".into()), cx)
                    .expect("saved example")
                    .id
            })
        });
        visual_cx.run_until_parked();

        // Verify Workspace saved list and open tab both have the persisted example.
        visual_cx.read(|app| {
            let req = ws
                .read(app)
                .saved()
                .iter()
                .find(|r| r.id == saved_id)
                .expect("saved request present");
            assert_eq!(req.examples.len(), 1);
            assert_eq!(req.examples[0].id, example_id);
            assert_eq!(req.examples[0].name, "200 Healthy");
            assert_eq!(req.examples[0].status, 200);
            assert_eq!(req.examples[0].body, r#"{"status":"ok","version":1}"#);
        });

        // Trigger example-vs-current diff via CompareSheet.
        let example =
            visual_cx.read(|app| ws.read(app).active_tab().read(app).saved_examples[0].clone());
        visual_cx.update(|_, cx| {
            let tab = ws.read(cx).active_tab();
            tab.update(cx, |t, cx| t.compare_example_with_current(example, cx));
        });
        visual_cx.run_until_parked();
        visual_cx.read(|app| {
            let sheet = ws
                .read(app)
                .compare_sheet
                .as_ref()
                .expect("compare sheet opened");
            assert!(sheet.read(app).has_content());
        });

        // Delete the example and verify removal from both tab and Workspace.
        visual_cx.update(|_, cx| {
            let tab = ws.read(cx).active_tab();
            assert!(tab.update(cx, |t, cx| t.delete_saved_example(example_id, cx)));
        });
        visual_cx.run_until_parked();
        visual_cx.read(|app| {
            let req = ws
                .read(app)
                .saved()
                .iter()
                .find(|r| r.id == saved_id)
                .expect("saved request present");
            assert!(req.examples.is_empty());
            assert!(
                ws.read(app)
                    .active_tab()
                    .read(app)
                    .saved_examples
                    .is_empty()
            );
        });
    }
}
