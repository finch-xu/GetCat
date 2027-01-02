//! Local Stdio MCP (Model Context Protocol) server exposing GetCat workspaces,
//! collections, environments, code generation, multi-protocol request execution, and
//! opt-in workspace authoring to AI coding agents.
//!
//! Security guarantees:
//! - Strictly read-only on disk by default (`allow_write == false`, never creates directories,
//!   quarantines files, or writes state); opt-in `--allow-write` enables atomic authoring tools
//!   only on writable workspaces.
//! - All secrets, team-encrypted values, and sensitive HTTP headers are redacted before leaving
//!   the engine; only the outbound protocol runners see plaintext values.
//! - Protected environments block mutating operations (HTTP/gRPC/S3/WebDAV and variable writes)
//!   unless explicitly allowed.
//! - Only saved workspace requests can be executed (no arbitrary URL proxy).

pub mod config;
mod loader;
pub mod redact;
mod resources;
mod tools;

#[cfg(test)]
mod tests;

use std::ffi::OsString;
use std::path::PathBuf;

use serde_json::{Map, Value, json};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt};

use crate::mcp::SESSION_VERSION;
use crate::model::Variable;

pub const DEFAULT_MAX_BODY_BYTES: usize = 32 * 1024;
pub const MIN_BODY_BYTES_CAP: usize = 1024;
pub const MAX_BODY_BYTES_CAP: usize = 256 * 1024;

/// Parsed outcome of `getcat mcp <args...>`.
#[derive(Debug, Clone)]
pub enum McpCliAction {
    Run(McpServerConfig),
    Help(String),
    Version(String),
}

/// Parses a single `KEY=VALUE` secret argument into a secret [`Variable`].
pub fn parse_secret_arg(item: &str) -> Result<Variable, String> {
    let Some((k, v)) = item.split_once('=') else {
        return Err(format!("invalid --secret \"{item}\": expected KEY=VALUE"));
    };
    let key = k.trim();
    if key.is_empty() {
        return Err(format!("invalid --secret \"{item}\": key cannot be empty"));
    }
    let mut var = Variable::new(key, v);
    var.secret = true;
    Ok(var)
}

/// Formats help text for the headless `mcp` subcommand exposed by the desktop binary.
pub fn mcp_cli_help(program: &str) -> String {
    format!(
        "Run a local read-only MCP server over stdio for AI coding agents\n\
\n\
Usage: {program} mcp [OPTIONS]\n\
\n\
Options:\n\
      --data-dir <DIR>            GetCat data directory (defaults to the app data directory)\n\
      --workspace <NAME|PATH>     Workspace name or path to an external workspace directory\n\
      --secret <KEY=VALUE>        Inject a secret variable at runtime (repeatable; never saved)\n\
      --identity-file <FILE>      Path to a GetCat post-quantum identity key file\n\
      --allow-protected           Allow mutating operations against protected environments\n\
      --allow-write               Enable opt-in workspace authoring tools\n\
      --insecure                  Skip TLS certificate verification\n\
      --max-body-bytes <BYTES>    Maximum response body bytes before truncation [default: {DEFAULT_MAX_BODY_BYTES}]\n\
  -h, --help                      Print help\n\
  -V, --version                   Print version\n"
    )
}

