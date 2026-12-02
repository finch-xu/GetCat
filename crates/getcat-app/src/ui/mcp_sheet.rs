//! 「MCP」抽屉：连接一个 MCP 服务器，列出 tools / resources / prompts，按 schema 生成表单调用。
//!
//! 连接与结果只在会话内有效，不落盘。网络在 tokio 上跑，客户端放在 `Arc<Mutex<…>>` 里
//! 供后续调用复用（会话版的会话 id 存在客户端里）。

use std::sync::Arc;

use getcat_core::body::pretty::pretty_json;
use getcat_core::mcp::schema::{self, FieldKind, FormFieldSpec};
use getcat_core::mcp::{
    McpClient, McpError, McpOutcome, McpPrompt, McpResource, McpTool, McpVersion, SESSION_VERSION,
    STATELESS_VERSION,
};
use getcat_core::vars;
use gpui_kit::component::{
    ActiveTheme, Disableable, Selectable, Sizable,
    button::{Button, ButtonVariants},
    h_flex,
    input::{Input, InputState},
    tab::{Tab, TabBar},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use gpui_tokio::Tokio;
use tokio::sync::Mutex;

use crate::bridge::HttpClient;
use crate::i18n::tr;
use crate::state::variables;
use crate::ui::kv_table::{KvPlaceholder, KvTable};

pub const MCP_SHEET_WIDTH: f32 = 640.;
/// 结果 JSON 展示的字节上限（更大的截断）
const RESULT_JSON_LIMIT: usize = 64 * 1024;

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
    const ALL: [McpTab; 3] = [McpTab::Tools, McpTab::Resources, McpTab::Prompts];
}

#[derive(Debug, Clone, PartialEq)]
pub enum ListSlot<T> {
    Empty,
    Ready(Vec<T>),
    Failed(SharedString),
}

impl<T> ListSlot<T> {
    fn items(&self) -> &[T] {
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
        /// 美化并截断后的原始结果：调用结束时算一次，渲染时直接用（大结果不在每帧重算）
        pretty: SharedString,
    },
    Failed(SharedString),
}

pub struct FormRow {
    pub spec: FormFieldSpec,
    pub input: Entity<InputState>,
}

pub struct McpSheet {
    pub url: Entity<InputState>,
    pub headers: Entity<KvTable>,
    pub version: McpVersion,
    pub phase: McpPhase,
    pub tab: McpTab,
    pub tools: ListSlot<McpTool>,
    pub resources: ListSlot<McpResource>,
    pub prompts: ListSlot<McpPrompt>,
    pub selected: Option<usize>,
    pub form: Vec<FormRow>,
    pub form_error: Option<SharedString>,
    pub call: CallState,
    client: Option<Arc<Mutex<McpClient>>>,
    /// 每次连接自增；旧连接的结果回来时丢弃
    generation: u64,
    connect_task: Option<Task<()>>,
    call_task: Option<Task<()>>,
}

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

