//! MCP (Model Context Protocol) client supporting three transports:
//! - Streamable HTTP (`Auto` negotiation, `2025-06-18` session, `2026-07-28` stateless)
//! - Legacy HTTP+SSE (`2024-11-05` dual-channel `GET /sse` + `POST` endpoint)
//! - Local Stdio subprocess (newline-delimited JSON-RPC over `stdin`/`stdout`)

pub mod config;
pub mod legacy_sse;
pub mod schema;
pub mod stdio;
pub mod streamable_http;

use serde_json::{Value, json};
use tokio::io::{AsyncBufRead, AsyncWrite};

/// JSON-RPC payload value re-exported so `getcat-app` doesn't need `serde_json` directly.
pub use serde_json::Value as JsonValue;

pub const STATELESS_VERSION: &str = "2026-07-28";
pub const SESSION_VERSION: &str = "2025-06-18";
pub const LEGACY_SSE_VERSION: &str = "2024-11-05";
const ACCEPT: &str = "application/json, text/event-stream";
/// Pagination cap to prevent infinite loops on cyclic cursors.
const MAX_PAGES: usize = 50;
/// Maximum raw body bytes preserved in non-JSON HTTP error messages.
const ERROR_BODY_LIMIT: usize = 2048;

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, Default, serde::Serialize, serde::Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum McpTransport {
    #[default]
    StreamableHttp,
    LegacySse,
    Stdio,
}

impl McpTransport {
    pub const ALL: [McpTransport; 3] = [
        McpTransport::StreamableHttp,
        McpTransport::LegacySse,
        McpTransport::Stdio,
    ];
}

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, Default, serde::Serialize, serde::Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum McpVersion {
    #[default]
    Auto,
    Session2025,
    Stateless2026,
}

impl McpVersion {
    pub const ALL: [McpVersion; 3] = [
        McpVersion::Auto,
        McpVersion::Session2025,
        McpVersion::Stateless2026,
    ];
}

#[derive(Debug, Clone, thiserror::Error)]
pub enum McpError {
    #[error("{0}")]
    Transport(String),
    #[error("HTTP {status}: {body}")]
    Http { status: u16, body: String },
    #[error("JSON-RPC error {code}: {message}")]
    Rpc { code: i64, message: String },
    #[error("invalid response: {0}")]
    InvalidResponse(String),
    #[error("not initialized")]
    NotInitialized,
    #[error("invalid URL: {0}")]
    InvalidUrl(String),
    #[error("{0}")]
    InvalidCommand(String),
    #[error("{0}")]
    ProcessExited(String),
}

#[derive(Debug, Clone, PartialEq)]
pub struct McpTool {
    pub name: String,
    pub description: String,
    pub input_schema: Value,
}

