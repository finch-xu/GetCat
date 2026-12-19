//! MCP configuration export/import helpers (`mcp.json`, Claude Code CLI, cURL)
//! and shell command line tokenization for Stdio servers.

use serde_json::{Map, Value, json};

use crate::codegen::curl::{quote_posix, quote_windows};
use crate::model::{KeyValue, Method, RequestDraft};

use super::{McpTransport, McpVersion, SESSION_VERSION, STATELESS_VERSION, client_info};

const PLACEHOLDER_HTTP_URL: &str = "https://api.example.com/mcp";
const PLACEHOLDER_SSE_URL: &str = "https://api.example.com/sse";

/// Parsed result of pasting a Claude Desktop / Cursor / VS Code `mcp.json` snippet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedMcpConfig {
    pub name: Option<String>,
    pub transport: McpTransport,
    pub url: String,
    pub headers: Vec<KeyValue>,
    pub command: String,
    pub args: Vec<String>,
    pub cwd: String,
    pub env: Vec<KeyValue>,
}

/// Splits a shell-style command line into `(command, args)` tokens.
/// Supports single quotes, double quotes (`\"` / `\\`), and unquoted backslash escapes for
/// whitespace and quotes while keeping Windows path separators intact.
pub fn split_command_line(input: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut in_token = false;
    let mut in_single = false;
    let mut in_double = false;
    let mut chars = input.chars().peekable();

    while let Some(c) = chars.next() {
        if in_single {
            if c == '\'' {
                in_single = false;
            } else {
                current.push(c);
            }
            continue;
        }
        if in_double {
            match c {
                '"' => in_double = false,
                '\\' => match chars.peek().copied() {
                    Some(next @ ('"' | '\\' | '$' | '`')) => {
                        chars.next();
                        current.push(next);
                    }
                    _ => current.push('\\'),
                },
                _ => current.push(c),
            }
            continue;
        }
        match c {
            c if c.is_whitespace() => {
                if in_token {
                    tokens.push(std::mem::take(&mut current));
                    in_token = false;
                }
            }
            '\'' => {
                in_single = true;
                in_token = true;
            }
            '"' => {
                in_double = true;
                in_token = true;
            }
            '\\' => {
                in_token = true;
                match chars.peek().copied() {
                    Some(next) if next.is_whitespace() || matches!(next, '\'' | '"') => {
                        chars.next();
                        current.push(next);
                    }
                    _ => current.push('\\'),
                }
            }
            _ => {
                in_token = true;
                current.push(c);
            }
        }
    }
    if in_token {
        tokens.push(current);
    }
    tokens
}

/// Joins `(command, args)` into a single display/editable command line compatible with
/// [`split_command_line`].
pub fn join_command_line(command: &str, args: &[String]) -> String {
    let mut parts = Vec::new();
    let cmd = command.trim();
    if !cmd.is_empty() {
        parts.push(quote_cmd_token(cmd));
    }
    for arg in args {
        parts.push(quote_cmd_token(arg));
    }
    parts.join(" ")
}