impl McpSheet {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let url = cx.new(|cx| InputState::new(window, cx).placeholder("http://127.0.0.1:8765/mcp"));
        let headers = cx.new(|cx| KvTable::new(KvPlaceholder::Header, window, cx));
        Self {
            url,
            headers,
            version: McpVersion::Stateless2026,
            phase: McpPhase::Idle,
            tab: McpTab::Tools,
            tools: ListSlot::Empty,
            resources: ListSlot::Empty,
            prompts: ListSlot::Empty,
            selected: None,
            form: Vec::new(),
            form_error: None,
            call: CallState::Idle,
            client: None,
            generation: 0,
            connect_task: None,
            call_task: None,
        }
    }

    pub fn set_version(&mut self, version: McpVersion, cx: &mut Context<Self>) {
        self.version = version;
        cx.notify();
    }

    /// 建客户端并依次：握手（会话版）→ 列出三类。握手失败即连接失败；某一类列表失败只记在那一页。
    pub fn connect(&mut self, cx: &mut Context<Self>) {
        // URL 与请求头的 {{var}} 按全局变量 + 当前环境展开
        let sets = variables::variables(cx);
        let ctx = sets.context(&[]);
        let mut resolver = vars::Resolver::new(&ctx);
        let mut url = self.url.read(cx).value().to_string();
        resolver.resolve_in(&mut url);
        let headers: Vec<(String, String)> = self
            .headers
            .read(cx)
            .values(cx)
            .into_iter()
            .filter(|h| h.enabled && !h.key.trim().is_empty())
            .map(|h| {
                let mut v = h.value;
                resolver.resolve_in(&mut v);
                (h.key.trim().to_string(), v)
            })
            .collect();
        let client = match cx.try_global::<HttpClient>() {
            Some(set) => McpClient::from_set(&set.0, &url, headers, self.version),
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
                cx.notify();
                return;
            }
        };
        self.client = Some(client.clone());
        self.phase = McpPhase::Connecting;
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
    }

    pub fn select_tab(&mut self, tab: McpTab, cx: &mut Context<Self>) {
        if self.tab != tab {
            self.tab = tab;
            self.selected = None;
            self.form.clear();
            self.form_error = None;
            self.call = CallState::Idle;
            self.call_task = None;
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
        let generation = self.generation;
        let work = Tokio::spawn(cx, async move {
            let mut c = client.lock().await;
            match op {
                Op::Tool(name, args) => c.call_tool(&name, args).await,
                Op::Resource(uri) => c.read_resource(&uri).await,
                Op::Prompt(name, args) => c.get_prompt(&name, args).await,
            }
        });
        self.call_task = Some(cx.spawn(async move |this, cx| {
            let result = work.await;
            let _ = this.update(cx, |this, cx| {
                if this.generation != generation {
                    return;
                }
                this.call = match result {
                    Ok(Ok(out)) => CallState::Done {
                        pretty: result_text(&out.result),
                        outcome: out,
                    },
                    Ok(Err(e)) => CallState::Failed(mcp_error_text(&e)),
                    Err(e) => CallState::Failed(e.to_string().into()),
                };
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

impl Render for McpSheet {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let connecting = matches!(self.phase, McpPhase::Connecting);
        let (status, status_color): (SharedString, Hsla) = match &self.phase {
            McpPhase::Idle => (tr!("mcp.status_idle"), muted),
            McpPhase::Connecting => (tr!("mcp.status_connecting"), muted),
            McpPhase::Connected { server } => (
                match server {
                    Some(s) => tr!("mcp.status_connected_to", server = s),
                    None => tr!("mcp.status_connected"),
                },
                theme.success,
            ),
            McpPhase::Failed(e) => (e.clone(), theme.danger),
        };

        let version_button = |id: &'static str, v: McpVersion, label: SharedString| {
            Button::new(id)
                .small()
                .outline()
                .label(label.clone())
                .accessibility_label(label)
                .selected(self.version == v)
                .on_click(cx.listener(move |this, _, _, cx| this.set_version(v, cx)))
        };

        let count = |n: usize, slot_failed: bool| -> String {
            if slot_failed {
                "!".to_string()
            } else {
                n.to_string()
            }
        };
        let tab_label = |tab: McpTab| -> SharedString {
            let (name, n, failed) = match tab {
                McpTab::Tools => (
                    tr!("mcp.tab_tools"),
                    self.tools.items().len(),
                    matches!(self.tools, ListSlot::Failed(_)),
                ),
                McpTab::Resources => (
                    tr!("mcp.tab_resources"),
                    self.resources.items().len(),
                    matches!(self.resources, ListSlot::Failed(_)),
                ),
                McpTab::Prompts => (
                    tr!("mcp.tab_prompts"),
                    self.prompts.items().len(),
                    matches!(self.prompts, ListSlot::Failed(_)),
                ),
            };
            format!("{name} ({})", count(n, failed)).into()
        };

        v_flex()
            .id("mcp-sheet")
            .size_full()
            .gap_3()
            .overflow_y_scroll()
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(
                        div().flex_1().min_w_0().child(
                            Input::new(&self.url)
                                .small()
                                .aria_label(tr!("mcp.url_aria")),
                        ),
                    )
                    .child(
                        Button::new("mcp-connect")
                            .primary()
                            .small()
                            .label(tr!("mcp.connect"))
                            .accessibility_label(tr!("mcp.connect"))
                            .loading(connecting)
                            .on_click(cx.listener(|this, _, _, cx| this.connect(cx))),
                    ),
            )
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(div().text_xs().text_color(muted).child(tr!("mcp.version")))
                    .child(version_button(
                        "mcp-version-stateless",
                        McpVersion::Stateless2026,
                        tr!("mcp.version_stateless", version = STATELESS_VERSION),
                    ))
                    .child(version_button(
                        "mcp-version-session",
                        McpVersion::Session2025,
                        tr!("mcp.version_session", version = SESSION_VERSION),
                    )),
            )
            .child(div().text_xs().text_color(muted).child(tr!("mcp.headers")))
            .child(self.headers.clone())
            .child(div().text_sm().text_color(status_color).child(status))
            .when(matches!(self.phase, McpPhase::Connected { .. }), |v| {
                v.child(
                    TabBar::new("mcp-tabs")
                        .underline()
                        .small()
                        .selected_index(
                            McpTab::ALL.iter().position(|t| *t == self.tab).unwrap_or(0),
                        )
                        .on_click(cx.listener(|this, ix: &usize, _, cx| {
                            this.select_tab(McpTab::ALL[*ix], cx)
                        }))
                        .children(McpTab::ALL.map(|t| Tab::new().label(tab_label(t)))),
                )
                .child(self.render_list(cx))
                .children(self.render_detail(cx))
            })
    }
}

impl McpSheet {
    fn render_list(&self, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let failed = match self.tab {
            McpTab::Tools => match &self.tools {
                ListSlot::Failed(e) => Some(e.clone()),
                _ => None,
            },
            McpTab::Resources => match &self.resources {
                ListSlot::Failed(e) => Some(e.clone()),
                _ => None,
            },
            McpTab::Prompts => match &self.prompts {
                ListSlot::Failed(e) => Some(e.clone()),
                _ => None,
            },
        };
        if let Some(e) = failed {
            return div()
                .text_xs()
                .text_color(cx.theme().danger)
                .child(e)
                .into_any_element();
        }
        let rows: Vec<(SharedString, SharedString)> = match self.tab {
            McpTab::Tools => self
                .tools
                .items()
                .iter()
                .map(|t| (t.name.clone().into(), t.description.clone().into()))
                .collect(),
            McpTab::Resources => self
                .resources
                .items()
                .iter()
                .map(|r| {
                    let title = if r.name.is_empty() { &r.uri } else { &r.name };
                    (title.clone().into(), r.uri.clone().into())
                })
                .collect(),
            McpTab::Prompts => self
                .prompts
                .items()
                .iter()
                .map(|p| (p.name.clone().into(), p.description.clone().into()))
                .collect(),
        };
        if rows.is_empty() {
            return div()
                .text_xs()
                .text_color(muted)
                .child(tr!("mcp.list_empty"))
                .into_any_element();
        }
        let selection = cx.theme().selection;
        v_flex()
            .id("mcp-list")
            .max_h(px(220.))
            .overflow_y_scroll()
            .children(rows.into_iter().enumerate().map(|(ix, (title, sub))| {
                v_flex()
                    .id(("mcp-item", ix))
                    .px_2()
                    .py_1()
                    .rounded(cx.theme().radius)
                    .cursor_pointer()
                    .role(Role::Button)
                    .aria_label(title.clone())
                    .when(self.selected == Some(ix), |d| d.bg(selection))
                    .on_click(cx.listener(move |this, _, window, cx| this.select(ix, window, cx)))
                    .child(div().text_sm().child(title))
                    .when(!sub.is_empty(), |d| {
                        d.child(div().text_xs().text_color(muted).truncate().child(sub))
                    })
            }))
            .into_any_element()
    }

    fn render_detail(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        self.selected?;
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let running = matches!(self.call, CallState::Running);
        let action = match self.tab {
            McpTab::Tools => tr!("mcp.call"),
            McpTab::Resources => tr!("mcp.read"),
            McpTab::Prompts => tr!("mcp.get"),
        };
        let fields = self.form.iter().map(|row| {
            let label: SharedString = if row.spec.required {
                format!("{} *", row.spec.name).into()
            } else {
                row.spec.name.clone().into()
            };
            v_flex()
                .gap_1()
                .child(div().text_xs().child(label.clone()))
                .child(Input::new(&row.input).small().aria_label(label))
                .when(!row.spec.description.is_empty(), |v| {
                    v.child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child(row.spec.description.clone()),
                    )
                })
        });
        let result = match &self.call {
            CallState::Idle | CallState::Running => None,
            CallState::Failed(e) => Some(
                div()
                    .text_sm()
                    .text_color(theme.danger)
                    .child(e.clone())
                    .into_any_element(),
            ),
            CallState::Done { outcome, pretty } => Some(render_outcome(outcome, pretty, cx)),
        };
        Some(
            v_flex()
                .gap_2()
                .pt_2()
                .border_t_1()
                .border_color(theme.border)
                .children(fields)
                .when_some(self.form_error.clone(), |v, e| {
                    v.child(div().text_xs().text_color(cx.theme().danger).child(e))
                })
                .child(
                    h_flex().child(
                        Button::new("mcp-invoke")
                            .primary()
                            .small()
                            .label(action.clone())
                            .accessibility_label(action)
                            .loading(running)
                            .disabled(running || self.client.is_none())
                            .on_click(cx.listener(|this, _, _, cx| this.invoke(cx))),
                    ),
                )
                .children(result)
                .into_any_element(),
        )
    }
}

/// 结果 JSON 美化后截断到 [`RESULT_JSON_LIMIT`]（按字符边界）
fn result_text(result: &getcat_core::mcp::JsonValue) -> SharedString {
    let mut json =
        String::from_utf8_lossy(&pretty_json(result.to_string().as_bytes())).into_owned();
    if json.len() > RESULT_JSON_LIMIT {
        let mut cut = RESULT_JSON_LIMIT;
        while !json.is_char_boundary(cut) {
            cut -= 1;
        }
        json.truncate(cut);
        json.push_str("\n…");
    }
    json.into()
}

fn render_outcome(out: &McpOutcome, pretty: &SharedString, cx: &App) -> AnyElement {
    let theme = cx.theme();
    let muted = theme.muted_foreground;
    let block = |text: String| {
        div()
            .p_2()
            .rounded(theme.radius)
            .bg(theme.muted)
            .font_family(theme.mono_font_family.clone())
            .text_xs()
            .child(text)
    };
    v_flex()
        .gap_2()
        .child(
            h_flex()
                .gap_3()
                .text_xs()
                .text_color(muted)
                .child(tr!("mcp.duration", ms = out.duration_ms.to_string()))
                .when(out.is_tool_error(), |h| {
                    h.child(div().text_color(theme.danger).child(tr!("mcp.tool_error")))
                }),
        )
        .children(out.texts().into_iter().map(block))
        .child(
            div()
                .text_xs()
                .text_color(muted)
                .child(tr!("mcp.raw_result")),
        )
        .child(block(pretty.to_string()))
        .when(!out.notifications.is_empty(), |v| {
            v.child(div().text_xs().text_color(muted).child(tr!(
                "mcp.notifications",
                count = out.notifications.len().to_string()
            )))
            .children(out.notifications.iter().map(|n| block(n.to_string())))
        })
        .into_any_element()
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
}
