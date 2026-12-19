//! Helpers for generating client configuration snippets (`mcp.json`, Claude Code CLI)
//! pointing to GetCat's own local Stdio MCP server (`getcat-cli mcp`).

use std::path::Path;

use serde_json::{Map, Value, json};

use crate::codegen::curl::quote_posix;

/// Builds CLI arguments for `getcat-cli mcp`, appending optional `--workspace` and `--data-dir`.
pub fn build_server_args(workspace: Option<&str>, data_dir: Option<&Path>) -> Vec<String> {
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
    args
}

/// Renders an `mcp.json` snippet directly usable by Claude Desktop, Cursor, Windsurf, etc.
pub fn format_server_mcp_json(
    cli_command: &str,
    workspace: Option<&str>,
    data_dir: Option<&Path>,
) -> String {
    let command = normalized_command(cli_command);
    let args = build_server_args(workspace, data_dir);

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
    let command = normalized_command(cli_command);
    let args = build_server_args(workspace, data_dir);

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

fn normalized_command(cli_command: &str) -> String {
    let trimmed = cli_command.trim();
    if trimmed.is_empty() {
        "getcat-cli".to_string()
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
