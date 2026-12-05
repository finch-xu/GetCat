//! MCP（Model Context Protocol）客户端，Streamable HTTP 传输。
//!
//! 两个协议时代：
//! - 2026-07-28 无状态：不握手；每个请求的 `params._meta` 带版本与客户端信息，
//!   并用 `MCP-Protocol-Version` / `Mcp-Method` / `Mcp-Name` 三个头镜像 body（服务器会校验一致）。
//! - 2025-06-18 会话式：`initialize` → 记下响应头 `Mcp-Session-Id` → `notifications/initialized`，
//!   之后每个请求带会话头与协商出的版本头。
//!
//! 服务器可以逐请求选择回单个 JSON 或 SSE 流；SSE 时收集流里的通知，取与请求 id 匹配的那条结果。

pub mod schema;

use std::time::Instant;

use serde_json::{Value, json};

/// 调用参数 / 结果的 JSON 值（app 不直接依赖 serde_json）
pub use serde_json::Value as JsonValue;

pub const STATELESS_VERSION: &str = "2026-07-28";
pub const SESSION_VERSION: &str = "2025-06-18";
const ACCEPT: &str = "application/json, text/event-stream";
/// 列表分页的最多页数（防止服务器返回循环游标时死循环）
const MAX_PAGES: usize = 50;
/// 非 JSON 错误响应在报错里保留的字节数
const ERROR_BODY_LIMIT: usize = 2048;

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, Default, serde::Serialize, serde::Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum McpVersion {
    #[default]
    Stateless2026,
    Session2025,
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

/// 一次调用的结果：`result` 原样保留，`notifications` 是 SSE 流里随结果一起到达的通知；
/// `request` 与 `response` 保留完整 JSON-RPC 2.0 原始请求/响应体，供协议调试展示。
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
    /// 结果里的文本块：工具的 `content[].text`、资源的 `contents[].text`、提示的 `messages[].content.text`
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

    /// 工具结果自报错误（`isError: true`）：调用成功但工具执行失败
    pub fn is_tool_error(&self) -> bool {
        self.result["isError"].as_bool().unwrap_or(false)
    }
}

pub struct McpClient {
    http: reqwest::Client,
    endpoint: String,
    headers: Vec<(String, String)>,
    version: McpVersion,
    session: Option<Session>,
    next_id: u64,
}

struct Session {
    id: Option<String>,
    protocol_version: String,
}

fn str_field(v: &Value, key: &str) -> String {
    v[key].as_str().unwrap_or("").to_string()
}

impl McpClient {
    /// `headers` 是用户配置的额外头（鉴权等）；协议相关的头由客户端自己加，同名时以协议为准。
    pub fn new(
        http: reqwest::Client,
        endpoint: impl Into<String>,
        headers: Vec<(String, String)>,
        version: McpVersion,
    ) -> Self {
        Self {
            http,
            endpoint: endpoint.into(),
            headers,
            version,
            session: None,
            next_id: 1,
        }
    }

    /// 从设置建好的 client 组里按主机挑一个（代理、客户端证书与普通请求一致）
    pub fn from_set(
        set: &crate::client_cert::ClientSet,
        endpoint: &str,
        headers: Vec<(String, String)>,
        version: McpVersion,
    ) -> Result<Self, McpError> {
        let url = url::Url::parse(endpoint.trim())
            .map_err(|e| McpError::InvalidUrl(format!("{endpoint}: {e}")))?;
        if !matches!(url.scheme(), "http" | "https") {
            return Err(McpError::InvalidUrl(endpoint.to_string()));
        }
        let clients = set
            .select(&url)
            .map_err(|e| McpError::Transport(e.to_string()))?;
        // MCP 是辅助请求，不需要追踪包装之外的东西：直接用里面的 reqwest client
        let http = reqwest::Client::clone(&clients.get(crate::model::HttpVersionPref::Auto));
        Ok(Self::new(http, url.to_string(), headers, version))
    }

    pub fn version(&self) -> McpVersion {
        self.version
    }