/// Parses CLI arguments following the `mcp` subcommand without requiring `clap`.
pub fn parse_mcp_cli_args<I>(program: &str, args: I) -> Result<McpCliAction, String>
where
    I: IntoIterator<Item = OsString>,
{
    let mut config = McpServerConfig::default();
    let mut iter = args.into_iter();

    while let Some(raw) = iter.next() {
        let Some(arg) = raw.to_str() else {
            return Err(format!(
                "invalid UTF-8 argument for `mcp`: {}",
                raw.to_string_lossy()
            ));
        };
        if arg == "-h" || arg == "--help" {
            return Ok(McpCliAction::Help(mcp_cli_help(program)));
        }
        if arg == "-V" || arg == "--version" {
            return Ok(McpCliAction::Version(format!(
                "{program} {}",
                env!("CARGO_PKG_VERSION")
            )));
        }

        let (flag, inline_value) = match arg.split_once('=') {
            Some((k, v)) if k.starts_with("--") => (k, Some(OsString::from(v))),
            _ => (arg, None),
        };

        let next_os_value = |flag_name: &str,
                             inline: Option<OsString>,
                             it: &mut I::IntoIter|
         -> Result<OsString, String> {
            match inline {
                Some(v) => Ok(v),
                None => it
                    .next()
                    .ok_or_else(|| format!("missing value for {flag_name}")),
            }
        };

        let next_str_value = |flag_name: &str,
                              inline: Option<OsString>,
                              it: &mut I::IntoIter|
         -> Result<String, String> {
            let v = next_os_value(flag_name, inline, it)?;
            v.into_string().map_err(|bad| {
                format!(
                    "invalid UTF-8 value for {flag_name}: {}",
                    bad.to_string_lossy()
                )
            })
        };

        match flag {
            "--data-dir" => {
                config.data_dir = Some(PathBuf::from(next_os_value(
                    "--data-dir",
                    inline_value,
                    &mut iter,
                )?));
            }
            "--workspace" => {
                config.workspace = Some(next_str_value("--workspace", inline_value, &mut iter)?);
            }
            "--secret" => {
                let raw_secret = next_str_value("--secret", inline_value, &mut iter)?;
                config.extra_secrets.push(parse_secret_arg(&raw_secret)?);
            }
            "--identity-file" => {
                config.identity_file = Some(PathBuf::from(next_os_value(
                    "--identity-file",
                    inline_value,
                    &mut iter,
                )?));
            }
            "--allow-protected" => {
                if inline_value.is_some() {
                    return Err("--allow-protected does not take a value".to_string());
                }
                config.allow_protected = true;
            }
            "--allow-write" => {
                if inline_value.is_some() {
                    return Err("--allow-write does not take a value".to_string());
                }
                config.allow_write = true;
            }
            "--insecure" => {
                if inline_value.is_some() {
                    return Err("--insecure does not take a value".to_string());
                }
                config.insecure = true;
            }
            "--max-body-bytes" => {
                let raw_bytes = next_str_value("--max-body-bytes", inline_value, &mut iter)?;
                config.max_body_bytes = raw_bytes
                    .parse::<usize>()
                    .map_err(|e| format!("invalid --max-body-bytes \"{raw_bytes}\": {e}"))?;
            }
            _ => {
                return Err(format!(
                    "unexpected argument \"{arg}\" for `{program} mcp` (run `{program} mcp --help` for usage)"
                ));
            }
        }
    }

    Ok(McpCliAction::Run(config))
}

/// Runs the newline-delimited JSON-RPC 2.0 MCP server on process stdin/stdout until EOF.
///
/// Shared by both `getcat mcp` (headless desktop binary mode) and `getcat-cli mcp`.
pub fn run_stdio_blocking(config: McpServerConfig) -> Result<(), String> {
    let mut server = McpServer::new(config);
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("failed to initialize tokio runtime: {e}"))?;
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let mut reader = std::io::BufReader::new(stdin.lock());
    let mut writer = stdout.lock();
    let mut line = String::new();
    loop {
        line.clear();
        let n = std::io::BufRead::read_line(&mut reader, &mut line)
            .map_err(|e| format!("MCP stdin read error: {e}"))?;
        if n == 0 {
            break;
        }
        if let Some(response) = runtime.block_on(Box::pin(server.handle_line(&line))) {
            let mut encoded = serde_json::to_string(&response)
                .map_err(|e| format!("MCP JSON encode error: {e}"))?;
            encoded.push('\n');
            std::io::Write::write_all(&mut writer, encoded.as_bytes())
                .and_then(|()| std::io::Write::flush(&mut writer))
                .map_err(|e| format!("MCP stdout write error: {e}"))?;
        }
    }
    Ok(())
}

const SUPPORTED_PROTOCOL_VERSIONS: &[&str] =
    &["2026-07-28", "2025-06-18", "2025-03-26", "2024-11-05"];

