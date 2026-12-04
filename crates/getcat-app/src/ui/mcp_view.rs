//! MCP debugging console: the three-pane session view (capabilities, form, result), the
//! status line with the connection settings band, and the URL bar pieces of an MCP tab.

use getcat_core::mcp::{McpOutcome, McpVersion, SESSION_VERSION, STATELESS_VERSION};
use gpui_kit::component::{
    ActiveTheme, Disableable, Selectable, Sizable,
    button::{Button, ButtonVariants},
    h_flex,
    input::Input,
    menu::{DropdownMenu as _, PopupMenuItem},
    tab::{Tab, TabBar},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::i18n::tr;
use crate::state::mcp::{
    CallState, ListSlot, McpConnectRequested, McpPhase, McpResultView, McpSession, McpTab,
};
use crate::state::request_tab::{RequestSection, RequestTab};

/// Width of the capability list column.
const LIST_WIDTH: f32 = 260.;

fn version_label(v: McpVersion) -> SharedString {
    match v {
        McpVersion::Stateless2026 => tr!("mcp.version_stateless", version = STATELESS_VERSION),
        McpVersion::Session2025 => tr!("mcp.version_session", version = SESSION_VERSION),
    }
}

impl Render for McpSession {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.is_connected() {
            return self.render_empty(cx);
        }
        let border = cx.theme().border;
        h_flex()
            .id("mcp-session")
            .size_full()
            .min_h_0()
            .items_stretch()
            .child(
                v_flex()
                    .w(px(LIST_WIDTH))
                    .flex_none()
                    .min_h_0()
                    .border_r_1()
                    .border_color(border)
                    .child(self.render_list_tabs(cx))
                    .child(
                        div().p_2().child(
                            Input::new(&self.list_filter)
                                .small()
                                .cleanable(true)
                                .aria_label(tr!("mcp.search_aria")),
                        ),
                    )
                    .child(self.render_list(cx)),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .border_r_1()
                    .border_color(border)
                    .child(self.render_detail(cx)),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .child(self.render_result(cx)),
            )
            .into_any_element()
    }
}