    /// 无状态版什么都不做，返回 None；会话版握手并返回服务器的 `serverInfo`。
    pub async fn initialize(&mut self) -> Result<Option<Value>, McpError> {
        if self.version == McpVersion::Stateless2026 {
            return Ok(None);
        }
        self.session = None;
        let id = self.take_id();
        let body = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "initialize",
            "params": {
                "protocolVersion": SESSION_VERSION,
                "capabilities": {},
                "clientInfo": client_info(),
            }
        });
        let (resp, session_id) = self.post(&body, "initialize", None, true).await?;
        let outcome = resp.ok_or_else(|| McpError::InvalidResponse("empty response".into()))?;
        let result = extract_result(outcome, id)?;
        let negotiated = result["protocolVersion"]
            .as_str()
            .unwrap_or(SESSION_VERSION)
            .to_string();
        self.session = Some(Session {
            id: session_id,
            protocol_version: negotiated,
        });
        let note = json!({"jsonrpc": "2.0", "method": "notifications/initialized"});
        self.post(&note, "notifications/initialized", None, false)
            .await?;
        Ok(result.get("serverInfo").cloned())
    }

    fn take_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    /// 发一个 JSON-RPC 请求并等到结果。`name` 用于无状态版的 `Mcp-Name` 头。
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

    /// Like [`McpClient::request`], but preserves the raw JSON-RPC request/response envelopes
    /// on failure as well as success.
    pub async fn request_traced(
        &mut self,
        method: &str,
        params: Value,
        name: Option<&str>,
    ) -> Result<McpOutcome, Box<McpCallError>> {
        if self.version == McpVersion::Session2025 && self.session.is_none() {
            return Err(Box::new(McpCallError {
                error: McpError::NotInitialized,
                request: None,
                response: None,
            }));
        }
        let started = Instant::now();
        let id = self.take_id();
        let mut params = match params {
            Value::Object(map) => map,
            Value::Null => serde_json::Map::new(),
            other => {
                return Err(Box::new(McpCallError {
                    error: McpError::InvalidResponse(format!(
                        "params must be an object, got {other}"
                    )),
                    request: None,
                    response: None,
                }));
            }
        };
        if self.version == McpVersion::Stateless2026 {
            params.insert(
                "_meta".into(),
                json!({
                    "io.modelcontextprotocol/protocolVersion": STATELESS_VERSION,
                    "io.modelcontextprotocol/clientInfo": client_info(),
                    "io.modelcontextprotocol/clientCapabilities": {},
                }),
            );
        }
        let body = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        let (resp, _) =
            self.post_traced(&body, method, name, true)
                .await
                .map_err(|(error, response)| {
                    Box::new(McpCallError {
                        error,
                        request: Some(body.clone()),
                        response,
                    })
                })?;
        let messages = resp.ok_or_else(|| {
            Box::new(McpCallError {
                error: McpError::InvalidResponse("empty response".into()),
                request: Some(body.clone()),
                response: None,
            })
        })?;
        let mut notifications = Vec::new();
        let mut matched = None;
        for msg in messages {
            if msg.get("id").and_then(Value::as_u64) == Some(id)
                && (msg.get("result").is_some() || msg.get("error").is_some())
            {
                matched = Some(msg);
            } else if msg.get("method").is_some() && msg.get("id").is_none() {
                notifications.push(msg);
            }
        }
        let msg = matched.ok_or_else(|| {
            Box::new(McpCallError {
                error: McpError::InvalidResponse(format!("no response with id {id} in the stream")),
                request: Some(body.clone()),
                response: None,
            })
        })?;
        let response = msg.clone();
        let result = extract_result(vec![msg], id).map_err(|error| {
            Box::new(McpCallError {
                error,
                request: Some(body.clone()),
                response: Some(response.clone()),
            })
        })?;
        Ok(McpOutcome {
            result,
            notifications,
            duration_ms: started.elapsed().as_millis() as u64,
            request: body,
            response,
        })
    }

    async fn post(
        &self,
        body: &Value,
        method: &str,
        name: Option<&str>,
        expect_body: bool,
    ) -> Result<(Option<Vec<Value>>, Option<String>), McpError> {
        self.post_traced(body, method, name, expect_body)
            .await
            .map_err(|(e, _)| e)
    }

    /// POST 一条消息。`expect_body` 为 false（通知）时接受 202 空响应。
    /// 返回响应里的 JSON-RPC 消息列表（JSON 时一条，SSE 时按事件顺序）与 `Mcp-Session-Id` 响应头。
    async fn post_traced(
        &self,
        body: &Value,
        method: &str,
        name: Option<&str>,
        expect_body: bool,
    ) -> Result<(Option<Vec<Value>>, Option<String>), (McpError, Option<Value>)> {
        let mut req = self.http.post(&self.endpoint);
        for (k, v) in &self.headers {
            let lower = k.to_ascii_lowercase();
            // 协议头由客户端管理，用户表里的同名头忽略，免得与 body 不一致
            if matches!(
                lower.as_str(),
                "content-type"
                    | "accept"
                    | "mcp-protocol-version"
                    | "mcp-method"
                    | "mcp-name"
                    | "mcp-session-id"
            ) {
                continue;
            }
            req = req.header(k.as_str(), v.as_str());
        }
        req = req
            .header("Content-Type", "application/json")
            .header("Accept", ACCEPT);
        match self.version {
            McpVersion::Stateless2026 => {
                req = req
                    .header("MCP-Protocol-Version", STATELESS_VERSION)
                    .header("Mcp-Method", method);
                if let Some(name) = name {
                    req = req.header("Mcp-Name", name);
                }
            }
            McpVersion::Session2025 => {
                if let Some(session) = &self.session {
                    req = req.header("MCP-Protocol-Version", session.protocol_version.as_str());
                    if let Some(id) = &session.id {
                        req = req.header("Mcp-Session-Id", id.as_str());
                    }
                }
            }
        }
        let resp = req
            .body(body.to_string())
            .send()
            .await
            .map_err(|e| (McpError::Transport(e.to_string()), None))?;
        let status = resp.status().as_u16();
        let session_id = resp
            .headers()
            .get("mcp-session-id")
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        let is_sse = crate::sse::is_sse(
            resp.headers()
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok()),
        );
        let bytes = resp
            .bytes()
            .await
            .map_err(|e| (McpError::Transport(e.to_string()), None))?;
        if !expect_body && (status == 202 || bytes.is_empty()) && (200..300).contains(&status) {
            return Ok((None, session_id));
        }
        let messages = if is_sse {
            crate::sse::parse_all(&bytes)
                .into_iter()
                .filter_map(|ev| serde_json::from_str::<Value>(&ev.data).ok())
                .collect::<Vec<_>>()
        } else {
            match serde_json::from_slice::<Value>(&bytes) {
                Ok(Value::Array(items)) => items,
                Ok(v) => vec![v],
                Err(e) => {
                    if (200..300).contains(&status) {
                        return Err((McpError::InvalidResponse(e.to_string()), None));
                    }
                    return Err((http_error(status, &bytes), None));
                }
            }
        };
        // 非 2xx：带 JSON-RPC 错误的按 RPC 错误报，其余按 HTTP 错误报
        if !(200..300).contains(&status) {
            if let Some(msg) = messages.iter().find(|m| m.get("error").is_some()) {
                return Err((rpc_error(&msg["error"]), Some(msg.clone())));
            }
            return Err((http_error(status, &bytes), None));
        }
        if !expect_body {
            return Ok((None, session_id));
        }
        Ok((Some(messages), session_id))
    }

    /// 列表（自动翻页）：`key` 是结果里的数组字段名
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