const SERVER_INSTRUCTIONS_READONLY: &str = "GetCat local read-only MCP server. Discover workspaces, environments, and saved requests, generate sanitized code, and execute saved HTTP, unary gRPC, Diagnostics, S3, WebDAV, STUN/TURN, and WebRTC requests. Disk state is never modified, secrets and sensitive headers are always redacted, and mutating operations are blocked on protected environments by default.";

const SERVER_INSTRUCTIONS_WRITABLE: &str = "GetCat local MCP server (write mode enabled). Discover and author workspaces, folders, non-secret variables, and saved requests atomically, import collections, generate sanitized code, and execute saved HTTP, unary gRPC, Diagnostics, S3, WebDAV, STUN/TURN, and WebRTC requests. Secrets and sensitive headers are always redacted, secret variables cannot be overwritten via plain MCP, and mutating operations are blocked on protected environments by default.";

/// Configuration for [`McpServer`].
#[derive(Debug, Clone)]
pub struct McpServerConfig {
    pub data_dir: Option<PathBuf>,
    pub workspace: Option<String>,
    pub identity_file: Option<PathBuf>,
    pub extra_secrets: Vec<Variable>,
    pub allow_protected: bool,
    pub allow_write: bool,
    pub insecure: bool,
    pub max_body_bytes: usize,
}

impl Default for McpServerConfig {
    fn default() -> Self {
        Self {
            data_dir: None,
            workspace: None,
            identity_file: None,
            extra_secrets: Vec::new(),
            allow_protected: false,
            allow_write: false,
            insecure: false,
            max_body_bytes: DEFAULT_MAX_BODY_BYTES,
        }
    }
}

impl McpServerConfig {
    pub fn effective_max_body_bytes(&self) -> usize {
        self.max_body_bytes
            .clamp(MIN_BODY_BYTES_CAP, MAX_BODY_BYTES_CAP)
    }
}

/// Stateful JSON-RPC 2.0 Stdio dispatcher for the GetCat MCP server.
pub struct McpServer {
    config: McpServerConfig,
    initialized: bool,
}

impl McpServer {
    pub fn new(config: McpServerConfig) -> Self {
        Self {
            config,
            initialized: false,
        }
    }

    pub fn is_initialized(&self) -> bool {
        self.initialized
    }

    /// Processes a single newline-delimited JSON-RPC 2.0 line.
    /// Returns `None` for notifications (no `"id"` field) or blank lines.
    pub async fn handle_line(&mut self, line: &str) -> Option<Value> {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return None;
        }

        let msg: Value = match serde_json::from_str(trimmed) {
            Ok(v) => v,
            Err(e) => {
                return Some(error_response(
                    Value::Null,
                    -32700,
                    &format!("parse error: {e}"),
                ));
            }
        };

        let Some(obj) = msg.as_object() else {
            return Some(error_response(
                Value::Null,
                -32600,
                "invalid request: expected JSON object",
            ));
        };

        let id = obj.get("id").cloned();
        let is_notification = id.is_none();

