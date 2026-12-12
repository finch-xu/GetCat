//! MCP debugging session of a request tab: connect to an MCP server, list its tools /
//! resources / prompts, build a form from a schema and call it.
//!
//! 连接与结果只在会话内有效，不落盘。网络在 tokio 上跑，客户端放在 `Arc<Mutex<…>>` 里
//! 供后续调用复用（会话版的会话 id 存在客户端里）。

use std::cell::RefCell;
use std::sync::Arc;
use std::time::Instant;

use getcat_core::mcp::schema::{self, FieldKind, FormFieldSpec};
use getcat_core::mcp::{
    self, JsonValue, McpClient, McpError, McpOutcome, McpPrompt, McpResource, McpTarget, McpTool,
    McpVersion,
};
use gpui_kit::component::input::InputState;
use gpui_kit::{
    App, AppContext, Context, Entity, EventEmitter, SharedString, Subscription, Task, Window,
};
use gpui_tokio::Tokio;
use tokio::sync::Mutex;

use crate::bridge::HttpClient;
use crate::i18n::{Locale, tr};
use crate::state::request_tab::{RequestTab, bump_activity_pulse};
use crate::state::settings;
use crate::ui::result_viewer::{
    PreparedResult, ResultFormat, ResultViewerState, ViewMode, looks_like_markdown, prepare_result,
    try_pretty_json,
};

/// 结果 JSON 展示的字节上限（更大的截断）
pub(crate) const RESULT_JSON_LIMIT: usize = 64 * 1024;