impl McpSession {
    /// Not connected: what this area is for, the last error if any, and a connect button.
    fn render_empty(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let connecting = matches!(self.phase, McpPhase::Connecting);
        let failure = match &self.phase {
            McpPhase::Failed(e) => Some(e.clone()),
            _ => None,
        };
        v_flex()
            .id("mcp-session")
            .size_full()
            .items_center()
            .justify_center()
            .gap_2()
            .p_6()
            .child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(tr!("mcp.empty_title")),
            )
            .child(
                div()
                    .max_w(px(380.))
                    .text_center()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(tr!("mcp.empty_body")),
            )
            .when_some(failure, |v, e| {
                v.child(
                    div()
                        .max_w(px(480.))
                        .text_center()
                        .text_xs()
                        .text_color(theme.danger)
                        .child(e),
                )
            })
            .child(
                Button::new("mcp-empty-connect")
                    .primary()
                    .small()
                    .label(tr!("mcp.connect"))
                    .accessibility_label(tr!("mcp.connect"))
                    .loading(connecting)
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(McpConnectRequested))),
            )
            .into_any_element()
    }

    fn render_list_tabs(&self, cx: &mut Context<Self>) -> AnyElement {
        let label = |tab: McpTab| -> SharedString {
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
            if failed {
                format!("{name} !").into()
            } else {
                format!("{name} {n}").into()
            }
        };
        TabBar::new("mcp-tabs")
            .underline()
            .small()
            .px_2()
            .selected_index(McpTab::ALL.iter().position(|t| *t == self.tab).unwrap_or(0))
            .on_click(cx.listener(|this, ix: &usize, _, cx| this.select_tab(McpTab::ALL[*ix], cx)))
            .children(McpTab::ALL.map(|t| Tab::new().label(label(t))))
            .into_any_element()
    }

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
        let visible = self.visible_items(cx);
        if rows.is_empty() || visible.is_empty() {
            return div()
                .text_xs()
                .text_color(muted)
                .child(tr!("mcp.list_empty"))
                .into_any_element();
        }
        let selection = cx.theme().selection;
        v_flex()
            .id("mcp-list")
            .flex_1()
            .min_h_0()
            .px_2()
            .pb_2()
            .overflow_y_scroll()
            .children(
                visible
                    .into_iter()
                    .filter_map(|ix| {
                        let (title, sub) = rows.get(ix)?.clone();
                        Some((ix, title, sub))
                    })
                    .map(|(ix, title, sub)| {
                        v_flex()
                            .id(("mcp-item", ix))
                            .px_2()
                            .py_1()
                            .rounded(cx.theme().radius)
                            .cursor_pointer()
                            .role(Role::Button)
                            .aria_label(title.clone())
                            .when(self.selected == Some(ix), |d| d.bg(selection))
                            .on_click(
                                cx.listener(move |this, _, window, cx| this.select(ix, window, cx)),
                            )
                            .child(div().text_sm().child(title))
                            .when(!sub.is_empty(), |d| {
                                d.child(div().text_xs().text_color(muted).truncate().child(sub))
                            })
                    }),
            )
            .into_any_element()
    }

    /// Name and description of the selected item.
    fn selected_heading(&self) -> Option<(SharedString, SharedString)> {
        let ix = self.selected?;
        Some(match self.tab {
            McpTab::Tools => {
                let t = self.tools.items().get(ix)?;
                (t.name.clone().into(), t.description.clone().into())
            }
            McpTab::Resources => {
                let r = self.resources.items().get(ix)?;
                let title = if r.name.is_empty() { &r.uri } else { &r.name };
                (title.clone().into(), r.uri.clone().into())
            }
            McpTab::Prompts => {
                let p = self.prompts.items().get(ix)?;
                (p.name.clone().into(), p.description.clone().into())
            }
        })
    }

    /// Middle pane: the selected item, its schema form and the call button.
    fn render_detail(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let Some((name, description)) = self.selected_heading() else {
            return div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .p_6()
                .text_xs()
                .text_color(muted)
                .child(tr!("mcp.select_hint"))
                .into_any_element();
        };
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
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(label.clone()),
                )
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
        v_flex()
            .size_full()
            .min_h_0()
            .child(
                v_flex()
                    .px_4()
                    .py_3()
                    .gap_1()
                    .border_b_1()
                    .border_color(theme.border)
                    .child(
                        div()
                            .font_family(theme.mono_font_family.clone())
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(name),
                    )
                    .when(!description.is_empty(), |v| {
                        v.child(div().text_xs().text_color(muted).child(description))
                    }),
            )
            .child(
                v_flex()
                    .id("mcp-form")
                    .flex_1()
                    .min_h_0()
                    .px_4()
                    .py_3()
                    .gap_3()
                    .overflow_y_scroll()
                    .children(fields)
                    .when_some(self.form_error.clone(), |v, e| {
                        v.child(div().text_xs().text_color(theme.danger).child(e))
                    }),
            )
            .child(
                h_flex()
                    .px_4()
                    .py_3()
                    .gap_2()
                    .items_center()
                    .border_t_1()
                    .border_color(theme.border)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .text_color(muted)
                            .child(tr!("mcp.invoke_shortcut")),
                    )
                    .child(
                        Button::new("mcp-invoke")
                            .primary()
                            .small()
                            .label(action.clone())
                            .accessibility_label(action)
                            .loading(running)
                            .disabled(running || !self.has_client())
                            .on_click(cx.listener(|this, _, _, cx| this.invoke(cx))),
                    ),
            )
            .into_any_element()
    }

    /// Right pane: result / raw JSON-RPC / notifications of the last call.
    fn render_result(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let (status, status_color): (Option<SharedString>, Hsla) = match &self.call {
            CallState::Idle => (None, muted),
            CallState::Running => (Some(tr!("mcp.running")), muted),
            CallState::Failed(_) => (Some(tr!("mcp.failed")), theme.danger),
            CallState::Done { outcome, .. } if outcome.is_tool_error() => {
                (Some(tr!("mcp.tool_error")), theme.danger)
            }
            CallState::Done { outcome, .. } => (
                Some(tr!("mcp.success_ms", ms = outcome.duration_ms.to_string())),
                theme.success,
            ),
        };
        let notifications = match &self.call {
            CallState::Done { outcome, .. } => outcome.notifications.len(),
            _ => 0,
        };
        let view = self.result_view;
        let header = h_flex()
            .pr_3()
            .items_center()
            .border_b_1()
            .border_color(theme.border)
            .child(
                TabBar::new("mcp-result-view")
                    .underline()
                    .small()
                    .px_2()
                    .flex_1()
                    .selected_index(
                        McpResultView::ALL
                            .iter()
                            .position(|v| *v == view)
                            .unwrap_or(0),
                    )
                    .on_click(cx.listener(|this, ix: &usize, _, cx| {
                        this.set_result_view(McpResultView::ALL[*ix], cx)
                    }))
                    .child(Tab::new().label(tr!("mcp.result_tab")))
                    .child(Tab::new().label(tr!("mcp.raw_tab")))
                    .child(
                        Tab::new()
                            .label(tr!("mcp.notifications", count = notifications.to_string())),
                    ),
            )
            .when_some(status, |h, s| {
                h.child(
                    div()
                        .flex_none()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(status_color)
                        .child(s),
                )
            });
        let body = match &self.call {
            CallState::Idle | CallState::Running => div()
                .p_4()
                .text_xs()
                .text_color(muted)
                .child(tr!("mcp.result_empty"))
                .into_any_element(),
            CallState::Failed(e) => div()
                .p_4()
                .text_sm()
                .text_color(theme.danger)
                .child(e.clone())
                .into_any_element(),
            CallState::Done { outcome, pretty } => render_outcome(outcome, pretty, view, cx),
        };
        v_flex()
            .size_full()
            .min_h_0()
            .child(header)
            .child(
                div()
                    .id("mcp-result")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(body),
            )
            .into_any_element()
    }
}