#[derive(Debug, Clone, PartialEq)]
pub struct McpResource {
    pub uri: String,
    pub name: String,
    pub description: String,
    pub mime_type: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct McpPromptArg {
    pub name: String,
    pub description: String,
    pub required: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct McpPrompt {
    pub name: String,
    pub description: String,
    pub arguments: Vec<McpPromptArg>,
}

/// Result of a single MCP call: `result` as returned by the server, any `notifications` delivered
/// alongside it, and raw JSON-RPC `request`/`response` envelopes for the wire inspector.
#[derive(Debug, Clone, PartialEq)]
pub struct McpOutcome {
    pub result: Value,
    pub notifications: Vec<Value>,
    pub duration_ms: u64,
    pub request: Value,
    pub response: Value,
}

/// Failed MCP call paired with the raw JSON-RPC request/response envelopes when available.
#[derive(Debug, Clone)]
pub struct McpCallError {
    pub error: McpError,
    pub request: Option<Value>,
    pub response: Option<Value>,
}

impl McpOutcome {
    /// Extracts text blocks across tool `content[].text`, resource `contents[].text`,
    /// and prompt `messages[].content.text`.
    pub fn texts(&self) -> Vec<String> {
        let mut out = Vec::new();
        let r = &self.result;
        for block in r["content"].as_array().into_iter().flatten() {
            if let Some(t) = block["text"].as_str() {
                out.push(t.to_string());
            }
        }
        for block in r["contents"].as_array().into_iter().flatten() {
            if let Some(t) = block["text"].as_str() {
                out.push(t.to_string());
            }
        }
        for msg in r["messages"].as_array().into_iter().flatten() {
            if let Some(t) = msg["content"]["text"].as_str() {
                out.push(t.to_string());
            }
        }
        out
    }

    /// True when the tool executed and self-reported `isError: true`.
    pub fn is_tool_error(&self) -> bool {
        self.result["isError"].as_bool().unwrap_or(false)
    }
}

enum TransportKind {
    StreamableHttp(streamable_http::StreamableHttpTransport),
    LegacySse(legacy_sse::LegacySseTransport),
    Stdio(Box<stdio::StdioTransport>),
}

pub struct McpClient {
    transport: TransportKind,
    next_id: u64,
    negotiated_protocol: Option<String>,
}

fn str_field(v: &Value, key: &str) -> String {
    v[key].as_str().unwrap_or("").to_string()
}

impl McpClient {
    /// Creates a Streamable HTTP MCP client using the provided `reqwest::Client`.
    pub fn new(
        http: reqwest::Client,
        endpoint: impl Into<String>,
        headers: Vec<(String, String)>,
        version: McpVersion,
    ) -> Self {
        let negotiated_protocol = match version {
            McpVersion::Stateless2026 => Some(STATELESS_VERSION.to_string()),
            McpVersion::Session2025 | McpVersion::Auto => None,
        };
        Self {
            transport: TransportKind::StreamableHttp(
                streamable_http::StreamableHttpTransport::new(http, endpoint, headers, version),
            ),
            next_id: 1,
            negotiated_protocol,
        }
    }

    /// Creates a Streamable HTTP MCP client selecting proxy/client-cert config from `ClientSet`.
    pub fn from_set(
        set: &crate::client_cert::ClientSet,
        endpoint: &str,
        headers: Vec<(String, String)>,
        version: McpVersion,
    ) -> Result<Self, McpError> {
        Self::from_target(
            Some(set),
            McpTarget::StreamableHttp {
                url: endpoint.to_string(),
                headers,
                version,
            },
        )
    }

    /// Creates an MCP client from any [`McpTarget`] transport configuration.
    pub fn from_target(
        set: Option<&crate::client_cert::ClientSet>,
        target: McpTarget,
    ) -> Result<Self, McpError> {
        match target {
            McpTarget::StreamableHttp {
                url,
                headers,
                version,
            } => {
                let parsed = parse_http_url(&url)?;
                let http = select_http_client(set, &parsed)?;
                Ok(Self::new(http, parsed.to_string(), headers, version))
            }
            McpTarget::LegacySse { url, headers } => {
                let parsed = parse_http_url(&url)?;
                let http = select_http_client(set, &parsed)?;
                Ok(Self {
                    transport: TransportKind::LegacySse(legacy_sse::LegacySseTransport::new(
                        http,
                        parsed.to_string(),
                        headers,
                    )),
                    next_id: 1,
                    negotiated_protocol: None,
                })
            }
            McpTarget::Stdio {
                command,
                args,
                cwd,
                env,
                inherit_env,
            } => {
                let transport = stdio::StdioTransport::new(stdio::StdioLaunchConfig {
                    command,
                    args,
                    cwd,
                    env,
                    inherit_env,
                })?;
                Ok(Self {
                    transport: TransportKind::Stdio(Box::new(transport)),
                    next_id: 1,
                    negotiated_protocol: None,
                })
            }
        }
    }

    /// Creates a Stdio MCP client backed by arbitrary async I/O streams (for tests).
    pub fn from_stdio_io<W, R>(writer: W, reader: R) -> Self
    where
        W: AsyncWrite + Unpin + Send + 'static,
        R: AsyncBufRead + Unpin + Send + 'static,
    {
        Self {
            transport: TransportKind::Stdio(Box::new(stdio::StdioTransport::from_io(
                writer, reader,
            ))),
            next_id: 1,
            negotiated_protocol: None,
        }
    }

    pub fn transport(&self) -> McpTransport {
        match &self.transport {
            TransportKind::StreamableHttp(_) => McpTransport::StreamableHttp,
            TransportKind::LegacySse(_) => McpTransport::LegacySse,
            TransportKind::Stdio(_) => McpTransport::Stdio,
        }
    }

    pub fn version(&self) -> Option<McpVersion> {
        match &self.transport {
            TransportKind::StreamableHttp(t) => Some(t.configured_version()),
            _ => None,
        }
    }

    pub fn effective_version(&self) -> Option<McpVersion> {
        match &self.transport {
            TransportKind::StreamableHttp(t) => t.effective_version(),
            _ => None,
        }
    }

    pub fn negotiated_protocol(&self) -> Option<&str> {
        self.negotiated_protocol
            .as_deref()
            .or_else(|| match &self.transport {
                TransportKind::StreamableHttp(t) => t.negotiated_protocol(),
                TransportKind::LegacySse(t) => t.negotiated_protocol(),
                TransportKind::Stdio(t) => t.negotiated_protocol(),
            })
    }

    pub fn stderr_snapshot(&self) -> String {
        match &self.transport {
            TransportKind::Stdio(t) => t.stderr_snapshot(),
            _ => String::new(),
        }
    }

    /// Performs protocol handshake / transport setup and returns the server's `serverInfo` if any.
    pub async fn initialize(&mut self) -> Result<Option<Value>, McpError> {
        let id = self.take_id();
        let (info, protocol) = match &mut self.transport {
            TransportKind::StreamableHttp(t) => t.initialize(id).await?,
            TransportKind::LegacySse(t) => t.initialize(id).await?,
            TransportKind::Stdio(t) => t.initialize(id).await?,
        };
        self.negotiated_protocol = protocol;
        Ok(info)
    }

    /// Closes the underlying session or subprocess cleanly.
    pub async fn close(&mut self) {
        match &mut self.transport {
            TransportKind::StreamableHttp(t) => t.close().await,
            TransportKind::LegacySse(t) => t.close().await,
            TransportKind::Stdio(t) => t.close().await,
        }
    }

    fn take_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    /// Sends a JSON-RPC request and returns the result outcome.
    pub async fn request(
        &mut self,
        method: &str,
        params: Value,
        name: Option<&str>,
    ) -> Result<McpOutcome, McpError> {
        self.request_traced(method, params, name)
            .await
            .map_err(|e| e.error)
    }

    /// Like [`McpClient::request`], preserving raw JSON-RPC request/response envelopes on failure.
    pub async fn request_traced(
        &mut self,
        method: &str,
        params: Value,
        name: Option<&str>,
    ) -> Result<McpOutcome, Box<McpCallError>> {
        let id = self.take_id();
        match &mut self.transport {
            TransportKind::StreamableHttp(t) => t.request_traced(id, method, params, name).await,
            TransportKind::LegacySse(t) => t.request_traced(id, method, params).await,
            TransportKind::Stdio(t) => t.request_traced(id, method, params).await,
        }
    }

    /// Cursor-paginated list helper (`key` is the array field name in the result object).
    async fn list_all(&mut self, method: &str, key: &str) -> Result<Vec<Value>, McpError> {
        let mut items = Vec::new();
        let mut cursor: Option<String> = None;
        for _ in 0..MAX_PAGES {
            let params = match &cursor {
                Some(c) => json!({"cursor": c}),
                None => json!({}),
            };
            let out = self.request(method, params, None).await?;
            if let Some(page) = out.result[key].as_array() {
                items.extend(page.iter().cloned());
            }
            match out.result["nextCursor"].as_str() {
                Some(next) if !next.is_empty() && cursor.as_deref() != Some(next) => {
                    cursor = Some(next.to_string());
                }
                _ => break,
            }
        }
        Ok(items)
    }

    pub async fn list_tools(&mut self) -> Result<Vec<McpTool>, McpError> {
        Ok(self
            .list_all("tools/list", "tools")
            .await?
            .into_iter()
            .map(|t| McpTool {
                name: str_field(&t, "name"),
                description: str_field(&t, "description"),
                input_schema: t.get("inputSchema").cloned().unwrap_or(Value::Null),
            })
            .collect())
    }

    pub async fn list_resources(&mut self) -> Result<Vec<McpResource>, McpError> {
        Ok(self
            .list_all("resources/list", "resources")
            .await?
            .into_iter()
            .map(|r| McpResource {
                uri: str_field(&r, "uri"),
                name: str_field(&r, "name"),
                description: str_field(&r, "description"),
                mime_type: str_field(&r, "mimeType"),
            })
            .collect())
    }

    pub async fn list_prompts(&mut self) -> Result<Vec<McpPrompt>, McpError> {
        Ok(self
            .list_all("prompts/list", "prompts")
            .await?
            .into_iter()
            .map(|p| McpPrompt {
                name: str_field(&p, "name"),
                description: str_field(&p, "description"),
                arguments: p["arguments"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|a| McpPromptArg {
                        name: str_field(a, "name"),
                        description: str_field(a, "description"),
                        required: a["required"].as_bool().unwrap_or(false),
                    })
                    .collect(),
            })
            .collect())
    }

    pub async fn call_tool(
        &mut self,
        name: &str,
        arguments: Value,
    ) -> Result<McpOutcome, McpError> {
        self.call_tool_traced(name, arguments)
            .await
            .map_err(|e| e.error)
    }

    pub async fn call_tool_traced(
        &mut self,
        name: &str,
        arguments: Value,
    ) -> Result<McpOutcome, Box<McpCallError>> {
        self.request_traced(
            "tools/call",
            json!({"name": name, "arguments": arguments}),
            Some(name),
        )
        .await
    }

    pub async fn read_resource(&mut self, uri: &str) -> Result<McpOutcome, McpError> {
        self.read_resource_traced(uri).await.map_err(|e| e.error)
    }

    pub async fn read_resource_traced(
        &mut self,
        uri: &str,
    ) -> Result<McpOutcome, Box<McpCallError>> {
        self.request_traced("resources/read", json!({"uri": uri}), Some(uri))
            .await
    }

    pub async fn get_prompt(
        &mut self,
        name: &str,
        arguments: Vec<(String, String)>,
    ) -> Result<McpOutcome, McpError> {
        self.get_prompt_traced(name, arguments)
            .await
            .map_err(|e| e.error)
    }

    pub async fn get_prompt_traced(
        &mut self,
        name: &str,
        arguments: Vec<(String, String)>,
    ) -> Result<McpOutcome, Box<McpCallError>> {
        let args: serde_json::Map<String, Value> = arguments
            .into_iter()
            .map(|(k, v)| (k, Value::String(v)))
            .collect();
        self.request_traced(
            "prompts/get",
            json!({"name": name, "arguments": args}),
            Some(name),
        )
        .await
    }
}

fn parse_http_url(endpoint: &str) -> Result<url::Url, McpError> {
    let url = url::Url::parse(endpoint.trim())
        .map_err(|e| McpError::InvalidUrl(format!("{endpoint}: {e}")))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(McpError::InvalidUrl(endpoint.to_string()));
    }
    Ok(url)
}

fn select_http_client(
    set: Option<&crate::client_cert::ClientSet>,
    url: &url::Url,
) -> Result<reqwest::Client, McpError> {
    match set {
        Some(set) => {
            let clients = set
                .select(url)
                .map_err(|e| McpError::Transport(e.to_string()))?;
            Ok(reqwest::Client::clone(
                &clients.get(crate::model::HttpVersionPref::Auto),
            ))
        }
        None => Ok(reqwest::Client::new()),
    }
}

pub(crate) fn client_info() -> Value {
    json!({"name": "GetCat", "version": env!("CARGO_PKG_VERSION")})
}

pub(crate) fn rpc_error(err: &Value) -> McpError {
    McpError::Rpc {
        code: err["code"].as_i64().unwrap_or(0),
        message: err["message"].as_str().unwrap_or("").to_string(),
    }
}

pub(crate) fn http_error(status: u16, bytes: &[u8]) -> McpError {
    let shown = &bytes[..bytes.len().min(ERROR_BODY_LIMIT)];
    McpError::Http {
        status,
        body: String::from_utf8_lossy(shown).into_owned(),
    }
}

pub(crate) fn is_matching_response(msg: &Value, id: u64) -> bool {
    msg.get("id").and_then(Value::as_u64) == Some(id)
        && (msg.get("result").is_some() || msg.get("error").is_some())
}

pub(crate) fn is_notification(msg: &Value) -> bool {
    msg.get("method").is_some() && msg.get("id").is_none()
}

pub(crate) fn build_request_body(
    id: u64,
    method: &str,
    params: Value,
    stateless_meta: bool,
) -> Result<Value, McpError> {
    let mut params = match params {
        Value::Object(map) => map,
        Value::Null => serde_json::Map::new(),
        other => {
            return Err(McpError::InvalidResponse(format!(
                "params must be an object, got {other}"
            )));
        }
    };
    if stateless_meta {
        params.insert(
            "_meta".into(),
            json!({
                "io.modelcontextprotocol/protocolVersion": STATELESS_VERSION,
                "io.modelcontextprotocol/clientInfo": client_info(),
                "io.modelcontextprotocol/clientCapabilities": {},
            }),
        );
    }
    Ok(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))
}

