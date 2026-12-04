//! Rendering of an MCP session (capability lists, schema form, call result).

use getcat_core::mcp::McpOutcome;
use gpui_kit::component::{
    ActiveTheme, Disableable, Sizable,
    button::{Button, ButtonVariants},
    h_flex,
    input::Input,
    tab::{Tab, TabBar},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::i18n::tr;
use crate::state::mcp::{CallState, ListSlot, McpPhase, McpSession, McpTab};

impl Render for McpSession {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let muted = theme.muted_foreground;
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
            .id("mcp-session")
            .size_full()
            .gap_3()
            .overflow_y_scroll()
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
                .child(
                    Input::new(&self.list_filter)
                        .small()
                        .cleanable(true)
                        .aria_label(tr!("mcp.search_aria")),
                )
                .child(self.render_list(cx))
                .children(self.render_detail(cx))
            })
    }
}

impl McpSession {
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
            .max_h(px(220.))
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
                            .disabled(running || !self.has_client())
                            .on_click(cx.listener(|this, _, _, cx| this.invoke(cx))),
                    ),
                )
                .children(result)
                .into_any_element(),
        )
    }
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