fn render_outcome(
    out: &McpOutcome,
    pretty: &SharedString,
    view: McpResultView,
    cx: &App,
) -> AnyElement {
    let theme = cx.theme();
    let muted = theme.muted_foreground;
    let block = |text: String| {
        div()
            .p_3()
            .rounded(theme.radius)
            .border_1()
            .border_color(theme.border)
            .bg(theme.muted)
            .font_family(theme.mono_font_family.clone())
            .text_xs()
            .child(text)
    };
    let content = match view {
        McpResultView::Result => {
            let texts = out.texts();
            if texts.is_empty() {
                vec![block(pretty.to_string())]
            } else {
                texts.into_iter().map(block).collect()
            }
        }
        McpResultView::Raw => vec![block(pretty.to_string())],
        McpResultView::Notifications => {
            if out.notifications.is_empty() {
                vec![
                    div()
                        .text_xs()
                        .text_color(muted)
                        .child(tr!("mcp.list_empty")),
                ]
            } else {
                out.notifications
                    .iter()
                    .map(|n| block(n.to_string()))
                    .collect()
            }
        }
    };
    v_flex().p_3().gap_2().children(content).into_any_element()
}

impl RequestTab {
    /// The MCP area below the URL bar: status line, optional connection settings, console.
    pub fn render_mcp_console(&self, cx: &mut Context<Self>) -> AnyElement {
        v_flex()
            .size_full()
            .min_h_0()
            .child(self.render_mcp_status(cx))
            .when(self.mcp_settings_open, |v| {
                v.child(self.render_mcp_settings(cx))
            })
            .child(div().flex_1().min_h_0().child(self.mcp.clone()))
            .into_any_element()
    }

