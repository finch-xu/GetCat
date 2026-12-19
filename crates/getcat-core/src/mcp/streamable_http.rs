//! Streamable HTTP MCP transport (`Auto`, `Session2025`, `Stateless2026`).

use std::time::{Duration, Instant};

use futures::StreamExt;
use serde_json::{Value, json};

use super::{
    ACCEPT, McpCallError, McpError, McpOutcome, McpVersion, SESSION_VERSION, STATELESS_VERSION,
    build_request_body, client_info, extract_result, http_error, is_matching_response,
    is_notification, rpc_error,
};

struct Session {
    id: Option<String>,
    protocol_version: String,
}

pub struct StreamableHttpTransport {
    http: reqwest::Client,
    endpoint: String,
    headers: Vec<(String, String)>,
    configured_version: McpVersion,
    effective_version: Option<McpVersion>,
    session: Option<Session>,
}

impl StreamableHttpTransport {
    pub fn new(
        http: reqwest::Client,
        endpoint: impl Into<String>,
        headers: Vec<(String, String)>,
        version: McpVersion,
    ) -> Self {
        let effective_version = match version {
            McpVersion::Stateless2026 => Some(McpVersion::Stateless2026),
            McpVersion::Session2025 | McpVersion::Auto => None,
        };
        Self {
            http,
            endpoint: endpoint.into(),
            headers,
            configured_version: version,
            effective_version,
            session: None,
        }
    }

    pub fn configured_version(&self) -> McpVersion {
        self.configured_version
    }

    pub fn effective_version(&self) -> Option<McpVersion> {
        self.effective_version
    }

    pub fn negotiated_protocol(&self) -> Option<&str> {
        if let Some(session) = &self.session {
            return Some(session.protocol_version.as_str());
        }
        match self.effective_version {
            Some(McpVersion::Stateless2026) => Some(STATELESS_VERSION),
            _ => None,
        }
    }

    /// Runs the handshake (if session mode or `Auto`) and returns `(serverInfo, negotiated_protocol)`.
    pub async fn initialize(
        &mut self,
        init_id: u64,
    ) -> Result<(Option<Value>, Option<String>), McpError> {
        if self.configured_version == McpVersion::Stateless2026 {
            self.effective_version = Some(McpVersion::Stateless2026);
            self.session = None;
            return Ok((None, Some(STATELESS_VERSION.to_string())));
        }

        self.session = None;
        let body = json!({
            "jsonrpc": "2.0",
            "id": init_id,
            "method": "initialize",
            "params": {
                "protocolVersion": SESSION_VERSION,
                "capabilities": {},
                "clientInfo": client_info(),
            }
        });

        let attempt: Result<(Value, Option<String>), McpError> = async {
            let (resp, session_id) = self
                .post(&body, "initialize", None, true, McpVersion::Session2025)
                .await?;
            let outcome = resp.ok_or_else(|| McpError::InvalidResponse("empty response".into()))?;
            let result = extract_result(outcome, init_id)?;
            Ok((result, session_id))
        }
        .await;

        match attempt {
            Ok((result, session_id)) => {
                let negotiated = result["protocolVersion"]
                    .as_str()
                    .unwrap_or(SESSION_VERSION)
                    .to_string();
                self.session = Some(Session {
                    id: session_id,
                    protocol_version: negotiated.clone(),
                });
                self.effective_version = Some(McpVersion::Session2025);
                let note = json!({"jsonrpc": "2.0", "method": "notifications/initialized"});
                self.post(
                    &note,
                    "notifications/initialized",
                    None,
                    false,
                    McpVersion::Session2025,
                )
                .await?;
                Ok((result.get("serverInfo").cloned(), Some(negotiated)))
            }
            Err(err)
                if self.configured_version == McpVersion::Auto
                    && should_fallback_to_stateless(&err) =>
            {
                self.session = None;
                self.effective_version = Some(McpVersion::Stateless2026);
                Ok((None, Some(STATELESS_VERSION.to_string())))
            }
            Err(err) => Err(err),
        }
    }

