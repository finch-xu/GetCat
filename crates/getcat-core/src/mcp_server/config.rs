//! Helpers for generating client configuration snippets (`mcp.json`, Claude Code CLI)
//! pointing to GetCat's local Stdio MCP server (`getcat mcp` or `getcat-cli mcp`).

use std::path::Path;

use serde_json::{Map, Value, json};

use crate::codegen::curl::quote_posix;

/// Builds CLI arguments for `getcat mcp` (or `getcat-cli mcp`), appending optional
/// `--workspace`, `--data-dir`, and `--allow-write`.
pub fn build_server_args_with_options(
    workspace: Option<&str>,
    data_dir: Option<&Path>,
    allow_write: bool,
) -> Vec<String> {
    let mut args = vec!["mcp".to_string()];
    if let Some(ws) = workspace.map(str::trim).filter(|s| !s.is_empty()) {
        args.push("--workspace".to_string());
        args.push(ws.to_string());
    }
    if let Some(dir) = data_dir {
        let s = dir.to_string_lossy();
        if !s.trim().is_empty() {
            args.push("--data-dir".to_string());
            args.push(s.into_owned());
        }
    }
    if allow_write {
        args.push("--allow-write".to_string());
    }
    args
}

/// Builds CLI arguments for `getcat mcp` (or `getcat-cli mcp`), appending optional
/// `--workspace` and `--data-dir`.
pub fn build_server_args(workspace: Option<&str>, data_dir: Option<&Path>) -> Vec<String> {
    build_server_args_with_options(workspace, data_dir, false)
}

/// Renders an `mcp.json` snippet directly usable by Claude Desktop, Cursor, Windsurf, etc.
pub fn format_server_mcp_json(
    cli_command: &str,
    workspace: Option<&str>,
    data_dir: Option<&Path>,
) -> String {
    format_server_mcp_json_with_write(cli_command, workspace, data_dir, false)
}

/// Renders an `mcp.json` snippet with optional `--allow-write` flag enabled.
pub fn format_server_mcp_json_with_write(
    cli_command: &str,
    workspace: Option<&str>,
    data_dir: Option<&Path>,
    allow_write: bool,
) -> String {
    let command = normalized_command(cli_command);
    let args = build_server_args_with_options(workspace, data_dir, allow_write);

    let mut entry = Map::new();
    entry.insert("command".to_string(), Value::String(command));
    entry.insert(
        "args".to_string(),
        Value::Array(args.into_iter().map(Value::String).collect()),
    );

    let mut servers = Map::new();
    servers.insert("getcat".to_string(), Value::Object(entry));

    serde_json::to_string_pretty(&json!({ "mcpServers": servers })).unwrap_or_default()
}

/// Renders a `claude mcp add` command for registering GetCat's Stdio MCP server in Claude Code.
pub fn format_server_claude_cli(
    cli_command: &str,
    workspace: Option<&str>,
    data_dir: Option<&Path>,
) -> String {
    format_server_claude_cli_with_write(cli_command, workspace, data_dir, false)
}

/// Renders a `claude mcp add` command with optional `--allow-write` flag enabled.
pub fn format_server_claude_cli_with_write(
    cli_command: &str,
    workspace: Option<&str>,
    data_dir: Option<&Path>,
    allow_write: bool,
) -> String {
    let command = normalized_command(cli_command);
    let args = build_server_args_with_options(workspace, data_dir, allow_write);

    let mut parts = vec![
        "claude".to_string(),
        "mcp".to_string(),
        "add".to_string(),
        "--transport".to_string(),
        "stdio".to_string(),
        "getcat".to_string(),
        "--".to_string(),
        quote_arg(&command),
    ];
    for arg in args {
        parts.push(quote_arg(&arg));
    }
    parts.join(" ")
}

/// Renders an English-only setup prompt that users can paste directly into an AI coding agent
/// (Claude Code, Cursor, Windsurf, Codex, Antigravity, etc.) to configure and verify GetCat MCP.
pub fn format_server_agent_prompt(
    cli_command: &str,
    workspace: Option<&str>,
    data_dir: Option<&Path>,
) -> String {
    let command = normalized_command(cli_command);
    let args = build_server_args(workspace, data_dir);
    let args_json = serde_json::to_string(&args).unwrap_or_else(|_| r#"["mcp"]"#.to_string());
    let mcp_json = format_server_mcp_json(&command, workspace, data_dir);

    format!(
        "Please add the GetCat local read-only MCP server to your MCP configuration \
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
- Strictly read-only on disk; secrets and sensitive headers are always redacted.\n\
- Mutating HTTP methods are blocked on protected environments by default.\n\
- Available tools: `list_workspaces`, `list_environments`, `search_requests`, `get_request`, `generate_code`, `run_request`, `run_folder`, `probe_network`."
    )
}

fn normalized_command(cli_command: &str) -> String {
    let trimmed = cli_command.trim();
    if trimmed.is_empty() {
        "getcat".to_string()
    } else {
        trimmed.to_string()
    }
}

fn quote_arg(value: &str) -> String {
    if !value.is_empty()
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '/' | ':' | '@'))
    {
        value.to_string()
    } else {
        quote_posix(value)
    }
}