/// Extracts the result matching `id`; converts a JSON-RPC error object to [`McpError::Rpc`].
pub(crate) fn extract_result(messages: Vec<Value>, id: u64) -> Result<Value, McpError> {
    let msg = messages
        .into_iter()
        .find(|m| m.get("id").and_then(Value::as_u64) == Some(id))
        .ok_or_else(|| McpError::InvalidResponse(format!("no response with id {id}")))?;
    if let Some(err) = msg.get("error") {
        return Err(rpc_error(err));
    }
    msg.get("result")
        .cloned()
        .ok_or_else(|| McpError::InvalidResponse("response has neither result nor error".into()))
}

/// Where and how to connect an MCP client, derived from a (merged, variable-resolved) draft.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum McpTarget {
    StreamableHttp {
        url: String,
        headers: Vec<(String, String)>,
        version: McpVersion,
    },
    LegacySse {
        url: String,
        headers: Vec<(String, String)>,
    },
    Stdio {
        command: String,
        args: Vec<String>,
        cwd: Option<String>,
        env: Vec<(String, String)>,
        inherit_env: bool,
    },
}

impl McpTarget {
    pub fn transport(&self) -> McpTransport {
        match self {
            McpTarget::StreamableHttp { .. } => McpTransport::StreamableHttp,
            McpTarget::LegacySse { .. } => McpTransport::LegacySse,
            McpTarget::Stdio { .. } => McpTransport::Stdio,
        }
    }
}