        if obj.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
            return Some(error_response(
                id.unwrap_or(Value::Null),
                -32600,
                "invalid request: jsonrpc must be \"2.0\"",
            ));
        }

        let Some(method) = obj.get("method").and_then(Value::as_str) else {
            return Some(error_response(
                id.unwrap_or(Value::Null),
                -32600,
                "invalid request: missing method",
            ));
        };

        let params = obj.get("params");

        if is_notification {
            if method == "notifications/initialized" {
                self.initialized = true;
            }
            return None;
        }

        let req_id = id.unwrap_or(Value::Null);
        let response = match method {
            "initialize" => self.handle_initialize(req_id, params),
            "ping" => ok_response(req_id, json!({})),
            "tools/list" => ok_response(
                req_id,
                json!({ "tools": tools::tool_definitions(&self.config) }),
            ),
            "tools/call" => self.handle_tool_call(req_id, params).await,
            "resources/list" => {
                ok_response(req_id, json!({ "resources": resources::list_resources() }))
            }
            "resources/read" => self.handle_resource_read(req_id, params),
            _ => error_response(req_id, -32601, &format!("method not found: {method}")),
        };
        Some(response)
    }

    /// Runs the newline-delimited JSON-RPC loop until `reader` hits EOF.
    pub async fn serve_stdio<R, W>(&mut self, mut reader: R, mut writer: W) -> std::io::Result<()>
    where
        R: AsyncBufRead + Unpin,
        W: AsyncWrite + Unpin,
    {
        let mut line = String::new();
        loop {
            line.clear();
            let n = reader.read_line(&mut line).await?;
            if n == 0 {
                break;
            }
            if let Some(response) = self.handle_line(&line).await {
                let mut encoded = serde_json::to_string(&response)
                    .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
                encoded.push('\n');
                writer.write_all(encoded.as_bytes()).await?;
                writer.flush().await?;
            }
        }
        Ok(())
    }

    fn handle_initialize(&mut self, id: Value, params: Option<&Value>) -> Value {
        let requested = params
            .and_then(|p| p.get("protocolVersion"))
            .and_then(Value::as_str)
            .unwrap_or(SESSION_VERSION);
        let negotiated = if SUPPORTED_PROTOCOL_VERSIONS.contains(&requested) {
            requested
        } else {
            SESSION_VERSION
        };
        let instructions =
            if self.config.allow_write && loader::is_workspace_writable(&self.config, None) {
                SERVER_INSTRUCTIONS_WRITABLE
            } else {
                SERVER_INSTRUCTIONS_READONLY
            };
        ok_response(
            id,
            json!({
                "protocolVersion": negotiated,
                "capabilities": {
                    "tools": { "listChanged": false },
                    "resources": { "subscribe": false, "listChanged": false }
                },
                "serverInfo": {
                    "name": "getcat",
                    "version": env!("CARGO_PKG_VERSION"),
                },
                "instructions": instructions,
            }),
        )
    }

    async fn handle_tool_call(&self, id: Value, params: Option<&Value>) -> Value {
        let Some(obj) = params.and_then(Value::as_object) else {
            return error_response(id, -32602, "invalid params: expected object");
        };
        let Some(name) = obj.get("name").and_then(Value::as_str) else {
            return error_response(id, -32602, "invalid params: missing tool name");
        };
        if tools::is_write_tool(name) && !self.config.allow_write {
            return ok_response(
                id,
                json!({
                    "content": [{
                        "type": "text",
                        "text": format!("permission denied: tool \"{name}\" requires --allow-write mode (read-only by default)")
                    }],
                    "isError": true,
                }),
            );
        }
        if !tools::is_known_tool(name, self.config.allow_write) {
            return error_response(id, -32602, &format!("unknown tool: {name}"));
        }
        let empty = Map::new();
        let arguments = match obj.get("arguments") {
            None | Some(Value::Null) => &empty,
            Some(Value::Object(map)) => map,
            Some(_) => {
                return error_response(id, -32602, "invalid params: arguments must be an object");
            }
        };

        match Box::pin(tools::call_tool(&self.config, name, arguments)).await {
            Ok(payload) => {
                let text = serde_json::to_string_pretty(&payload).unwrap_or_default();
                ok_response(
                    id,
                    json!({
                        "content": [{ "type": "text", "text": text }],
                        "isError": false,
                    }),
                )
            }
            Err(message) => ok_response(
                id,
                json!({
                    "content": [{ "type": "text", "text": message }],
                    "isError": true,
                }),
            ),
        }
    }

    fn handle_resource_read(&self, id: Value, params: Option<&Value>) -> Value {
        let Some(uri) = params
            .and_then(Value::as_object)
            .and_then(|o| o.get("uri"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            return error_response(id, -32602, "invalid params: missing uri");
        };

        match resources::read_resource(&self.config, uri) {
            Ok(result) => ok_response(id, result),
            Err(message) => error_response(id, -32002, &message),
        }
    }
}

fn ok_response(id: Value, result: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": result,
    })
}

fn error_response(id: Value, code: i64, message: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": code,
            "message": message,
        },
    })
}