    pub async fn request_traced(
        &mut self,
        id: u64,
        method: &str,
        params: Value,
        name: Option<&str>,
    ) -> Result<McpOutcome, Box<McpCallError>> {
        let active = match self.effective_version {
            Some(McpVersion::Stateless2026) => McpVersion::Stateless2026,
            Some(McpVersion::Session2025) if self.session.is_some() => McpVersion::Session2025,
            _ => {
                return Err(Box::new(McpCallError {
                    error: McpError::NotInitialized,
                    request: None,
                    response: None,
                }));
            }
        };

        let started = Instant::now();
        let body = build_request_body(id, method, params, active == McpVersion::Stateless2026)
            .map_err(|error| {
                Box::new(McpCallError {
                    error,
                    request: None,
                    response: None,
                })
            })?;

        let (resp, _) = self
            .post_traced(&body, method, name, true, active)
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
            if is_matching_response(&msg, id) {
                matched = Some(msg);
            } else if is_notification(&msg) {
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

    /// Sends a best-effort `DELETE` to release the server-side MCP session.
    pub async fn close(&mut self) {
        let Some(session) = self.session.take() else {
            return;
        };
        let Some(id) = session.id else {
            return;
        };
        let mut req = self.http.delete(&self.endpoint);
        for (k, v) in &self.headers {
            if is_managed_header(k) {
                continue;
            }
            req = req.header(k.as_str(), v.as_str());
        }
        let _ = req
            .header("MCP-Protocol-Version", session.protocol_version.as_str())
            .header("Mcp-Session-Id", id.as_str())
            .timeout(Duration::from_secs(2))
            .send()
            .await;
    }

    async fn post(
        &self,
        body: &Value,
        method: &str,
        name: Option<&str>,
        expect_body: bool,
        mode: McpVersion,
    ) -> Result<(Option<Vec<Value>>, Option<String>), McpError> {
        self.post_traced(body, method, name, expect_body, mode)
            .await
            .map_err(|(e, _)| e)
    }

    /// POSTs a JSON-RPC payload. Accepts 202/empty body when `expect_body` is false.
    /// Reads `text/event-stream` responses incrementally until the matching response `id` arrives.
    async fn post_traced(
        &self,
        body: &Value,
        method: &str,
        name: Option<&str>,
        expect_body: bool,
        mode: McpVersion,
    ) -> Result<(Option<Vec<Value>>, Option<String>), (McpError, Option<Value>)> {
        let mut req = self.http.post(&self.endpoint);
        for (k, v) in &self.headers {
            if is_managed_header(k) {
                continue;
            }
            req = req.header(k.as_str(), v.as_str());
        }
        req = req
            .header("Content-Type", "application/json")
            .header("Accept", ACCEPT);

        match mode {
            McpVersion::Stateless2026 => {
                req = req
                    .header("MCP-Protocol-Version", STATELESS_VERSION)
                    .header("Mcp-Method", method);
                if let Some(name) = name {
                    req = req.header("Mcp-Name", name);
                }
            }
            McpVersion::Session2025 | McpVersion::Auto => {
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

        if is_sse && (200..300).contains(&status) {
            if !expect_body {
                return Ok((None, session_id));
            }
            let expected_id = body.get("id").and_then(Value::as_u64);
            let mut stream = resp.bytes_stream();
            let mut parser = crate::sse::SseParser::new();
            let mut messages = Vec::new();
            while let Some(chunk) = stream.next().await {
                let chunk = chunk.map_err(|e| (McpError::Transport(e.to_string()), None))?;
                for ev in parser.push(&chunk) {
                    if let Ok(val) = serde_json::from_str::<Value>(&ev.data) {
                        let done = expected_id.is_some_and(|id| is_matching_response(&val, id));
                        messages.push(val);
                        if done {
                            return Ok((Some(messages), session_id));
                        }
                    }
                }
            }
            if let Some(ev) = parser.finish()
                && let Ok(val) = serde_json::from_str::<Value>(&ev.data)
            {
                messages.push(val);
            }
            return Ok((Some(messages), session_id));
        }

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
}

fn is_managed_header(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "content-type"
            | "accept"
            | "mcp-protocol-version"
            | "mcp-method"
            | "mcp-name"
            | "mcp-session-id"
    )
}

fn should_fallback_to_stateless(err: &McpError) -> bool {
    match err {
        McpError::Rpc { code, .. } => matches!(*code, -32601 | -32020 | -32600),
        McpError::Http { status, .. } => matches!(*status, 400 | 404 | 405 | 422),
        _ => false,
    }
}