fn client_info() -> Value {
    json!({"name": "GetCat", "version": env!("CARGO_PKG_VERSION")})
}

fn rpc_error(err: &Value) -> McpError {
    McpError::Rpc {
        code: err["code"].as_i64().unwrap_or(0),
        message: err["message"].as_str().unwrap_or("").to_string(),
    }
}

fn http_error(status: u16, bytes: &[u8]) -> McpError {
    let shown = &bytes[..bytes.len().min(ERROR_BODY_LIMIT)];
    McpError::Http {
        status,
        body: String::from_utf8_lossy(shown).into_owned(),
    }
}

/// 从消息里取与 `id` 匹配的结果；错误对象转成 `McpError::Rpc`
fn extract_result(messages: Vec<Value>, id: u64) -> Result<Value, McpError> {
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
pub struct McpTarget {
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub version: McpVersion,
}

/// Builds the MCP target the same way an HTTP send would: query and path params, headers and
/// auth headers follow the HTTP rules, while the body is ignored. Content headers are dropped
/// because [`McpClient`] sets its own for every JSON-RPC call.
pub fn target_from_draft(
    draft: &crate::model::RequestDraft,
) -> Result<McpTarget, crate::http::RequestError> {
    let mut draft = draft.clone();
    draft.method = crate::model::Method::Post;
    draft.body = crate::model::BodyKind::None;
    let prepared = crate::http::prepare(&draft)?;
    let headers = prepared
        .headers
        .into_iter()
        .filter(|(k, _)| {
            !k.eq_ignore_ascii_case("content-type") && !k.eq_ignore_ascii_case("content-length")
        })
        .collect();
    Ok(McpTarget {
        url: prepared.url.to_string(),
        headers,
        version: draft.mcp.version,
    })
}

#[cfg(test)]
mod tests;