#[derive(Debug, Clone, PartialEq)]
pub enum McpPhase {
    Idle,
    Connecting,
    Connected { server: Option<String> },
    Failed(SharedString),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum McpTab {
    Tools,
    Resources,
    Prompts,
}

impl McpTab {
    pub const ALL: [McpTab; 3] = [McpTab::Tools, McpTab::Resources, McpTab::Prompts];
}

#[derive(Debug, Clone, PartialEq)]
pub enum ListSlot<T> {
    Empty,
    Ready(Vec<T>),
    Failed(SharedString),
}

impl<T> ListSlot<T> {
    pub fn items(&self) -> &[T] {
        match self {
            ListSlot::Ready(items) => items,
            _ => &[],
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum CallState {
    Idle,
    Running,
    Done {
        outcome: McpOutcome,
    },
    Failed {
        message: SharedString,
        request: Option<JsonValue>,
        response: Option<JsonValue>,
    },
}

/// Which JSON-RPC envelope the `JSON-RPC` tab displays.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum McpWireSide {
    #[default]
    Response,
    Request,
}

impl McpWireSide {
    pub const ALL: [McpWireSide; 2] = [McpWireSide::Response, McpWireSide::Request];
}

/// Which view of the last call result the console shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum McpResultView {
    #[default]
    Result,
    Raw,
    Notifications,
}

impl McpResultView {
    pub const ALL: [McpResultView; 3] = [
        McpResultView::Result,
        McpResultView::Raw,
        McpResultView::Notifications,
    ];
}

pub struct FormRow {
    pub spec: FormFieldSpec,
    pub input: Entity<InputState>,
}

/// One MCP debugging session: connection, capability lists, the selected item's form and the
/// last call. Lives on an MCP request tab; nothing here is saved to disk.
pub struct McpSession {
    pub phase: McpPhase,
    pub tab: McpTab,
    pub tools: ListSlot<McpTool>,
    pub resources: ListSlot<McpResource>,
    pub prompts: ListSlot<McpPrompt>,
    pub selected: Option<usize>,
    pub form: Vec<FormRow>,
    pub form_error: Option<SharedString>,
    pub call: CallState,
    pub result_view: McpResultView,
    pub wire_side: McpWireSide,
    pub view_mode: ViewMode,
    pub viewer: ResultViewerState,
    /// Cached prepared result for the current `(call, result_view, wire_side, view_mode)`.
    prepared_cache: RefCell<Option<Option<PreparedResult>>>,
    /// Search box over the capability list.
    pub list_filter: Entity<InputState>,
    /// When the current connection attempt began; `Some` while connecting or connected.
    pub connected_at: Option<Instant>,
    client: Option<Arc<Mutex<McpClient>>>,
    /// 每次连接自增；旧连接的结果回来时丢弃
    generation: u64,
    connect_task: Option<Task<()>>,
    call_task: Option<Task<()>>,
    _subs: Vec<Subscription>,
}

/// Asks the owner (the request tab) to connect: only it can build the target from the
/// request's URL, headers, auth and variables.
pub struct McpConnectRequested;

impl EventEmitter<McpConnectRequested> for McpSession {}

pub fn mcp_error_text(e: &McpError) -> SharedString {
    match e {
        McpError::Transport(m) => m.clone().into(),
        McpError::Http { status, body } => tr!(
            "mcp.error_http",
            status = status.to_string(),
            body = body.trim()
        ),
        McpError::Rpc { code, message } => {
            tr!("mcp.error_rpc", code = code.to_string(), message = message)
        }
        McpError::InvalidResponse(m) => tr!("mcp.error_invalid", detail = m),
        McpError::NotInitialized => tr!("mcp.error_not_initialized"),
        McpError::InvalidUrl(u) => tr!("mcp.error_invalid_url", url = u),
    }
}

impl McpSession {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let list_filter =
            cx.new(|cx| InputState::new(window, cx).placeholder(tr!("mcp.search_placeholder")));
        let subs = vec![
            cx.observe(&list_filter, |this, _, cx| {
                this.selected = None;
                cx.notify();
            }),
            cx.observe_global_in::<Locale>(window, |this, window, cx| {
                this.list_filter.update(cx, |s, cx| {
                    s.set_placeholder(tr!("mcp.search_placeholder"), window, cx)
                });
            }),
        ];
        let viewer = ResultViewerState::new(window, cx);
        Self {
            phase: McpPhase::Idle,
            tab: McpTab::Tools,
            tools: ListSlot::Empty,
            resources: ListSlot::Empty,
            prompts: ListSlot::Empty,
            selected: None,
            form: Vec::new(),
            form_error: None,
            call: CallState::Idle,
            result_view: McpResultView::Result,
            wire_side: McpWireSide::Response,
            view_mode: ViewMode::Formatted,
            viewer,
            prepared_cache: RefCell::new(None),
            list_filter,
            client: None,
            generation: 0,
            connect_task: None,
            call_task: None,
            connected_at: None,
            _subs: subs,
        }
    }

    fn invalidate_prepared(&self) {
        *self.prepared_cache.borrow_mut() = None;
    }

    pub fn set_result_view(&mut self, view: McpResultView, cx: &mut Context<Self>) {
        self.result_view = view;
        self.view_mode = match view {
            McpResultView::Raw | McpResultView::Notifications => ViewMode::Formatted,
            McpResultView::Result => match &self.call {
                CallState::Done { outcome } => default_result_view_mode(outcome),
                _ => ViewMode::Formatted,
            },
        };
        self.invalidate_prepared();
        cx.notify();
    }

    pub fn set_wire_side(&mut self, side: McpWireSide, cx: &mut Context<Self>) {
        if self.wire_side != side {
            self.wire_side = side;
            self.invalidate_prepared();
            cx.notify();
        }
    }

    pub fn set_view_mode(&mut self, mode: ViewMode, cx: &mut Context<Self>) {
        if self.view_mode != mode {
            self.view_mode = mode;
            self.invalidate_prepared();
            cx.notify();
        }
    }

    pub fn toggle_view_mode(&mut self, cx: &mut Context<Self>) {
        let Some(prepared) = self.prepared_result() else {
            return;
        };
        if prepared.format == ResultFormat::Plain {
            return;
        }
        self.view_mode = match self.view_mode {
            ViewMode::Formatted => ViewMode::Raw,
            ViewMode::Raw => ViewMode::Formatted,
        };
        self.invalidate_prepared();
        cx.notify();
    }