    fn render_mcp_status(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let session = self.mcp.read(cx);
        let (status, color): (SharedString, Hsla) = match &session.phase {
            McpPhase::Idle => (tr!("mcp.status_idle"), muted),
            McpPhase::Connecting => (tr!("mcp.status_connecting"), muted),
            McpPhase::Connected { server } => (
                match server {
                    Some(s) => tr!("mcp.status_connected_to", server = s),
                    None => tr!("mcp.status_connected"),
                },
                theme.success,
            ),
            McpPhase::Failed(_) => (tr!("mcp.status_failed"), theme.danger),
        };
        let counts = session.is_connected().then(|| {
            tr!(
                "mcp.counts",
                tools = session.tools.items().len().to_string(),
                resources = session.resources.items().len().to_string(),
                prompts = session.prompts.items().len().to_string()
            )
        });
        let headers = self.headers.read(cx).count(cx);
        let link = tr!("mcp.headers_link", count = headers.to_string());
        h_flex()
            .px_3()
            .py_2()
            .gap_4()
            .items_center()
            .border_b_1()
            .border_color(theme.border)
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(color)
                    .child(status),
            )
            .children(counts.map(|c| div().text_xs().text_color(muted).child(c)))
            .child(div().flex_1())
            .child(
                Button::new("mcp-settings-toggle")
                    .ghost()
                    .xsmall()
                    .selected(self.mcp_settings_open)
                    .label(link.clone())
                    .accessibility_label(link)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.mcp_settings_open = !this.mcp_settings_open;
                        if !matches!(
                            this.request_section,
                            RequestSection::Headers | RequestSection::Params | RequestSection::Auth
                        ) {
                            this.request_section = RequestSection::Headers;
                        }
                        cx.notify();
                    })),
            )
            .into_any_element()
    }

    /// Headers / params / auth sent with every MCP call (folder settings still apply).
    fn render_mcp_settings(&self, cx: &mut Context<Self>) -> AnyElement {
        const SECTIONS: [RequestSection; 3] = [
            RequestSection::Headers,
            RequestSection::Params,
            RequestSection::Auth,
        ];
        let section = if SECTIONS.contains(&self.request_section) {
            self.request_section
        } else {
            RequestSection::Headers
        };
        let selected = SECTIONS.iter().position(|s| *s == section).unwrap_or(0);
        let basic = self.render_basic_section(section, false, cx);
        v_flex()
            .max_h(px(280.))
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                TabBar::new("mcp-settings-sections")
                    .underline()
                    .small()
                    .px_3()
                    .selected_index(selected)
                    .on_click(cx.listener(|this, ix: &usize, _, cx| {
                        this.request_section = SECTIONS[*ix];
                        cx.notify();
                    }))
                    .child(Tab::new().label(tr!("mcp.settings_headers")))
                    .child(Tab::new().label(tr!("mcp.settings_params")))
                    .child(Tab::new().label(tr!("request.section_auth"))),
            )
            .child(
                div()
                    .id("mcp-settings")
                    .flex_1()
                    .min_h_0()
                    .p_3()
                    .overflow_y_scroll()
                    .child(basic),
            )
            .into_any_element()
    }

    /// URL bar primary button of an MCP tab: connect, or reconnect once connected.
    pub fn render_mcp_action(&self, cx: &mut Context<Self>) -> AnyElement {
        let session = self.mcp.read(cx);
        let connecting = matches!(session.phase, McpPhase::Connecting);
        let connected = session.is_connected();
        let label = if connected {
            tr!("mcp.reconnect")
        } else {
            tr!("mcp.connect")
        };
        let button = Button::new("mcp-connect")
            .large()
            .label(label.clone())
            .accessibility_label(label)
            .loading(connecting)
            .on_click(cx.listener(|this, _, _, cx| this.mcp_connect(cx)));
        if connected {
            button.outline().into_any_element()
        } else {
            button.primary().into_any_element()
        }
    }

    /// Protocol version picker inside the URL capsule of an MCP tab.
    pub fn render_mcp_version_button(&self, cx: &mut Context<Self>) -> AnyElement {
        let current = self.mcp_settings.version;
        let tab = cx.entity().downgrade();
        Button::new("mcp-version")
            .ghost()
            .small()
            .dropdown_caret(true)
            .label(version_label(current))
            .accessibility_label(tr!("mcp.version_aria", version = version_label(current)))
            .dropdown_menu(move |menu, _, _| {
                [McpVersion::Stateless2026, McpVersion::Session2025]
                    .into_iter()
                    .fold(menu, |menu, v| {
                        let tab = tab.clone();
                        menu.item(
                            PopupMenuItem::new(version_label(v))
                                .checked(v == current)
                                .on_click(move |_, _, cx| {
                                    if let Some(tab) = tab.upgrade() {
                                        tab.update(cx, |t, cx| t.set_mcp_version(v, cx));
                                    }
                                }),
                        )
                    })
            })
            .into_any_element()
    }
}
