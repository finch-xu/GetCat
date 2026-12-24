//! Left slide-over drawer body for configuring GetCat's local read-only stdio MCP server
//! (`getcat-cli mcp`) in AI coding agents (Claude Code, Cursor, Windsurf, Codex, etc.).
//!
//! Kept as an independent GPUI entity (matching `CodeSheet`) so rendering never mutates
//! `Workspace` and filesystem CLI detection runs only on creation / drawer open.

use std::path::PathBuf;
use std::time::Duration;

use getcat_core::mcp_server::config::{
    build_server_args_with_options, format_server_agent_prompt,
    format_server_claude_cli_with_write, format_server_mcp_json_with_write,
};
use gpui_kit::component::{
    ActiveTheme, Icon, IconName, Sizable, ThemeStyled as _,
    button::{Button, ButtonVariants},
    checkbox::Checkbox,
    h_flex,
    tab::{Tab, TabBar},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, ClipboardItem, Context, FontWeight, InteractiveElement, IntoElement, ParentElement,
    Render, SharedString, Styled, Window, div,
};

use crate::i18n::tr;
use crate::state::workspaces;

/// Starting width of the MCP Server left slide-over drawer.
pub const MCP_SERVER_SHEET_WIDTH: f32 = 480.;

const COPY_FEEDBACK_DURATION: Duration = Duration::from_secs(2);

const EXPOSED_TOOLS: &[&str] = &[
    "list_workspaces",
    "list_environments",
    "search_requests",
    "get_request",
    "generate_code",
    "run_request",
    "run_folder",
    "probe_network",
];

const WRITE_TOOLS: &[&str] = &[
    "upsert_request",
    "create_folder",
    "set_variable",
    "import_collection",
];

const EXPOSED_RESOURCES: &[&str] = &[
    "getcat://workspaces",
    "getcat://environments",
    "getcat://requests",
    "getcat://requests/<id>",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum McpServerTab {
    #[default]
    Prompt,
    Json,
    Cli,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum McpServerScope {
    #[default]
    CurrentWorkspace,
    AllWorkspaces,
}

/// Detects `getcat-cli` beside the running executable first, then on `PATH`.
pub(crate) fn detect_cli_command() -> (String, bool) {
    let bin_name = if cfg!(windows) {
        "getcat-cli.exe"
    } else {
        "getcat-cli"
    };
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        let sibling = dir.join(bin_name);
        if sibling.is_file() {
            return (sibling.display().to_string(), true);
        }
    }
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            if dir.join(bin_name).is_file() {
                return ("getcat-cli".to_string(), true);
            }
        }
    }
    ("getcat-cli".to_string(), false)
}

/// Returns the active data directory when it differs from the platform default root.
pub(crate) fn custom_data_dir_arg(cx: &App) -> Option<PathBuf> {
    let active = crate::state::data_directory::state(cx)?.active.as_ref()?;
    let default_root = getcat_core::store::Store::default_root()?;
    let active_canon = active.canonicalize().unwrap_or_else(|_| active.clone());
    let default_canon = default_root
        .canonicalize()
        .unwrap_or_else(|_| default_root.clone());
    if active_canon != default_canon {
        Some(active.clone())
    } else {
        None
    }
}

/// Returns the active workspace name when it is not the default workspace.
pub(crate) fn active_workspace_arg(cx: &App) -> Option<String> {
    let entry = workspaces::active_entry(cx)?;
    if entry.is_default_workspace() {
        None
    } else {
        Some(entry.name.clone())
    }
}

pub struct McpServerSheet {
    tab: McpServerTab,
    scope: McpServerScope,
    allow_write: bool,
    cli_cmd: String,
    cli_found: bool,
    active_workspace: Option<String>,
    custom_data_dir: Option<PathBuf>,
    prompt_text: SharedString,
    json_text: SharedString,
    cli_text: SharedString,
    capabilities_open: bool,
    copied: bool,
    copy_generation: u64,
}