    pub fn prepared_result(&self) -> Option<PreparedResult> {
        if let Some(cached) = self.prepared_cache.borrow().as_ref() {
            return cached.clone();
        }
        let computed = self.compute_prepared_result();
        *self.prepared_cache.borrow_mut() = Some(computed.clone());
        computed
    }

    fn compute_prepared_result(&self) -> Option<PreparedResult> {
        match self.result_view {
            McpResultView::Result => match &self.call {
                CallState::Idle | CallState::Running => None,
                CallState::Failed { message, .. } => {
                    Some(prepare_result(message, ViewMode::Raw, true))
                }
                CallState::Done { outcome } => {
                    let texts = outcome.texts();
                    if texts.is_empty() {
                        Some(prepare_json_value(&outcome.result, self.view_mode))
                    } else if texts.len() == 1 {
                        let raw = cap_text(texts.into_iter().next().unwrap_or_default());
                        Some(prepare_result(&raw, self.view_mode, false))
                    } else {
                        let total = texts.len();
                        let joined = texts
                            .into_iter()
                            .enumerate()
                            .map(|(i, text)| {
                                let block = if self.view_mode == ViewMode::Formatted {
                                    try_pretty_json(&text).unwrap_or(text)
                                } else {
                                    text
                                };
                                format!("─── [{}/{}] ───\n\n{block}", i + 1, total)
                            })
                            .collect::<Vec<_>>()
                            .join("\n\n");
                        let raw = cap_text(joined);
                        Some(prepare_result(&raw, self.view_mode, false))
                    }
                }
            },
            McpResultView::Raw => {
                let value = match (&self.call, self.wire_side) {
                    (CallState::Done { outcome }, McpWireSide::Response) => Some(&outcome.response),
                    (CallState::Done { outcome }, McpWireSide::Request) => Some(&outcome.request),
                    (CallState::Failed { response, .. }, McpWireSide::Response) => {
                        response.as_ref()
                    }
                    (CallState::Failed { request, .. }, McpWireSide::Request) => request.as_ref(),
                    _ => None,
                }?;
                Some(prepare_json_value(value, self.view_mode))
            }
            McpResultView::Notifications => match &self.call {
                CallState::Done { outcome } if !outcome.notifications.is_empty() => {
                    Some(prepare_json_slice(&outcome.notifications, self.view_mode))
                }
                _ => None,
            },
        }
    }

    pub fn current_displayed_text(&self) -> Option<String> {
        self.prepared_result().map(|p| p.displayed.to_string())
    }

    pub fn sync_viewer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let prepared = self.prepared_result();
        let wrap = settings::current(cx).wrap_response_body;
        self.viewer.sync(prepared.as_ref(), wrap, window, cx);
    }