/// Builds the MCP target from a merged, variable-resolved draft.
/// HTTP transports apply query/path params, headers, and auth following HTTP rules while ignoring
/// body and content headers; Stdio bypasses HTTP URL validation.
pub fn target_from_draft(
    draft: &crate::model::RequestDraft,
) -> Result<McpTarget, crate::http::RequestError> {
    match draft.mcp.transport {
        McpTransport::StreamableHttp => {
            let (url, headers) = prepare_http_target(draft, crate::model::Method::Post)?;
            Ok(McpTarget::StreamableHttp {
                url,
                headers,
                version: draft.mcp.version,
            })
        }
        McpTransport::LegacySse => {
            let (url, headers) = prepare_http_target(draft, crate::model::Method::Get)?;
            Ok(McpTarget::LegacySse { url, headers })
        }
        McpTransport::Stdio => {
            let (command, args) =
                config::resolve_stdio_command(&draft.mcp.stdio.command, &draft.mcp.stdio.args);
            let cwd = {
                let t = draft.mcp.stdio.cwd.trim();
                (!t.is_empty()).then(|| t.to_string())
            };
            let env = draft
                .mcp
                .stdio
                .env
                .iter()
                .filter(|kv| kv.enabled && !kv.key.trim().is_empty())
                .map(|kv| (kv.key.trim().to_string(), kv.value.clone()))
                .collect();
            Ok(McpTarget::Stdio {
                command,
                args,
                cwd,
                env,
                inherit_env: draft.mcp.stdio.inherit_env,
            })
        }
    }
}

fn prepare_http_target(
    draft: &crate::model::RequestDraft,
    method: crate::model::Method,
) -> Result<(String, Vec<(String, String)>), crate::http::RequestError> {
    let mut draft = draft.clone();
    draft.method = method;
    draft.body = crate::model::BodyKind::None;
    let prepared = crate::http::prepare(&draft)?;
    let headers = prepared
        .headers
        .into_iter()
        .filter(|(k, _)| {
            !k.eq_ignore_ascii_case("content-type") && !k.eq_ignore_ascii_case("content-length")
        })
        .collect();
    Ok((prepared.url.to_string(), headers))
}

#[cfg(test)]
mod tests;