impl McpServerSheet {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let mut sheet = Self {
            tab: McpServerTab::default(),
            scope: McpServerScope::default(),
            allow_write: false,
            cli_cmd: String::new(),
            cli_found: false,
            active_workspace: None,
            custom_data_dir: None,
            prompt_text: SharedString::default(),
            json_text: SharedString::default(),
            cli_text: SharedString::default(),
            capabilities_open: false,
            copied: false,
            copy_generation: 0,
        };
        sheet.refresh(cx);
        sheet
    }

    /// Re-runs CLI detection and snapshots active workspace / data directory state.
    /// Returns whether `getcat-cli` was detected.
    pub fn refresh(&mut self, cx: &mut Context<Self>) -> bool {
        let (cli_cmd, cli_found) = detect_cli_command();
        let next_workspace = active_workspace_arg(cx);
        let next_data_dir = custom_data_dir_arg(cx);

        match (&self.active_workspace, &next_workspace) {
            (_, None) => self.scope = McpServerScope::AllWorkspaces,
            (prev, Some(_)) if prev != &next_workspace => {
                self.scope = McpServerScope::CurrentWorkspace;
            }
            _ => {}
        }

        self.cli_cmd = cli_cmd;
        self.cli_found = cli_found;
        self.active_workspace = next_workspace;
        self.custom_data_dir = next_data_dir;
        self.regenerate();
        self.copied = false;
        self.copy_generation = self.copy_generation.wrapping_add(1);
        cx.notify();
        self.cli_found
    }

    fn effective_workspace(&self) -> Option<&str> {
        match self.scope {
            McpServerScope::CurrentWorkspace => self.active_workspace.as_deref(),
            McpServerScope::AllWorkspaces => None,
        }
    }

    fn regenerate(&mut self) {
        let ws = self.effective_workspace().map(str::to_owned);
        let data_dir = self.custom_data_dir.clone();
        self.json_text = format_server_mcp_json_with_write(
            &self.cli_cmd,
            ws.as_deref(),
            data_dir.as_deref(),
            self.allow_write,
        )
        .into();
        self.cli_text = format_server_claude_cli_with_write(
            &self.cli_cmd,
            ws.as_deref(),
            data_dir.as_deref(),
            self.allow_write,
        )
        .into();
        self.prompt_text = if self.allow_write {
            format_agent_prompt_with_write(
                &self.cli_cmd,
                ws.as_deref(),
                data_dir.as_deref(),
                &self.json_text,
            )
            .into()
        } else {
            format_server_agent_prompt(&self.cli_cmd, ws.as_deref(), data_dir.as_deref()).into()
        };
    }

    fn set_allow_write(&mut self, allow_write: bool, cx: &mut Context<Self>) {
        if self.allow_write == allow_write {
            return;
        }
        self.allow_write = allow_write;
        self.regenerate();
        self.copied = false;
        self.copy_generation = self.copy_generation.wrapping_add(1);
        cx.notify();
    }

    fn set_tab(&mut self, tab: McpServerTab, cx: &mut Context<Self>) {
        if self.tab == tab {
            return;
        }
        self.tab = tab;
        self.copied = false;
        self.copy_generation = self.copy_generation.wrapping_add(1);
        cx.notify();
    }

    fn set_scope(&mut self, scope: McpServerScope, cx: &mut Context<Self>) {
        if self.scope == scope {
            return;
        }
        self.scope = scope;
        self.regenerate();
        self.copied = false;
        self.copy_generation = self.copy_generation.wrapping_add(1);
        cx.notify();
    }

    fn toggle_capabilities(&mut self, cx: &mut Context<Self>) {
        self.capabilities_open = !self.capabilities_open;
        cx.notify();
    }

    fn active_snippet(&self) -> &SharedString {
        match self.tab {
            McpServerTab::Prompt => &self.prompt_text,
            McpServerTab::Json => &self.json_text,
            McpServerTab::Cli => &self.cli_text,
        }
    }

    fn copy_active(&mut self, cx: &mut Context<Self>) {
        let text = self.active_snippet().to_string();
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.copied = true;
        self.copy_generation = self.copy_generation.wrapping_add(1);
        let generation = self.copy_generation;
        cx.notify();

        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(COPY_FEEDBACK_DURATION).await;
            let _ = this.update(cx, |sheet, cx| {
                if sheet.copy_generation == generation && sheet.copied {
                    sheet.copied = false;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(crate) fn cli_found_status(&self) -> bool {
        self.cli_found
    }

    #[cfg(test)]
    pub fn tab(&self) -> McpServerTab {
        self.tab
    }

    #[cfg(test)]
    pub fn set_tab_for_test(&mut self, tab: McpServerTab, cx: &mut Context<Self>) {
        self.set_tab(tab, cx);
    }

    #[cfg(test)]
    pub fn scope(&self) -> McpServerScope {
        self.scope
    }

    #[cfg(test)]
    pub fn set_scope_for_test(&mut self, scope: McpServerScope, cx: &mut Context<Self>) {
        self.set_scope(scope, cx);
    }

    #[cfg(test)]
    pub fn toggle_capabilities_for_test(&mut self, cx: &mut Context<Self>) {
        self.toggle_capabilities(cx);
    }

    #[cfg(test)]
    pub fn active_text(&self) -> &SharedString {
        self.active_snippet()
    }

    #[cfg(test)]
    pub fn allow_write(&self) -> bool {
        self.allow_write
    }

    #[cfg(test)]
    pub fn set_allow_write_for_test(&mut self, allow_write: bool, cx: &mut Context<Self>) {
        self.set_allow_write(allow_write, cx);
    }

    #[cfg(test)]
    pub fn json_text(&self) -> &SharedString {
        &self.json_text
    }

    #[cfg(test)]
    pub fn cli_text(&self) -> &SharedString {
        &self.cli_text
    }

    #[cfg(test)]
    pub fn set_active_workspace_for_test(
        &mut self,
        workspace: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.active_workspace = workspace;
        if self.active_workspace.is_none() {
            self.scope = McpServerScope::AllWorkspaces;
        }
        self.regenerate();
        cx.notify();
    }
}

impl Render for McpServerSheet {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mono = cx.theme().mono_font_family.clone();
        let fg = cx.theme().foreground;
        let muted = cx.theme().muted_foreground;
        let border = cx.theme().border;
        let code_bg = cx.theme().secondary;
        let card_bg = cx.theme().group_box;
        let status_color = if self.cli_found {
            cx.theme().success
        } else {
            cx.theme().warning
        };
        let status_text = if self.cli_found {
            tr!(
                "settings.mcp_server_cli_found",
                command = self.cli_cmd.clone()
            )
        } else {
            tr!("settings.mcp_server_cli_missing")
        };

        let selected_ix = match self.tab {
            McpServerTab::Prompt => 0,
            McpServerTab::Json => 1,
            McpServerTab::Cli => 2,
        };
        let hint = match self.tab {
            McpServerTab::Prompt => tr!("mcp_server.prompt_hint"),
            McpServerTab::Json => tr!("mcp_server.json_hint"),
            McpServerTab::Cli => tr!("mcp_server.cli_hint"),
        };
        let copy_label = if self.copied {
            tr!("mcp_server.copied")
        } else {
            match self.tab {
                McpServerTab::Prompt => tr!("mcp_server.copy_prompt"),
                McpServerTab::Json => tr!("mcp_server.copy_json"),
                McpServerTab::Cli => tr!("mcp_server.copy_cli"),
            }
        };
        let copy_icon = if self.copied {
            IconName::Check
        } else {
            IconName::Copy
        };
        let active_text = self.active_snippet().clone();
        let custom_data_dir_label = self
            .custom_data_dir
            .as_ref()
            .map(|p| tr!("mcp_server.data_dir_note", path = p.display().to_string()));
        let active_ws = self.active_workspace.clone();
        let scope = self.scope;
        let allow_write = self.allow_write;
        let capabilities_open = self.capabilities_open;
        let warning = cx.theme().warning;

        v_flex()
            .w_full()
            .gap_3()
            .pb_4()
            // 1. CLI status & security card
            .child(
                v_flex()
                    .w_full()
                    .p_3()
                    .gap_1p5()
                    .rounded_md()
                    .border_1()
                    .border_color(border)
                    .bg(card_bg)
                    .child(
                        h_flex()
                            .w_full()
                            .gap_2()
                            .items_center()
                            .child(
                                div()
                                    .size_1p5()
                                    .flex_none()
                                    .rounded_full_style(cx)
                                    .bg(status_color),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(fg)
                                    .child(status_text),
                            ),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child(tr!("settings.mcp_server_readonly_hint")),
                    )
                    .when_some(custom_data_dir_label, |col, note| {
                        col.child(
                            div()
                                .text_xs()
                                .font_family(mono.clone())
                                .text_color(muted)
                                .child(note),
                        )
                    }),
            )
            // 2. Scope selector (only when a non-default workspace is active)
            .when_some(active_ws, |col, ws_name| {
                let current_btn = Button::new("mcp-server-scope-current")
                    .xsmall()
                    .when(scope == McpServerScope::CurrentWorkspace, |b| b.primary())
                    .when(scope != McpServerScope::CurrentWorkspace, |b| b.outline())
                    .accessibility_label(tr!("mcp_server.scope_current", name = ws_name.clone()))
                    .label(tr!("mcp_server.scope_current", name = ws_name))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.set_scope(McpServerScope::CurrentWorkspace, cx);
                    }));
                let all_btn = Button::new("mcp-server-scope-all")
                    .xsmall()
                    .when(scope == McpServerScope::AllWorkspaces, |b| b.primary())
                    .when(scope != McpServerScope::AllWorkspaces, |b| b.outline())
                    .accessibility_label(tr!("mcp_server.scope_all"))
                    .label(tr!("mcp_server.scope_all"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.set_scope(McpServerScope::AllWorkspaces, cx);
                    }));
                col.child(
                    h_flex()
                        .w_full()
                        .items_center()
                        .gap_2()
                        .flex_wrap()
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(muted)
                                .child(tr!("mcp_server.scope_label")),
                        )
                        .child(current_btn)
                        .child(all_btn),
                )
            })
            // 2b. Opt-in write access toggle (`--allow-write`, default OFF)
            .child(
                v_flex()
                    .w_full()
                    .p_3()
                    .gap_1p5()
                    .rounded_md()
                    .border_1()
                    .border_color(if allow_write {
                        warning.opacity(0.6)
                    } else {
                        border
                    })
                    .bg(if allow_write {
                        crate::ui::tint_bg(warning, 0.08, cx.theme().background, cx)
                    } else {
                        card_bg
                    })
                    .child(
                        Checkbox::new("mcp-server-allow-write")
                            .checked(allow_write)
                            .label(tr!("collab_tools_ui.mcp.allow_write_label"))
                            .accessibility_label(tr!("collab_tools_ui.mcp.allow_write_label"))
                            .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                this.set_allow_write(*checked, cx);
                            })),
                    )
                    .child(
                        div()
                            .pl_6()
                            .text_xs()
                            .text_color(if allow_write { warning } else { muted })
                            .child(tr!("collab_tools_ui.mcp.allow_write_hint")),
                    ),
            )
            // 3. 3-tab switcher
            .child(
                TabBar::new("mcp-server-tabs")
                    .underline()
                    .small()
                    .w_full()
                    .selected_index(selected_ix)
                    .on_click(cx.listener(|this, ix: &usize, _, cx| {
                        let next = match *ix {
                            0 => McpServerTab::Prompt,
                            1 => McpServerTab::Json,
                            _ => McpServerTab::Cli,
                        };
                        this.set_tab(next, cx);
                    }))
                    .child(Tab::new().label(tr!("mcp_server.tab_prompt")))
                    .child(Tab::new().label(tr!("mcp_server.tab_json")))
                    .child(Tab::new().label(tr!("mcp_server.tab_cli"))),
            )
            // 4. Contextual 1-line hint
            .child(div().text_xs().text_color(muted).child(hint))
            // 5. Monospace preview block
            .child(
                div()
                    .id("mcp-server-snippet")
                    .w_full()
                    .p_3()
                    .rounded_md()
                    .border_1()
                    .border_color(border)
                    .bg(code_bg)
                    .text_xs()
                    .font_family(mono.clone())
                    .text_color(fg)
                    .child(active_text),
            )
            // Primary copy button
            .child(
                h_flex().w_full().items_center().justify_start().child(
                    Button::new("mcp-server-copy-active")
                        .primary()
                        .small()
                        .icon(Icon::new(copy_icon).size_3p5())
                        .accessibility_label(copy_label.clone())
                        .label(copy_label)
                        .on_click(cx.listener(|this, _, _, cx| this.copy_active(cx))),
                ),
            )
            // 6. Collapsible capabilities overview
            .child(
                v_flex()
                    .w_full()
                    .pt_1()
                    .border_t_1()
                    .border_color(border)
                    .gap_2()
                    .child(
                        Button::new("mcp-server-capabilities-toggle")
                            .ghost()
                            .small()
                            .w_full()
                            .justify_start()
                            .icon(
                                Icon::new(if capabilities_open {
                                    IconName::ChevronDown
                                } else {
                                    IconName::ChevronRight
                                })
                                .size_3p5(),
                            )
                            .accessibility_label(tr!("mcp_server.capabilities_toggle"))
                            .label(tr!("mcp_server.capabilities_toggle"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.toggle_capabilities(cx);
                            })),
                    )
                    .when(capabilities_open, |col| {
                        col.child(
                            v_flex()
                                .w_full()
                                .px_1()
                                .gap_2p5()
                                .child(
                                    v_flex()
                                        .w_full()
                                        .gap_1p5()
                                        .child(
                                            div()
                                                .text_xs()
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(muted)
                                                .child(tr!("mcp_server.capabilities_tools")),
                                        )
                                        .child(
                                            h_flex().w_full().flex_wrap().gap_1p5().children(
                                                EXPOSED_TOOLS
                                                    .iter()
                                                    .chain(if allow_write {
                                                        WRITE_TOOLS.iter()
                                                    } else {
                                                        [].iter()
                                                    })
                                                    .map(|tool| {
                                                        let is_write = WRITE_TOOLS.contains(tool);
                                                        div()
                                                            .px_2()
                                                            .py_0p5()
                                                            .rounded_sm()
                                                            .border_1()
                                                            .border_color(if is_write {
                                                                warning.opacity(0.5)
                                                            } else {
                                                                border
                                                            })
                                                            .bg(code_bg)
                                                            .text_xs()
                                                            .font_family(mono.clone())
                                                            .text_color(fg)
                                                            .child(*tool)
                                                    }),
                                            ),
                                        ),
                                )
                                .child(
                                    v_flex()
                                        .w_full()
                                        .gap_1()
                                        .child(
                                            div()
                                                .text_xs()
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(muted)
                                                .child(tr!("mcp_server.capabilities_resources")),
                                        )
                                        .children(EXPOSED_RESOURCES.iter().map(|uri| {
                                            div()
                                                .text_xs()
                                                .font_family(mono.clone())
                                                .text_color(fg)
                                                .child(*uri)
                                        })),
                                ),
                        )
                    }),
            )
    }
}