fn quote_cmd_token(token: &str) -> String {
    if token.is_empty() {
        return "\"\"".to_string();
    }
    let needs_quote = token
        .chars()
        .any(|c| c.is_whitespace() || matches!(c, '\'' | '"' | '\\'));
    if !needs_quote {
        return token.to_string();
    }
    if !token.contains('\'') {
        return format!("'{token}'");
    }
    let mut out = String::with_capacity(token.len() + 2);
    out.push('"');
    for c in token.chars() {
        if matches!(c, '"' | '\\') {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('"');
    out
}

/// Resolves `(command, args)` from `McpStdioConfig`: if `args` is empty, parses `command` as a
/// command line; otherwise keeps `command` verbatim.
pub fn resolve_stdio_command(command: &str, args: &[String]) -> (String, Vec<String>) {
    let trimmed = command.trim();
    if !args.is_empty() {
        return (trimmed.to_string(), args.to_vec());
    }
    let mut tokens = split_command_line(trimmed);
    if tokens.is_empty() {
        (String::new(), Vec::new())
    } else {
        let cmd = tokens.remove(0);
        (cmd, tokens)
    }
}

/// Derives a safe server identifier key for `mcpServers` / `claude mcp add`.
pub fn derive_server_name(draft: &RequestDraft, request_name: Option<&str>) -> String {
    let raw = request_name
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| match draft.mcp.transport {
            McpTransport::Stdio => {
                let (cmd, _) =
                    resolve_stdio_command(&draft.mcp.stdio.command, &draft.mcp.stdio.args);
                std::path::Path::new(&cmd)
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("mcp-server")
                    .to_string()
            }
            McpTransport::StreamableHttp | McpTransport::LegacySse => {
                url::Url::parse(draft.url.trim())
                    .ok()
                    .and_then(|u| u.host_str().map(ToOwned::to_owned))
                    .unwrap_or_else(|| "mcp-server".to_string())
            }
        });
    sanitize_server_name(&raw)
}

fn sanitize_server_name(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut prev_dash = false;
    for c in raw.chars() {
        let lc = c.to_ascii_lowercase();
        if lc.is_ascii_alphanumeric() || matches!(lc, '.' | '_' | '-') {
            out.push(lc);
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
    }
    let trimmed = out.trim_matches('-').to_string();
    if trimmed.is_empty() {
        "mcp-server".to_string()
    } else {
        trimmed
    }
}

/// Resolves the remote URL and effective user/auth headers (without protocol-managed headers).
fn resolve_remote_url_and_headers(
    draft: &RequestDraft,
    placeholder: &str,
) -> (String, Vec<(String, String)>) {
    let mut clone = draft.clone();
    if clone.url.trim().is_empty() {
        clone.url = placeholder.to_string();
    }
    clone.method = match draft.mcp.transport {
        McpTransport::LegacySse => Method::Get,
        McpTransport::StreamableHttp | McpTransport::Stdio => Method::Post,
    };
    clone.body = crate::model::BodyKind::None;
    match crate::http::prepare(&clone) {
        Ok(prepared) => {
            let headers = prepared
                .headers
                .into_iter()
                .filter(|(k, _)| {
                    !k.eq_ignore_ascii_case("content-type")
                        && !k.eq_ignore_ascii_case("content-length")
                })
                .collect();
            (prepared.url.to_string(), headers)
        }
        Err(_) => {
            let url = if draft.url.trim().is_empty() {
                placeholder.to_string()
            } else {
                draft.url.trim().to_string()
            };
            let headers = draft
                .headers
                .iter()
                .filter(|kv| kv.enabled && !kv.key.trim().is_empty())
                .map(|kv| (kv.key.trim().to_string(), kv.value.clone()))
                .collect();
            (url, headers)
        }
    }
}

/// Renders an `mcp.json` snippet directly usable by Claude Desktop, Claude Code, Cursor, etc.
pub fn format_mcp_json(draft: &RequestDraft, request_name: Option<&str>) -> String {
    let server_name = derive_server_name(draft, request_name);
    let mut entry = Map::new();

    match draft.mcp.transport {
        McpTransport::Stdio => {
            let (cmd, args) =
                resolve_stdio_command(&draft.mcp.stdio.command, &draft.mcp.stdio.args);
            let cmd = if cmd.is_empty() {
                "npx".to_string()
            } else {
                cmd
            };
            entry.insert("command".into(), Value::String(cmd));
            if !args.is_empty() {
                entry.insert(
                    "args".into(),
                    Value::Array(args.into_iter().map(Value::String).collect()),
                );
            }
            let cwd = draft.mcp.stdio.cwd.trim();
            if !cwd.is_empty() {
                entry.insert("cwd".into(), Value::String(cwd.to_string()));
            }
            let mut env_map = Map::new();
            for kv in draft
                .mcp
                .stdio
                .env
                .iter()
                .filter(|kv| kv.enabled && !kv.key.trim().is_empty())
            {
                env_map.insert(kv.key.trim().to_string(), Value::String(kv.value.clone()));
            }
            if !env_map.is_empty() {
                entry.insert("env".into(), Value::Object(env_map));
            }
        }
        McpTransport::StreamableHttp | McpTransport::LegacySse => {
            let is_sse = draft.mcp.transport == McpTransport::LegacySse;
            let placeholder = if is_sse {
                PLACEHOLDER_SSE_URL
            } else {
                PLACEHOLDER_HTTP_URL
            };
            let (url, headers) = resolve_remote_url_and_headers(draft, placeholder);
            entry.insert(
                "type".into(),
                Value::String(if is_sse { "sse" } else { "http" }.to_string()),
            );
            entry.insert("url".into(), Value::String(url));
            if !headers.is_empty() {
                let mut header_map = Map::new();
                for (k, v) in headers {
                    header_map.insert(k, Value::String(v));
                }
                entry.insert("headers".into(), Value::Object(header_map));
            }
        }
    }

    let mut servers = Map::new();
    servers.insert(server_name, Value::Object(entry));
    let root = json!({ "mcpServers": servers });
    serde_json::to_string_pretty(&root).unwrap_or_default()
}

/// Renders a `claude mcp add` CLI command matching the configured MCP transport.
pub fn format_claude_cli(draft: &RequestDraft, request_name: Option<&str>) -> String {
    let name = derive_server_name(draft, request_name);
    let mut parts = vec!["claude".to_string(), "mcp".to_string(), "add".to_string()];

    match draft.mcp.transport {
        McpTransport::StreamableHttp | McpTransport::LegacySse => {
            let is_sse = draft.mcp.transport == McpTransport::LegacySse;
            let placeholder = if is_sse {
                PLACEHOLDER_SSE_URL
            } else {
                PLACEHOLDER_HTTP_URL
            };
            let (url, headers) = resolve_remote_url_and_headers(draft, placeholder);
            parts.push("--transport".into());
            parts.push(if is_sse { "sse" } else { "http" }.into());
            parts.push(quote_cli_arg(&name));
            parts.push(quote_cli_arg(&url));
            for (k, v) in headers {
                parts.push(format!("-H {}", quote_posix(&format!("{k}: {v}"))));
            }
        }
        McpTransport::Stdio => {
            let (cmd, args) =
                resolve_stdio_command(&draft.mcp.stdio.command, &draft.mcp.stdio.args);
            let cmd = if cmd.is_empty() {
                "npx".to_string()
            } else {
                cmd
            };
            parts.push("--transport".into());
            parts.push("stdio".into());
            parts.push(quote_cli_arg(&name));
            for kv in draft
                .mcp
                .stdio
                .env
                .iter()
                .filter(|kv| kv.enabled && !kv.key.trim().is_empty())
            {
                parts.push(format!(
                    "-e {}",
                    quote_posix(&format!("{}={}", kv.key.trim(), kv.value))
                ));
            }
            parts.push("--".into());
            parts.push(quote_cli_arg(&cmd));
            for arg in args {
                parts.push(quote_cli_arg(&arg));
            }
        }
    }

    parts.join(" ")
}

fn quote_cli_arg(value: &str) -> String {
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

/// Renders an executable `curl` (or local shell for Stdio) command for the MCP request.
pub fn format_mcp_curl(draft: &RequestDraft, windows: bool) -> String {
    let q = |s: &str| {
        if windows {
            quote_windows(s)
        } else {
            quote_posix(s)
        }
    };
    let cont = if windows { " ^\n  " } else { " \\\n  " };

    match draft.mcp.transport {
        McpTransport::StreamableHttp => {
            let (url, headers) = resolve_remote_url_and_headers(draft, PLACEHOLDER_HTTP_URL);
            let mut parts = vec![format!("curl -X POST {}", q(&url))];
            parts.push(format!("-H {}", q("Content-Type: application/json")));
            parts.push(format!(
                "-H {}",
                q("Accept: application/json, text/event-stream")
            ));
            for (k, v) in headers {
                let lower = k.to_ascii_lowercase();
                if matches!(
                    lower.as_str(),
                    "accept"
                        | "mcp-protocol-version"
                        | "mcp-method"
                        | "mcp-name"
                        | "mcp-session-id"
                ) {
                    continue;
                }
                parts.push(format!("-H {}", q(&format!("{k}: {v}"))));
            }
            let body = match draft.mcp.version {
                McpVersion::Stateless2026 => {
                    parts.push(format!(
                        "-H {}",
                        q(&format!("MCP-Protocol-Version: {STATELESS_VERSION}"))
                    ));
                    parts.push(format!("-H {}", q("Mcp-Method: tools/list")));
                    json!({
                        "jsonrpc": "2.0",
                        "id": 1,
                        "method": "tools/list",
                        "params": {
                            "_meta": {
                                "io.modelcontextprotocol/protocolVersion": STATELESS_VERSION,
                                "io.modelcontextprotocol/clientInfo": client_info(),
                                "io.modelcontextprotocol/clientCapabilities": {},
                            }
                        }
                    })
                }
                McpVersion::Auto | McpVersion::Session2025 => {
                    json!({
                        "jsonrpc": "2.0",
                        "id": 1,
                        "method": "initialize",
                        "params": {
                            "protocolVersion": SESSION_VERSION,
                            "capabilities": {},
                            "clientInfo": client_info(),
                        }
                    })
                }
            };
            let body_str = serde_json::to_string(&body).unwrap_or_default();
            parts.push(format!("-d {}", q(&body_str)));
            parts.join(cont)
        }
        McpTransport::LegacySse => {
            let (url, headers) = resolve_remote_url_and_headers(draft, PLACEHOLDER_SSE_URL);
            let mut parts = vec![format!("curl -N {}", q(&url))];
            parts.push(format!("-H {}", q("Accept: text/event-stream")));
            for (k, v) in headers {
                if k.eq_ignore_ascii_case("accept") {
                    continue;
                }
                parts.push(format!("-H {}", q(&format!("{k}: {v}"))));
            }
            parts.join(cont)
        }
        McpTransport::Stdio => {
            let (cmd, args) =
                resolve_stdio_command(&draft.mcp.stdio.command, &draft.mcp.stdio.args);
            let cmd = if cmd.is_empty() {
                "npx".to_string()
            } else {
                cmd
            };
            let cwd = draft.mcp.stdio.cwd.trim();
            let env_pairs: Vec<(&str, &str)> = draft
                .mcp
                .stdio
                .env
                .iter()
                .filter(|kv| kv.enabled && !kv.key.trim().is_empty())
                .map(|kv| (kv.key.trim(), kv.value.as_str()))
                .collect();

            if windows {
                let mut segs = Vec::new();
                if !cwd.is_empty() {
                    segs.push(format!("cd /d {}", quote_windows(cwd)));
                }
                for (k, v) in env_pairs {
                    segs.push(format!("set {}={}", k, v));
                }
                let mut cmd_parts = vec![quote_windows(&cmd)];
                for a in args {
                    cmd_parts.push(quote_windows(&a));
                }
                segs.push(cmd_parts.join(" "));
                format!(
                    "REM Local MCP server (Stdio transport)\n{}",
                    segs.join(" && ")
                )
            } else {
                let mut cmd_parts = Vec::new();
                for (k, v) in env_pairs {
                    cmd_parts.push(format!("{}={}", k, quote_posix(v)));
                }
                cmd_parts.push(quote_cli_arg(&cmd));
                for a in args {
                    cmd_parts.push(quote_cli_arg(&a));
                }
                let line = cmd_parts.join(" ");
                if cwd.is_empty() {
                    format!("# Local MCP server (Stdio transport)\n{line}")
                } else {
                    format!(
                        "# Local MCP server (Stdio transport)\ncd {} && {line}",
                        quote_posix(cwd)
                    )
                }
            }
        }
    }
}

/// Parses a Claude Desktop / Claude Code / Cursor / VS Code `mcp.json` snippet or bare server object.
pub fn parse_mcp_json(raw: &str) -> Result<ParsedMcpConfig, String> {
    let val: Value = serde_json::from_str(raw.trim()).map_err(|e| format!("Invalid JSON: {e}"))?;
    let obj = val
        .as_object()
        .ok_or_else(|| "MCP config must be a JSON object".to_string())?;

    let (name, entry_obj) = if let Some(servers) = obj
        .get("mcpServers")
        .or_else(|| obj.get("servers"))
        .and_then(Value::as_object)
    {
        let (k, v) = servers
            .iter()
            .next()
            .ok_or_else(|| "No server entry found in mcpServers/servers".to_string())?;
        let entry = v
            .as_object()
            .ok_or_else(|| format!("Server entry '{k}' must be a JSON object"))?;
        (Some(k.clone()), entry)
    } else {
        (None, obj)
    };

    if let Some(cmd_val) = entry_obj.get("command").and_then(Value::as_str) {
        let command = cmd_val.trim().to_string();
        if command.is_empty() {
            return Err("Server 'command' cannot be empty".to_string());
        }
        let args = entry_obj
            .get("args")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| {
                        v.as_str()
                            .map(ToOwned::to_owned)
                            .or_else(|| v.as_i64().map(|n| n.to_string()))
                            .or_else(|| v.as_u64().map(|n| n.to_string()))
                            .or_else(|| v.as_bool().map(|b| b.to_string()))
                    })
                    .collect()
            })
            .unwrap_or_default();
        let cwd = entry_obj
            .get("cwd")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        let env = parse_kv_object(entry_obj.get("env"));
        return Ok(ParsedMcpConfig {
            name,
            transport: McpTransport::Stdio,
            url: String::new(),
            headers: Vec::new(),
            command,
            args,
            cwd,
            env,
        });
    }

    let url = entry_obj
        .get("url")
        .or_else(|| entry_obj.get("serverUrl"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "MCP config must contain either 'command' or 'url'".to_string())?
        .to_string();

    let kind_str = entry_obj
        .get("type")
        .or_else(|| entry_obj.get("transport"))
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase());

    let transport = match kind_str.as_deref() {
        Some("sse") => McpTransport::LegacySse,
        Some("http" | "streamable-http" | "streamablehttp" | "streamable_http") => {
            McpTransport::StreamableHttp
        }
        Some(other) => {
            return Err(format!("Unsupported MCP transport type: '{other}'"));
        }
        None => {
            let looks_sse = url::Url::parse(&url)
                .ok()
                .is_some_and(|u| u.path().trim_end_matches('/').ends_with("/sse"));
            if looks_sse {
                McpTransport::LegacySse
            } else {
                McpTransport::StreamableHttp
            }
        }
    };

    let headers = parse_kv_object(entry_obj.get("headers"));
    Ok(ParsedMcpConfig {
        name,
        transport,
        url,
        headers,
        command: String::new(),
        args: Vec::new(),
        cwd: String::new(),
        env: Vec::new(),
    })
}

fn parse_kv_object(val: Option<&Value>) -> Vec<KeyValue> {
    let Some(map) = val.and_then(Value::as_object) else {
        return Vec::new();
    };
    map.iter()
        .map(|(k, v)| {
            let val_str = v
                .as_str()
                .map(ToOwned::to_owned)
                .unwrap_or_else(|| v.to_string());
            KeyValue::new(k.clone(), val_str)
        })
        .collect()
}