    pub fn open_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(prepared) = self.prepared_result() else {
            return;
        };
        let switched_from_markdown = prepared.render_markdown;
        if switched_from_markdown {
            self.view_mode = ViewMode::Raw;
            self.invalidate_prepared();
            self.sync_viewer(window, cx);
            cx.notify();
        }
        self.viewer.open_search(
            prepared.format == ResultFormat::Json,
            switched_from_markdown,
            window,
            cx,
        );
    }

    pub fn has_client(&self) -> bool {
        self.client.is_some()
    }

    /// Connecting, connected or running a call: shown in the sidebar's running list.
    pub fn is_active(&self) -> bool {
        matches!(
            self.phase,
            McpPhase::Connecting | McpPhase::Connected { .. }
        ) || matches!(self.call, CallState::Running)
    }

    pub fn is_connected(&self) -> bool {
        matches!(self.phase, McpPhase::Connected { .. })
    }

    /// Drops the client and any in-flight work; late results are ignored via `generation`.
    pub fn reset(&mut self, cx: &mut Context<Self>) {
        self.generation += 1;
        self.client = None;
        self.connect_task = None;
        self.call_task = None;
        self.phase = McpPhase::Idle;
        self.connected_at = None;
        self.reset_lists();
        bump_activity_pulse(cx);
        cx.notify();
    }

    /// Items of the current tab that match the search box (name, description or URI).
    pub fn visible_items(&self, cx: &App) -> Vec<usize> {
        let raw = self.list_filter.read(cx).value();
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return (0..self.current_len()).collect();
        }
        let needle = trimmed.to_lowercase();
        let matches = |a: &str, b: &str| {
            a.to_lowercase().contains(&needle) || b.to_lowercase().contains(&needle)
        };
        match self.tab {
            McpTab::Tools => self
                .tools
                .items()
                .iter()
                .enumerate()
                .filter(|(_, t)| matches(&t.name, &t.description))
                .map(|(ix, _)| ix)
                .collect(),
            McpTab::Resources => self
                .resources
                .items()
                .iter()
                .enumerate()
                .filter(|(_, r)| matches(&r.name, &r.uri))
                .map(|(ix, _)| ix)
                .collect(),
            McpTab::Prompts => self
                .prompts
                .items()
                .iter()
                .enumerate()
                .filter(|(_, p)| matches(&p.name, &p.description))
                .map(|(ix, _)| ix)
                .collect(),
        }
    }

    /// 建客户端并依次：握手（会话版）→ 列出三类。握手失败即连接失败；某一类列表失败只记在那一页。
    /// `target` comes from the request (URL, headers and auth already resolved).
    pub fn connect(&mut self, target: McpTarget, cx: &mut Context<Self>) {
        let client = match cx.try_global::<HttpClient>() {
            Some(set) => McpClient::from_set(&set.0, &target.url, target.headers, target.version),
            None => Err(McpError::Transport("HTTP client not initialized".into())),
        };
        self.generation += 1;
        let generation = self.generation;
        self.reset_lists();
        self.call_task = None;
        let client = match client {
            Ok(c) => Arc::new(Mutex::new(c)),
            Err(e) => {
                self.client = None;
                self.phase = McpPhase::Failed(mcp_error_text(&e));
                self.connected_at = None;
                bump_activity_pulse(cx);
                cx.notify();
                return;
            }
        };
        self.client = Some(client.clone());
        self.phase = McpPhase::Connecting;
        self.connected_at = Some(Instant::now());
        bump_activity_pulse(cx);
        let work = Tokio::spawn(cx, async move {
            let mut c = client.lock().await;
            let info = c.initialize().await?;
            let tools = c.list_tools().await;
            // 无状态版没有握手：第一个请求就是连通性探测。传输 / HTTP / 非 JSON 错误算连接失败，
            // JSON-RPC 错误（如服务器不提供 tools）只记在那一页
            let tools = match tools {
                Err(e) if !matches!(e, McpError::Rpc { .. }) => return Err(e),
                other => other,
            };
            let resources = c.list_resources().await;
            let prompts = c.list_prompts().await;
            Ok::<_, McpError>((info, tools, resources, prompts))
        });
        self.connect_task = Some(cx.spawn(async move |this, cx| {
            let result = work.await;
            let _ = this.update(cx, |this, cx| {
                if this.generation != generation {
                    return;
                }
                this.connect_task = None;
                match result {
                    Ok(Ok((info, tools, resources, prompts))) => {
                        let server = info.and_then(|i| {
                            let name = i["name"].as_str()?;
                            let version = i["version"].as_str().unwrap_or("");
                            Some(format!("{name} {version}").trim().to_string())
                        });
                        this.phase = McpPhase::Connected { server };
                        this.tools = slot(tools);
                        this.resources = slot(resources);
                        this.prompts = slot(prompts);
                    }
                    Ok(Err(e)) => {
                        this.client = None;
                        this.phase = McpPhase::Failed(mcp_error_text(&e));
                    }
                    Err(e) => {
                        this.client = None;
                        this.phase = McpPhase::Failed(e.to_string().into());
                    }
                }
                if !matches!(this.phase, McpPhase::Connected { .. }) {
                    this.connected_at = None;
                }
                bump_activity_pulse(cx);
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn reset_lists(&mut self) {
        self.tools = ListSlot::Empty;
        self.resources = ListSlot::Empty;
        self.prompts = ListSlot::Empty;
        self.selected = None;
        self.form.clear();
        self.form_error = None;
        self.call = CallState::Idle;
        self.invalidate_prepared();
    }

    pub fn select_tab(&mut self, tab: McpTab, cx: &mut Context<Self>) {
        if self.tab != tab {
            self.tab = tab;
            self.selected = None;
            self.form.clear();
            self.form_error = None;
            self.call = CallState::Idle;
            self.call_task = None;
            self.invalidate_prepared();
        }
        cx.notify();
    }

    fn current_len(&self) -> usize {
        match self.tab {
            McpTab::Tools => self.tools.items().len(),
            McpTab::Resources => self.resources.items().len(),
            McpTab::Prompts => self.prompts.items().len(),
        }
    }

    /// 选中当前页的第 `ix` 项：工具按 inputSchema、提示按参数表生成表单
    pub fn select(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if ix >= self.current_len() {
            return;
        }
        self.selected = Some(ix);
        self.form_error = None;
        self.call = CallState::Idle;
        self.call_task = None;
        self.invalidate_prepared();
        let specs: Vec<FormFieldSpec> = match self.tab {
            McpTab::Tools => schema::form_fields(&self.tools.items()[ix].input_schema),
            McpTab::Resources => Vec::new(),
            McpTab::Prompts => self.prompts.items()[ix]
                .arguments
                .iter()
                .map(|a| FormFieldSpec {
                    name: a.name.clone(),
                    kind: FieldKind::String,
                    required: a.required,
                    description: a.description.clone(),
                })
                .collect(),
        };
        self.form = specs
            .into_iter()
            .map(|spec| {
                let hint = placeholder(&spec.kind);
                let input = cx.new(|cx| InputState::new(window, cx).placeholder(hint));
                FormRow { spec, input }
            })
            .collect();
        cx.notify();
    }

    /// 调用选中的工具 / 读取资源 / 获取提示
    pub fn invoke(&mut self, cx: &mut Context<Self>) {
        let (Some(ix), Some(client)) = (self.selected, self.client.clone()) else {
            return;
        };
        if matches!(self.call, CallState::Running) {
            return;
        }
        let values: Vec<(String, String)> = self
            .form
            .iter()
            .map(|r| (r.spec.name.clone(), r.input.read(cx).value().to_string()))
            .collect();
        let specs: Vec<FormFieldSpec> = self.form.iter().map(|r| r.spec.clone()).collect();
        enum Op {
            Tool(String, getcat_core::mcp::JsonValue),
            Resource(String),
            Prompt(String, Vec<(String, String)>),
        }
        let op = match self.tab {
            McpTab::Tools => match schema::build_arguments(&specs, &values) {
                Ok(args) => Op::Tool(self.tools.items()[ix].name.clone(), args),
                Err(e) => {
                    self.form_error =
                        Some(tr!("mcp.form_error", field = e.field, message = e.message));
                    cx.notify();
                    return;
                }
            },
            McpTab::Resources => Op::Resource(self.resources.items()[ix].uri.clone()),
            McpTab::Prompts => {
                if let Some(missing) = specs
                    .iter()
                    .zip(&values)
                    .find(|(s, (_, v))| s.required && v.is_empty())
                {
                    self.form_error = Some(tr!(
                        "mcp.form_error",
                        field = missing.0.name.clone(),
                        message = "required"
                    ));
                    cx.notify();
                    return;
                }
                let args = values.into_iter().filter(|(_, v)| !v.is_empty()).collect();
                Op::Prompt(self.prompts.items()[ix].name.clone(), args)
            }
        };
        self.form_error = None;
        self.call = CallState::Running;
        self.invalidate_prepared();
        bump_activity_pulse(cx);
        let generation = self.generation;
        let work = Tokio::spawn(cx, async move {
            let mut c = client.lock().await;
            match op {
                Op::Tool(name, args) => c.call_tool_traced(&name, args).await,
                Op::Resource(uri) => c.read_resource_traced(&uri).await,
                Op::Prompt(name, args) => c.get_prompt_traced(&name, args).await,
            }
        });
        self.call_task = Some(cx.spawn(async move |this, cx| {
            let result = work.await;
            let _ = this.update(cx, |this, cx| {
                if this.generation != generation {
                    return;
                }
                this.call = match result {
                    Ok(Ok(outcome)) => {
                        if this.result_view == McpResultView::Result {
                            this.view_mode = default_result_view_mode(&outcome);
                        } else {
                            this.view_mode = ViewMode::Formatted;
                        }
                        CallState::Done { outcome }
                    }
                    Ok(Err(err)) => CallState::Failed {
                        message: mcp_error_text(&err.error),
                        request: err.request,
                        response: err.response,
                    },
                    Err(e) => CallState::Failed {
                        message: e.to_string().into(),
                        request: None,
                        response: None,
                    },
                };
                this.invalidate_prepared();
                bump_activity_pulse(cx);
                cx.notify();
            });
        }));
        cx.notify();
    }
}

fn slot<T>(r: Result<Vec<T>, McpError>) -> ListSlot<T> {
    match r {
        Ok(items) => ListSlot::Ready(items),
        Err(e) => ListSlot::Failed(mcp_error_text(&e)),
    }
}

fn placeholder(kind: &FieldKind) -> SharedString {
    match kind {
        FieldKind::String => tr!("mcp.kind_string"),
        FieldKind::Number => tr!("mcp.kind_number"),
        FieldKind::Integer => tr!("mcp.kind_integer"),
        FieldKind::Boolean => "true | false".into(),
        FieldKind::Enum(options) => options
            .iter()
            .map(schema::enum_label)
            .collect::<Vec<_>>()
            .join(" | ")
            .into(),
        FieldKind::Json => tr!("mcp.kind_json"),
    }
}

/// 结果 JSON 美化后截断到 [`RESULT_JSON_LIMIT`]（按字符边界）
fn result_text(result: &JsonValue) -> SharedString {
    cap_text(serde_json::to_string_pretty(result).unwrap_or_default()).into()
}

fn cap_text(mut text: String) -> String {
    if text.len() > RESULT_JSON_LIMIT {
        let mut cut = RESULT_JSON_LIMIT;
        while !text.is_char_boundary(cut) {
            cut -= 1;
        }
        text.truncate(cut);
        text.push_str("\n…");
    }
    text
}

fn prepare_json_value(value: &JsonValue, mode: ViewMode) -> PreparedResult {
    let displayed = match mode {
        ViewMode::Formatted => result_text(value),
        ViewMode::Raw => cap_text(serde_json::to_string(value).unwrap_or_default()).into(),
    };
    PreparedResult {
        format: ResultFormat::Json,
        displayed,
        render_markdown: false,
    }
}

fn prepare_json_slice(values: &[JsonValue], mode: ViewMode) -> PreparedResult {
    let displayed = match mode {
        ViewMode::Formatted => {
            cap_text(serde_json::to_string_pretty(values).unwrap_or_default()).into()
        }
        ViewMode::Raw => cap_text(serde_json::to_string(values).unwrap_or_default()).into(),
    };
    PreparedResult {
        format: ResultFormat::Json,
        displayed,
        render_markdown: false,
    }
}

fn default_result_view_mode(outcome: &McpOutcome) -> ViewMode {
    let texts = outcome.texts();
    if texts.is_empty() {
        return ViewMode::Formatted;
    }
    if texts
        .iter()
        .any(|t| try_pretty_json(t).is_some() || looks_like_markdown(t))
    {
        ViewMode::Formatted
    } else {
        ViewMode::Raw
    }
}

impl RequestTab {
    /// Connects with the merged request (folder inheritance, variables, auth). Pre/post ops do
    /// not run, and nothing goes to history.
    pub fn mcp_connect(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (draft, _) = self.resolve_effective_draft(self.draft(cx), cx);
        let mcp = self.ensure_mcp(window, cx);
        match mcp::target_from_draft(&draft) {
            Ok(target) => {
                self.prepare_error = None;
                mcp.update(cx, |s, cx| s.connect(target, cx));
            }
            Err(e) => {
                mcp.update(cx, |s, cx| s.reset(cx));
                self.prepare_error = Some(e);
            }
        }
        cx.notify();
    }

    /// ⌘⏎ / Enter / the URL bar button: connect when not connected, otherwise call the
    /// selected tool / resource / prompt.
    pub(crate) fn mcp_primary(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (connected, connecting, selected) = match &self.mcp {
            Some(mcp) => {
                let s = mcp.read(cx);
                (
                    s.is_connected(),
                    matches!(s.phase, McpPhase::Connecting),
                    s.selected.is_some(),
                )
            }
            None => (false, false, false),
        };
        if connecting {
            return;
        }
        if !connected {
            self.mcp_connect(window, cx);
        } else if selected && let Some(mcp) = &self.mcp {
            mcp.update(cx, |s, cx| s.invoke(cx));
        }
    }

    /// Ends the MCP session (URL, version or kind changed).
    pub(crate) fn mcp_reset(&mut self, cx: &mut Context<Self>) {
        if let Some(mcp) = &self.mcp {
            mcp.update(cx, |s, cx| s.reset(cx));
        }
    }

    pub fn set_mcp_version(&mut self, version: McpVersion, cx: &mut Context<Self>) {
        if self.mcp_settings.version == version {
            return;
        }
        self.mcp_settings.version = version;
        self.mcp_reset(cx);
        self.mark_dirty(cx);
    }
}

#[cfg(test)]
mod tests {
    use super::{RESULT_JSON_LIMIT, result_text};
    use getcat_core::mcp::JsonValue;

    #[test]
    fn result_text_is_pretty_and_capped() {
        let small: JsonValue = serde_json::json!({"a": 1});
        assert_eq!(result_text(&small).as_ref(), "{\n  \"a\": 1\n}");
        // 超大结果截断到上限（按字符边界），末尾标省略号
        let big: JsonValue = serde_json::json!({"text": "文".repeat(RESULT_JSON_LIMIT)});
        let text = result_text(&big);
        assert!(text.len() <= RESULT_JSON_LIMIT + "\n…".len());
        assert!(text.ends_with('…'));
    }

    #[gpui_kit::test]
    fn session_owns_observers_and_releases_them_on_drop(cx: &mut gpui_kit::TestAppContext) {
        use getcat_core::model::LanguagePref;
        use gpui_kit::AppContext as _;

        let _locale_guard = crate::i18n::locale_test_lock();
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::install(cx);
            crate::i18n::apply(LanguagePref::English, cx);
        });
        let cx = cx.add_empty_window();
        let session = cx.update(|window, cx| cx.new(|cx| super::McpSession::new(window, cx)));
        let weak_session = session.downgrade();
        let filter = cx.read(|cx| {
            let s = session.read(cx);
            assert_eq!(s._subs.len(), 2);
            s.list_filter.clone()
        });

        cx.update(|_, cx| crate::i18n::apply(LanguagePref::Chinese, cx));
        let zh_placeholder = rust_i18n::t!("mcp.search_placeholder", locale = "zh-CN").to_string();
        assert_eq!(
            cx.read(|cx| filter.read(cx).presentation().placeholder().to_string()),
            zh_placeholder
        );

        // Dropping the last strong handle releases the session and its owned subscriptions,
        // so subsequent locale changes no longer mutate the orphaned filter input.
        drop(session);
        cx.update(|_, cx| crate::i18n::apply(LanguagePref::English, cx));
        assert!(weak_session.upgrade().is_none());
        assert_eq!(
            cx.read(|cx| filter.read(cx).presentation().placeholder().to_string()),
            zh_placeholder
        );
    }
}