fn format_agent_prompt_with_write(
    cli_command: &str,
    workspace: Option<&str>,
    data_dir: Option<&std::path::Path>,
    mcp_json: &str,
) -> String {
    let command = if cli_command.trim().is_empty() {
        "getcat-cli"
    } else {
        cli_command.trim()
    };
    let args = build_server_args_with_options(workspace, data_dir, true);
    let args_json =
        serde_json::to_string(&args).unwrap_or_else(|_| r#"["mcp","--allow-write"]"#.to_string());
    format!(
        "Please add the GetCat local MCP server (with opt-in workspace write access) to your MCP configuration \
(or tell me the exact config file to update if you cannot edit it directly), \
then verify the connection by calling `list_workspaces`.\n\
\n\
Server name: `getcat`\n\
Transport: `stdio`\n\
Command: `{command}`\n\
Args: `{args_json}`\n\
\n\
Standard `mcpServers` JSON snippet:\n\
```json\n\
{mcp_json}\n\
```\n\
\n\
Notes:\n\
- `--allow-write` is enabled: write tools (`upsert_request`, `create_folder`, `set_variable`, `import_collection`) can modify non-secret workspace data.\n\
- Secrets and sensitive headers remain redacted, and mutating HTTP methods stay blocked on protected environments by default."
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::{AppContext as _, TestAppContext};

    #[gpui_kit::test]
    fn allow_write_toggle_defaults_off_and_updates_snippets(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
        });
        let sheet = cx.new(McpServerSheet::new);

        cx.read(|app| {
            let s = sheet.read(app);
            assert!(!s.allow_write(), "allow_write must default to OFF");
            assert!(
                !s.json_text().contains("--allow-write"),
                "JSON snippet must omit --allow-write by default: {}",
                s.json_text()
            );
            assert!(
                !s.cli_text().contains("--allow-write"),
                "CLI snippet must omit --allow-write by default: {}",
                s.cli_text()
            );
            assert!(
                !s.active_text().contains("--allow-write"),
                "Prompt snippet must omit --allow-write by default: {}",
                s.active_text()
            );
        });

        sheet.update(cx, |s, cx| s.set_allow_write_for_test(true, cx));

        cx.read(|app| {
            let s = sheet.read(app);
            assert!(s.allow_write());
            assert!(
                s.json_text().contains("\"--allow-write\""),
                "JSON snippet must include --allow-write when enabled: {}",
                s.json_text()
            );
            assert!(
                s.cli_text().contains("--allow-write"),
                "CLI snippet must include --allow-write when enabled: {}",
                s.cli_text()
            );
            assert!(
                s.active_text().contains("--allow-write"),
                "Prompt snippet must include --allow-write when enabled: {}",
                s.active_text()
            );
        });

        sheet.update(cx, |s, cx| s.set_allow_write_for_test(false, cx));

        cx.read(|app| {
            let s = sheet.read(app);
            assert!(!s.allow_write());
            assert!(!s.json_text().contains("--allow-write"));
            assert!(!s.cli_text().contains("--allow-write"));
        });
    }
}
