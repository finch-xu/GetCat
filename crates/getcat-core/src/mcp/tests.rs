use super::schema::{FieldKind, build_arguments, form_fields};
use super::*;
use serde_json::json;
use wiremock::matchers::{body_partial_json, header, headers, method, path};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

fn client(server: &MockServer, version: McpVersion) -> McpClient {
    McpClient::new(
        reqwest::Client::new(),
        format!("{}/mcp", server.uri()),
        vec![("Authorization".into(), "Bearer k".into())],
        version,
    )
}

fn rpc_result(result: serde_json::Value) -> impl Fn(&Request) -> ResponseTemplate {
    move |req: &Request| {
        let body: serde_json::Value = serde_json::from_slice(&req.body).unwrap();
        ResponseTemplate::new(200).set_body_json(json!({
            "jsonrpc": "2.0", "id": body["id"], "result": result.clone()
        }))
    }
}

#[tokio::test]
async fn stateless_list_and_call_send_mirrored_headers() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/mcp"))
        .and(header("MCP-Protocol-Version", STATELESS_VERSION))
        .and(header("Mcp-Method", "tools/list"))
        .and(header("Authorization", "Bearer k"))
        .and(headers(
            "Accept",
            vec!["application/json", "text/event-stream"],
        ))
        .and(body_partial_json(json!({
            "method": "tools/list",
            "params": {"_meta": {"io.modelcontextprotocol/protocolVersion": STATELESS_VERSION}}
        })))
        .respond_with(rpc_result(json!({"tools": [{
            "name": "echo", "description": "Echo",
            "inputSchema": {"type": "object", "properties": {"text": {"type": "string"}}}
        }]})))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(header("Mcp-Method", "tools/call"))
        .and(header("Mcp-Name", "echo"))
        .and(body_partial_json(json!({
            "method": "tools/call",
            "params": {"name": "echo", "arguments": {"text": "hi"}}
        })))
        .respond_with(rpc_result(
            json!({"content": [{"type": "text", "text": "hi"}]}),
        ))
        .expect(1)
        .mount(&server)
        .await;

    let mut c = client(&server, McpVersion::Stateless2026);
    c.initialize().await.unwrap();
    let tools = c.list_tools().await.unwrap();
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0].name, "echo");
    assert_eq!(tools[0].description, "Echo");
    let out = c.call_tool("echo", json!({"text": "hi"})).await.unwrap();
    assert_eq!(out.result["content"][0]["text"], "hi");
    assert_eq!(out.texts(), vec!["hi".to_string()]);
}

#[tokio::test]
async fn session_initialize_then_list() {
    let server = MockServer::start().await;
    Mock::given(body_partial_json(json!({"method": "initialize"})))
        .respond_with(|req: &Request| {
            let body: serde_json::Value = serde_json::from_slice(&req.body).unwrap();
            assert!(req.headers.get("Mcp-Session-Id").is_none());
            ResponseTemplate::new(200)
                .insert_header("Mcp-Session-Id", "sess-1")
                .set_body_json(json!({"jsonrpc": "2.0", "id": body["id"], "result": {
                    "protocolVersion": "2025-06-18",
                    "capabilities": {"tools": {}},
                    "serverInfo": {"name": "Test", "version": "1"}
                }}))
        })
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(body_partial_json(
        json!({"method": "notifications/initialized"}),
    ))
    .and(header("Mcp-Session-Id", "sess-1"))
    .and(header("MCP-Protocol-Version", "2025-06-18"))
    .respond_with(ResponseTemplate::new(202))
    .expect(1)
    .mount(&server)
    .await;
    Mock::given(body_partial_json(json!({"method": "tools/list"})))
        .and(header("Mcp-Session-Id", "sess-1"))
        .respond_with(rpc_result(
            json!({"tools": [{"name": "a"}], "nextCursor": "p2"}),
        ))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(body_partial_json(
        json!({"method": "tools/list", "params": {"cursor": "p2"}}),
    ))
    .and(header("Mcp-Session-Id", "sess-1"))
    .respond_with(rpc_result(json!({"tools": [{"name": "b"}]})))
    .with_priority(1)
    .mount(&server)
    .await;

    let mut c = client(&server, McpVersion::Session2025);
    let info = c.initialize().await.unwrap();
    assert_eq!(info.unwrap()["name"], "Test");
    let tools = c.list_tools().await.unwrap();
    let names: Vec<_> = tools.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(names, ["a", "b"]);
}

#[tokio::test]
async fn session_requests_before_initialize_are_rejected() {
    let server = MockServer::start().await;
    let mut c = client(&server, McpVersion::Session2025);
    assert!(matches!(
        c.list_tools().await,
        Err(McpError::NotInitialized)
    ));
}

#[tokio::test]
async fn sse_response_collects_notifications() {
    let server = MockServer::start().await;
    Mock::given(body_partial_json(json!({"method": "tools/call"})))
        .respond_with(|req: &Request| {
            let body: serde_json::Value = serde_json::from_slice(&req.body).unwrap();
            let id = body["id"].clone();
            let sse = format!(
                "event: message\ndata: {}\n\nevent: message\ndata: {}\n\nevent: message\ndata: {}\n\n",
                json!({"jsonrpc": "2.0", "method": "notifications/progress", "params": {"progress": 1}}),
                json!({"jsonrpc": "2.0", "id": 999, "result": {}}),
                json!({"jsonrpc": "2.0", "id": id, "result": {"content": [{"type": "text", "text": "done"}]}}),
            );
            ResponseTemplate::new(200).set_body_raw(sse, "text/event-stream")
        })
        .mount(&server)
        .await;
    let mut c = client(&server, McpVersion::Stateless2026);
    let out = c.call_tool("slow", json!({})).await.unwrap();
    assert_eq!(out.texts(), vec!["done".to_string()]);
    assert_eq!(out.notifications.len(), 1);
    assert_eq!(out.notifications[0]["method"], "notifications/progress");
}

#[tokio::test]
async fn rpc_error_is_reported() {
    let server = MockServer::start().await;
    Mock::given(body_partial_json(json!({"method": "tools/list"})))
        .respond_with(|req: &Request| {
            let body: serde_json::Value = serde_json::from_slice(&req.body).unwrap();
            ResponseTemplate::new(404).set_body_json(json!({
                "jsonrpc": "2.0", "id": body["id"],
                "error": {"code": -32601, "message": "nope"}
            }))
        })
        .mount(&server)
        .await;
    Mock::given(body_partial_json(json!({"method": "resources/list"})))
        .respond_with(ResponseTemplate::new(502).set_body_string("<html>bad gateway</html>"))
        .mount(&server)
        .await;
    Mock::given(body_partial_json(json!({"method": "prompts/list"})))
        .respond_with(ResponseTemplate::new(200).set_body_string("not json"))
        .mount(&server)
        .await;
    let mut c = client(&server, McpVersion::Stateless2026);
    match c.list_tools().await {
        Err(McpError::Rpc { code, message }) => {
            assert_eq!(code, -32601);
            assert_eq!(message, "nope");
        }
        other => panic!("{other:?}"),
    }
    match c.list_resources().await {
        Err(McpError::Http { status, body }) => {
            assert_eq!(status, 502);
            assert!(body.contains("bad gateway"));
        }
        other => panic!("{other:?}"),
    }
    assert!(matches!(
        c.list_prompts().await,
        Err(McpError::InvalidResponse(_))
    ));
}

#[tokio::test]
async fn resources_and_prompts_are_listed_and_fetched() {
    let server = MockServer::start().await;
    Mock::given(body_partial_json(json!({"method": "resources/list"})))
        .respond_with(rpc_result(json!({"resources": [
            {"uri": "file:///a.txt", "name": "a", "mimeType": "text/plain"}
        ]})))
        .mount(&server)
        .await;
    Mock::given(body_partial_json(
        json!({"method": "resources/read", "params": {"uri": "file:///a.txt"}}),
    ))
    .and(header("Mcp-Name", "file:///a.txt"))
    .respond_with(rpc_result(
        json!({"contents": [{"uri": "file:///a.txt", "text": "body"}]}),
    ))
    .mount(&server)
    .await;
    Mock::given(body_partial_json(json!({"method": "prompts/list"})))
        .respond_with(rpc_result(json!({"prompts": [
            {"name": "greet", "arguments": [{"name": "who", "required": true}]}
        ]})))
        .mount(&server)
        .await;
    Mock::given(body_partial_json(
        json!({"method": "prompts/get", "params": {"name": "greet", "arguments": {"who": "cat"}}}),
    ))
    .and(header("Mcp-Name", "greet"))
    .respond_with(rpc_result(json!({"messages": [
        {"role": "user", "content": {"type": "text", "text": "hi cat"}}
    ]})))
    .mount(&server)
    .await;
    let mut c = client(&server, McpVersion::Stateless2026);
    let res = c.list_resources().await.unwrap();
    assert_eq!(res[0].uri, "file:///a.txt");
    assert_eq!(res[0].mime_type, "text/plain");
    let read = c.read_resource("file:///a.txt").await.unwrap();
    assert_eq!(read.texts(), vec!["body".to_string()]);
    let prompts = c.list_prompts().await.unwrap();
    assert_eq!(prompts[0].arguments[0].name, "who");
    assert!(prompts[0].arguments[0].required);
    let got = c
        .get_prompt("greet", vec![("who".into(), "cat".into())])
        .await
        .unwrap();
    assert_eq!(got.texts(), vec!["hi cat".to_string()]);
}

#[test]
fn schema_to_form_fields() {
    let schema = json!({
        "type": "object",
        "properties": {
            "text": {"type": "string", "description": "What to say"},
            "count": {"type": "integer"},
            "ratio": {"type": "number"},
            "loud": {"type": "boolean"},
            "mode": {"type": "string", "enum": ["a", "b"]},
            "opts": {"type": "object"},
            "tags": {"type": "array", "items": {"type": "string"}},
            "nullable": {"type": ["string", "null"]}
        },
        "required": ["text", "count"]
    });
    let fields = form_fields(&schema);
    let by = |n: &str| fields.iter().find(|f| f.name == n).unwrap();
    assert_eq!(by("text").kind, FieldKind::String);
    assert!(by("text").required);
    assert_eq!(by("text").description, "What to say");
    assert_eq!(by("count").kind, FieldKind::Integer);
    assert!(by("count").required);
    assert_eq!(by("ratio").kind, FieldKind::Number);
    assert_eq!(by("loud").kind, FieldKind::Boolean);
    assert_eq!(
        by("mode").kind,
        FieldKind::Enum(vec![json!("a"), json!("b")])
    );
    assert_eq!(by("opts").kind, FieldKind::Json);
    assert_eq!(by("tags").kind, FieldKind::Json);
    assert_eq!(by("nullable").kind, FieldKind::String);
    // 必填在前，其余保持 schema 顺序无关紧要，但顺序稳定（按名字）
    assert_eq!(fields[0].name, "count");
    assert_eq!(fields[1].name, "text");
    // 没有 properties 的 schema 没有字段
    assert!(form_fields(&json!({"type": "object"})).is_empty());
    assert!(form_fields(&json!(null)).is_empty());
}

#[test]
fn build_arguments_validates_types() {
    let schema = json!({
        "type": "object",
        "properties": {
            "text": {"type": "string"},
            "count": {"type": "integer"},
            "ratio": {"type": "number"},
            "loud": {"type": "boolean"},
            "mode": {"enum": ["a", 2]},
            "opts": {"type": "object"}
        },
        "required": ["text"]
    });
    let fields = form_fields(&schema);
    let vals = |pairs: &[(&str, &str)]| -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    };
    let args = build_arguments(
        &fields,
        &vals(&[
            ("text", "hi"),
            ("count", "3"),
            ("ratio", "0.5"),
            ("loud", "true"),
            ("mode", "2"),
            ("opts", r#"{"x":1}"#),
        ]),
    )
    .unwrap();
    assert_eq!(
        args,
        json!({"text": "hi", "count": 3, "ratio": 0.5, "loud": true, "mode": 2, "opts": {"x": 1}})
    );
    // 可选字段留空就不传
    let args = build_arguments(&fields, &vals(&[("text", "x"), ("count", "")])).unwrap();
    assert_eq!(args, json!({"text": "x"}));
    // 必填留空、类型不对都报字段名
    let err = build_arguments(&fields, &vals(&[("text", "")])).unwrap_err();
    assert_eq!(err.field, "text");
    let err = build_arguments(&fields, &vals(&[("text", "a"), ("count", "1.5")])).unwrap_err();
    assert_eq!(err.field, "count");
    let err = build_arguments(&fields, &vals(&[("text", "a"), ("loud", "yes")])).unwrap_err();
    assert_eq!(err.field, "loud");
    let err = build_arguments(&fields, &vals(&[("text", "a"), ("mode", "c")])).unwrap_err();
    assert_eq!(err.field, "mode");
    let err = build_arguments(&fields, &vals(&[("text", "a"), ("opts", "{")])).unwrap_err();
    assert_eq!(err.field, "opts");
}

#[tokio::test]
async fn client_from_set_parses_endpoint() {
    let set = crate::http::build_client_set(&crate::model::RequestSettings::default(), None);
    assert!(matches!(
        McpClient::from_set(&set, "not a url", vec![], McpVersion::Stateless2026),
        Err(McpError::InvalidUrl(_))
    ));
    let server = MockServer::start().await;
    Mock::given(body_partial_json(json!({"method": "tools/list"})))
        .respond_with(rpc_result(json!({"tools": []})))
        .mount(&server)
        .await;
    let mut c = McpClient::from_set(
        &set,
        &format!("{}/mcp", server.uri()),
        vec![],
        McpVersion::Stateless2026,
    )
    .unwrap();
    assert!(c.list_tools().await.unwrap().is_empty());
}

#[test]
fn target_from_draft_applies_params_headers_and_bearer_auth() {
    use crate::model::{AuthConfig, KeyValue, McpSettings, RequestDraft, RequestKind};
    let d = RequestDraft {
        kind: RequestKind::Mcp,
        url: "https://h/mcp".into(),
        params: vec![KeyValue::new("tenant", "a")],
        headers: vec![KeyValue::new("X-Trace", "1")],
        auth: AuthConfig::Bearer {
            token: "t0k".into(),
        },
        mcp: McpSettings {
            version: McpVersion::Session2025,
            ..Default::default()
        },
        ..Default::default()
    };
    let McpTarget::StreamableHttp {
        url,
        headers,
        version,
    } = target_from_draft(&d).unwrap()
    else {
        panic!("expected StreamableHttp target");
    };
    assert_eq!(url, "https://h/mcp?tenant=a");
    assert!(headers.contains(&("X-Trace".into(), "1".into())));
    assert!(
        headers
            .iter()
            .any(|(k, v)| k.eq_ignore_ascii_case("authorization") && v == "Bearer t0k")
    );
    assert!(
        !headers
            .iter()
            .any(|(k, _)| k.eq_ignore_ascii_case("content-type"))
    );
    assert_eq!(version, McpVersion::Session2025);
}

#[test]
fn target_from_draft_rejects_non_http_url() {
    use crate::model::{RequestDraft, RequestKind};
    let d = RequestDraft {
        kind: RequestKind::Mcp,
        url: "ftp://h".into(),
        ..Default::default()
    };
    assert!(target_from_draft(&d).is_err());
}

#[tokio::test]
async fn call_tool_traced_captures_raw_request_and_response() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(rpc_result(
            json!({"content": [{"type": "text", "text": "ok"}]}),
        ))
        .expect(1)
        .mount(&server)
        .await;

    let mut c = client(&server, McpVersion::Stateless2026);
    let out = c
        .call_tool_traced("echo", json!({"text": "hi"}))
        .await
        .unwrap();
    assert_eq!(out.request["jsonrpc"], "2.0");
    assert_eq!(out.request["method"], "tools/call");
    assert_eq!(out.request["params"]["name"], "echo");
    assert_eq!(out.request["params"]["arguments"]["text"], "hi");
    assert!(out.request["params"]["_meta"].is_object());
    assert_eq!(out.response["jsonrpc"], "2.0");
    assert_eq!(out.response["id"], out.request["id"]);
    assert_eq!(out.response["result"]["content"][0]["text"], "ok");
}

#[tokio::test]
async fn call_tool_traced_captures_request_and_response_on_rpc_error() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(|req: &Request| {
            let body: serde_json::Value = serde_json::from_slice(&req.body).unwrap();
            ResponseTemplate::new(200).set_body_json(json!({
                "jsonrpc": "2.0",
                "id": body["id"],
                "error": {"code": -32602, "message": "bad params"}
            }))
        })
        .expect(1)
        .mount(&server)
        .await;

    let mut c = client(&server, McpVersion::Stateless2026);
    let err = c
        .call_tool_traced("echo", json!({"text": "hi"}))
        .await
        .unwrap_err();
    assert!(matches!(err.error, McpError::Rpc { code: -32602, .. }));
    let req = err.request.expect("raw request captured on failure");
    assert_eq!(req["method"], "tools/call");
    let resp = err.response.expect("raw RPC error response captured");
    assert_eq!(resp["error"]["code"], -32602);
}

#[tokio::test]
async fn call_tool_traced_captures_non_2xx_rpc_error_envelope() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(|req: &Request| {
            let body: serde_json::Value = serde_json::from_slice(&req.body).unwrap();
            ResponseTemplate::new(400).set_body_json(json!({
                "jsonrpc": "2.0",
                "id": body["id"],
                "error": {"code": -32600, "message": "invalid request"}
            }))
        })
        .expect(1)
        .mount(&server)
        .await;

    let mut c = client(&server, McpVersion::Stateless2026);
    let err = c.call_tool_traced("echo", json!({})).await.unwrap_err();
    assert!(matches!(err.error, McpError::Rpc { code: -32600, .. }));
    assert!(err.request.is_some());
    assert_eq!(err.response.unwrap()["error"]["code"], -32600);
}

#[tokio::test]
async fn auto_connects_session_when_supported_and_sends_delete_on_close() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(body_partial_json(json!({"method": "initialize"})))
        .respond_with(|req: &Request| {
            let body: serde_json::Value = serde_json::from_slice(&req.body).unwrap();
            ResponseTemplate::new(200)
                .insert_header("Mcp-Session-Id", "sess-auto")
                .set_body_json(json!({"jsonrpc": "2.0", "id": body["id"], "result": {
                    "protocolVersion": "2025-06-18",
                    "capabilities": {"tools": {}},
                    "serverInfo": {"name": "AutoSrv", "version": "2"}
                }}))
        })
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(body_partial_json(
            json!({"method": "notifications/initialized"}),
        ))
        .and(header("Mcp-Session-Id", "sess-auto"))
        .respond_with(ResponseTemplate::new(202))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(body_partial_json(json!({"method": "tools/list"})))
        .and(header("Mcp-Session-Id", "sess-auto"))
        .respond_with(rpc_result(json!({"tools": [{"name": "ping"}]})))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("DELETE"))
        .and(path("/mcp"))
        .and(header("Mcp-Session-Id", "sess-auto"))
        .and(header("MCP-Protocol-Version", "2025-06-18"))
        .respond_with(ResponseTemplate::new(204))
        .expect(1)
        .mount(&server)
        .await;

    let mut c = client(&server, McpVersion::Auto);
    let info = c.initialize().await.unwrap();
    assert_eq!(info.unwrap()["name"], "AutoSrv");
    assert_eq!(c.effective_version(), Some(McpVersion::Session2025));
    assert_eq!(c.negotiated_protocol(), Some("2025-06-18"));
    assert_eq!(c.list_tools().await.unwrap()[0].name, "ping");
    c.close().await;
}

#[tokio::test]
async fn auto_falls_back_to_stateless_on_protocol_rejection() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(body_partial_json(json!({"method": "initialize"})))
        .respond_with(|req: &Request| {
            let body: serde_json::Value = serde_json::from_slice(&req.body).unwrap();
            ResponseTemplate::new(400).set_body_json(json!({
                "jsonrpc": "2.0",
                "id": body["id"],
                "error": {"code": -32020, "message": "stateless only"}
            }))
        })
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(header("MCP-Protocol-Version", STATELESS_VERSION))
        .and(header("Mcp-Method", "tools/list"))
        .respond_with(rpc_result(json!({"tools": [{"name": "stateless_echo"}]})))
        .expect(1)
        .mount(&server)
        .await;

    let mut c = client(&server, McpVersion::Auto);
    let info = c.initialize().await.unwrap();
    assert!(info.is_none());
    assert_eq!(c.effective_version(), Some(McpVersion::Stateless2026));
    assert_eq!(c.negotiated_protocol(), Some(STATELESS_VERSION));
    assert_eq!(c.list_tools().await.unwrap()[0].name, "stateless_echo");
}

#[tokio::test]
async fn auto_falls_back_to_stateless_on_http_200_method_not_found() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(body_partial_json(json!({"method": "initialize"})))
        .respond_with(|req: &Request| {
            let body: serde_json::Value = serde_json::from_slice(&req.body).unwrap();
            ResponseTemplate::new(200).set_body_json(json!({
                "jsonrpc": "2.0",
                "id": body["id"],
                "error": {"code": -32601, "message": "Method not found: initialize"}
            }))
        })
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(header("MCP-Protocol-Version", STATELESS_VERSION))
        .and(header("Mcp-Method", "tools/list"))
        .respond_with(rpc_result(json!({"tools": [{"name": "stateless_echo"}]})))
        .expect(1)
        .mount(&server)
        .await;

    let mut c = client(&server, McpVersion::Auto);
    let info = c.initialize().await.unwrap();
    assert!(info.is_none());
    assert_eq!(c.effective_version(), Some(McpVersion::Stateless2026));
    assert_eq!(c.negotiated_protocol(), Some(STATELESS_VERSION));
    assert_eq!(c.list_tools().await.unwrap()[0].name, "stateless_echo");
}

#[tokio::test]
async fn auto_does_not_fallback_on_auth_or_server_error() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(body_partial_json(json!({"method": "initialize"})))
        .respond_with(ResponseTemplate::new(401).set_body_string("unauthorized"))
        .expect(1)
        .mount(&server)
        .await;

    let mut c = client(&server, McpVersion::Auto);
    let err = c.initialize().await.unwrap_err();
    assert!(matches!(err, McpError::Http { status: 401, .. }));
}

#[tokio::test]
async fn incremental_sse_returns_as_soon_as_matching_response_arrives() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut buf = [0u8; 4096];
        let n = stream.read(&mut buf).await.unwrap();
        let req_text = String::from_utf8_lossy(&buf[..n]);
        let body_start = req_text.find("\r\n\r\n").unwrap() + 4;
        let req_json: Value = serde_json::from_str(&req_text[body_start..]).unwrap();
        let id = req_json["id"].clone();

        let head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n";
        stream.write_all(head.as_bytes()).await.unwrap();

        let note = format!(
            "event: message\ndata: {}\n\n",
            json!({"jsonrpc": "2.0", "method": "notifications/progress", "params": {"step": 1}})
        );
        let resp = format!(
            "event: message\ndata: {}\n\n",
            json!({"jsonrpc": "2.0", "id": id, "result": {"content": [{"type": "text", "text": "fast"}]}})
        );
        let payload = format!("{note}{resp}");
        let chunk = format!("{:x}\r\n{payload}\r\n", payload.len());
        stream.write_all(chunk.as_bytes()).await.unwrap();
        stream.flush().await.unwrap();

        // Keep the socket open intentionally; client must return immediately without waiting for EOF.
        tokio::time::sleep(std::time::Duration::from_secs(5)).await;
    });

    let mut c = McpClient::new(
        reqwest::Client::new(),
        format!("http://{addr}/mcp"),
        vec![],
        McpVersion::Stateless2026,
    );
    let out = tokio::time::timeout(
        std::time::Duration::from_secs(1),
        c.call_tool("fast_tool", json!({})),
    )
    .await
    .expect("must not wait for SSE EOF")
    .unwrap();
    assert_eq!(out.texts(), vec!["fast".to_string()]);
    assert_eq!(out.notifications.len(), 1);
}

#[tokio::test]
async fn legacy_sse_handshake_lists_and_calls_with_notifications() {
    use std::sync::Arc;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use tokio::sync::Mutex as TokioMutex;

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let sse_tx: Arc<TokioMutex<Option<tokio::sync::mpsc::UnboundedSender<String>>>> =
        Arc::new(TokioMutex::new(None));

    let sse_tx_srv = sse_tx.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let sse_tx_conn = sse_tx_srv.clone();
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut tmp = [0u8; 4096];
                loop {
                    let Some(head_end) = buf.windows(4).position(|w| w == b"\r\n\r\n") else {
                        let Ok(n) = stream.read(&mut tmp).await else {
                            return;
                        };
                        if n == 0 {
                            return;
                        }
                        buf.extend_from_slice(&tmp[..n]);
                        continue;
                    };
                    let head = String::from_utf8_lossy(&buf[..head_end]).to_string();
                    let first_line = head.lines().next().unwrap_or("");
                    if first_line.starts_with("GET /sse ") {
                        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<String>();
                        *sse_tx_conn.lock().await = Some(tx);
                        let resp_head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\n\r\nevent: endpoint\ndata: /message?session=s1\n\n";
                        if stream.write_all(resp_head.as_bytes()).await.is_err() {
                            return;
                        }
                        while let Some(ev) = rx.recv().await {
                            if stream.write_all(ev.as_bytes()).await.is_err() {
                                return;
                            }
                        }
                        return;
                    }

                    let len: usize = head
                        .lines()
                        .find_map(|l| {
                            let (k, v) = l.split_once(':')?;
                            k.eq_ignore_ascii_case("content-length")
                                .then(|| v.trim().parse().ok())
                                .flatten()
                        })
                        .unwrap_or(0);
                    while buf.len() < head_end + 4 + len {
                        let Ok(n) = stream.read(&mut tmp).await else {
                            return;
                        };
                        if n == 0 {
                            return;
                        }
                        buf.extend_from_slice(&tmp[..n]);
                    }
                    let body: Value =
                        serde_json::from_slice(&buf[head_end + 4..head_end + 4 + len])
                            .unwrap_or_default();
                    buf.drain(..head_end + 4 + len);

                    if stream
                        .write_all(b"HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\n\r\n")
                        .await
                        .is_err()
                    {
                        return;
                    }

                    if let Some(tx) = sse_tx_conn.lock().await.as_ref() {
                        let id = body.get("id").cloned();
                        match body["method"].as_str().unwrap_or("") {
                            "initialize" => {
                                let msg = json!({"jsonrpc": "2.0", "id": id, "result": {
                                    "protocolVersion": "2024-11-05",
                                    "capabilities": {"tools": {}},
                                    "serverInfo": {"name": "LegacySrv", "version": "0.9"}
                                }});
                                let _ = tx.send(format!("event: message\ndata: {msg}\n\n"));
                            }
                            "tools/list" => {
                                let msg = json!({"jsonrpc": "2.0", "id": id, "result": {
                                    "tools": [{"name": "echo", "inputSchema": {"type": "object"}}]
                                }});
                                let _ = tx.send(format!("event: message\ndata: {msg}\n\n"));
                            }
                            "tools/call" => {
                                let note = json!({"jsonrpc": "2.0", "method": "notifications/message", "params": {"data": "working"}});
                                let msg = json!({"jsonrpc": "2.0", "id": id, "result": {
                                    "content": [{"type": "text", "text": "legacy ok"}]
                                }});
                                let _ = tx.send(format!("event: message\ndata: {note}\n\n"));
                                let _ = tx.send(format!("event: message\ndata: {msg}\n\n"));
                            }
                            _ => {}
                        }
                    }
                }
            });
        }
    });

    let mut c = McpClient::from_target(
        None,
        McpTarget::LegacySse {
            url: format!("http://{addr}/sse"),
            headers: vec![("X-Custom".into(), "1".into())],
        },
    )
    .unwrap();
    let info = c.initialize().await.unwrap();
    assert_eq!(info.unwrap()["name"], "LegacySrv");
    assert_eq!(c.negotiated_protocol(), Some("2024-11-05"));
    let tools = c.list_tools().await.unwrap();
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0].name, "echo");
    let out = c.call_tool("echo", json!({})).await.unwrap();
    assert_eq!(out.texts(), vec!["legacy ok".to_string()]);
    assert_eq!(out.notifications.len(), 1);
    c.close().await;
}

#[tokio::test]
async fn stdio_transport_duplex_round_trip_and_resilience() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    let (client_in, server_out) = tokio::io::duplex(8192);
    let (server_in, client_out) = tokio::io::duplex(8192);

    tokio::spawn(async move {
        let mut reader = BufReader::new(server_out).lines();
        let mut writer = server_in;
        // Inject a stray non-JSON banner on stdout before responding; client must tolerate it.
        writer.write_all(b"server booting...\n").await.unwrap();
        while let Ok(Some(line)) = reader.next_line().await {
            let msg: Value = serde_json::from_str(&line).unwrap();
            let id = msg.get("id").cloned();
            match msg["method"].as_str().unwrap_or("") {
                "initialize" => {
                    let r = json!({"jsonrpc": "2.0", "id": id, "result": {
                        "protocolVersion": "2025-06-18",
                        "capabilities": {"tools": {}},
                        "serverInfo": {"name": "StdioSrv", "version": "1.0"}
                    }});
                    writer.write_all(format!("{r}\n").as_bytes()).await.unwrap();
                }
                "tools/list" => {
                    let r = json!({"jsonrpc": "2.0", "id": id, "result": {
                        "tools": [{"name": "sum", "inputSchema": {"type": "object"}}]
                    }});
                    writer.write_all(format!("{r}\n").as_bytes()).await.unwrap();
                }
                "tools/call" => {
                    let n = json!({"jsonrpc": "2.0", "method": "notifications/progress", "params": {"progress": 50}});
                    let r = json!({"jsonrpc": "2.0", "id": id, "result": {
                        "content": [{"type": "text", "text": "42"}]
                    }});
                    writer
                        .write_all(format!("{n}\n{r}\n").as_bytes())
                        .await
                        .unwrap();
                }
                _ => {}
            }
            writer.flush().await.unwrap();
        }
    });

    let mut c = McpClient::from_stdio_io(client_in, BufReader::new(client_out));
    let info = c.initialize().await.unwrap();
    assert_eq!(info.unwrap()["name"], "StdioSrv");
    assert_eq!(c.transport(), McpTransport::Stdio);
    let tools = c.list_tools().await.unwrap();
    assert_eq!(tools[0].name, "sum");
    let out = c.call_tool("sum", json!({})).await.unwrap();
    assert_eq!(out.texts(), vec!["42".to_string()]);
    assert_eq!(out.notifications.len(), 1);
    assert!(c.stderr_snapshot().contains("[stdout] server booting..."));
}

#[tokio::test]
async fn stdio_target_rejects_empty_command_and_missing_binary() {
    let err = McpClient::from_target(
        None,
        McpTarget::Stdio {
            command: "   ".into(),
            args: vec![],
            cwd: None,
            env: vec![],
            inherit_env: true,
        },
    )
    .err()
    .unwrap();
    assert!(matches!(err, McpError::InvalidCommand(_)));

    let mut c = McpClient::from_target(
        None,
        McpTarget::Stdio {
            command: "definitely-nonexistent-getcat-mcp-bin-xyz".into(),
            args: vec![],
            cwd: None,
            env: vec![],
            inherit_env: true,
        },
    )
    .unwrap();
    let err = c.initialize().await.unwrap_err();
    assert!(matches!(err, McpError::InvalidCommand(_)), "{err:?}");
}

#[test]
fn target_from_draft_handles_legacy_sse_and_stdio() {
    use crate::model::{KeyValue, McpSettings, McpStdioConfig, RequestDraft, RequestKind};

    let sse_draft = RequestDraft {
        kind: RequestKind::Mcp,
        url: "https://h/sse".into(),
        headers: vec![KeyValue::new("Authorization", "Bearer s")],
        mcp: McpSettings {
            transport: McpTransport::LegacySse,
            ..Default::default()
        },
        ..Default::default()
    };
    let McpTarget::LegacySse { url, headers } = target_from_draft(&sse_draft).unwrap() else {
        panic!("expected LegacySse");
    };
    assert_eq!(url, "https://h/sse");
    assert!(headers.iter().any(|(k, _)| k == "Authorization"));

    // Stdio does not fail when `url` is empty, and splits inline command tokens when `args` is empty.
    let stdio_draft = RequestDraft {
        kind: RequestKind::Mcp,
        url: String::new(),
        mcp: McpSettings {
            transport: McpTransport::Stdio,
            stdio: McpStdioConfig {
                command: r#"python3 "/path with space/srv.py" --port 8000"#.into(),
                args: vec![],
                cwd: "/tmp".into(),
                env: vec![
                    KeyValue::new("API_KEY", "k1"),
                    KeyValue {
                        key: "OFF".into(),
                        value: "k2".into(),
                        enabled: false,
                        description: String::new(),
                    },
                ],
                inherit_env: false,
            },
            ..Default::default()
        },
        ..Default::default()
    };
    let McpTarget::Stdio {
        command,
        args,
        cwd,
        env,
        inherit_env,
    } = target_from_draft(&stdio_draft).unwrap()
    else {
        panic!("expected Stdio");
    };
    assert_eq!(command, "python3");
    assert_eq!(args, vec!["/path with space/srv.py", "--port", "8000"]);
    assert_eq!(cwd.as_deref(), Some("/tmp"));
    assert_eq!(env, vec![("API_KEY".into(), "k1".into())]);
    assert!(!inherit_env);
}

#[test]
fn mcp_config_json_cli_curl_and_parse_round_trip() {
    use crate::model::{
        AuthConfig, KeyValue, McpSettings, McpStdioConfig, RequestDraft, RequestKind,
    };

    // Stdio export + re-import
    let stdio_draft = RequestDraft {
        kind: RequestKind::Mcp,
        mcp: McpSettings {
            transport: McpTransport::Stdio,
            stdio: McpStdioConfig {
                command: "npx".into(),
                args: vec![
                    "-y".into(),
                    "@modelcontextprotocol/server-filesystem".into(),
                    "/tmp".into(),
                ],
                cwd: "/tmp".into(),
                env: vec![KeyValue::new("LOG_LEVEL", "debug")],
                inherit_env: true,
            },
            ..Default::default()
        },
        ..Default::default()
    };
    let json_text = config::format_mcp_json(&stdio_draft, Some("Local Files"));
    let parsed_json: Value = serde_json::from_str(&json_text).unwrap();
    assert_eq!(parsed_json["mcpServers"]["local-files"]["command"], "npx");
    assert_eq!(
        parsed_json["mcpServers"]["local-files"]["env"]["LOG_LEVEL"],
        "debug"
    );

    let cli = config::format_claude_cli(&stdio_draft, Some("Local Files"));
    assert!(cli.starts_with("claude mcp add --transport stdio local-files"));
    assert!(cli.contains("-e 'LOG_LEVEL=debug'"));
    assert!(cli.contains("-- npx -y @modelcontextprotocol/server-filesystem /tmp"));

    let parsed = config::parse_mcp_json(&json_text).unwrap();
    assert_eq!(parsed.name.as_deref(), Some("local-files"));
    assert_eq!(parsed.transport, McpTransport::Stdio);
    assert_eq!(parsed.command, "npx");
    assert_eq!(parsed.args.len(), 3);
    assert_eq!(parsed.cwd, "/tmp");

    // Streamable HTTP export + re-import
    let http_draft = RequestDraft {
        kind: RequestKind::Mcp,
        url: "https://mcp.example.com/mcp".into(),
        auth: AuthConfig::Bearer {
            token: "tok".into(),
        },
        mcp: McpSettings {
            transport: McpTransport::StreamableHttp,
            version: McpVersion::Auto,
            ..Default::default()
        },
        ..Default::default()
    };
    let http_json = config::format_mcp_json(&http_draft, Some("Remote API"));
    let http_val: Value = serde_json::from_str(&http_json).unwrap();
    assert_eq!(http_val["mcpServers"]["remote-api"]["type"], "http");
    assert_eq!(
        http_val["mcpServers"]["remote-api"]["headers"]["Authorization"],
        "Bearer tok"
    );
    let parsed_http = config::parse_mcp_json(&http_json).unwrap();
    assert_eq!(parsed_http.transport, McpTransport::StreamableHttp);
    assert_eq!(parsed_http.url, "https://mcp.example.com/mcp");

    let http_cli = config::format_claude_cli(&http_draft, Some("Remote API"));
    assert!(http_cli.contains("--transport http remote-api https://mcp.example.com/mcp"));
    assert!(http_cli.contains("-H 'Authorization: Bearer tok'"));

    let http_curl = config::format_mcp_curl(&http_draft, false);
    assert!(http_curl.contains("curl -X POST 'https://mcp.example.com/mcp'"));
    assert!(http_curl.contains("initialize"));

    // Legacy SSE + VS Code `servers` key parsing
    let vscode_sse = r#"{"servers": {"legacy": {"type": "sse", "url": "https://h/sse", "headers": {"X-Key": "1"}}}}"#;
    let parsed_sse = config::parse_mcp_json(vscode_sse).unwrap();
    assert_eq!(parsed_sse.transport, McpTransport::LegacySse);
    assert_eq!(parsed_sse.url, "https://h/sse");
    assert_eq!(parsed_sse.headers, vec![KeyValue::new("X-Key", "1")]);

    // Command line split/join round-trip
    let joined = config::join_command_line("python3", &["my script.py".into(), "--x=1".into()]);
    let split = config::split_command_line(&joined);
    assert_eq!(split, vec!["python3", "my script.py", "--x=1"]);
}

#[test]
fn split_and_join_command_line_preserves_windows_backslashes_and_posix_escapes() {
    // Unquoted Windows paths and UNC paths must keep their backslashes.
    assert_eq!(
        config::split_command_line(
            r"D:\S\nodejs\node.exe E:\dev\bench-tools\win-gui-test\mcp_stdio.mjs"
        ),
        vec![
            r"D:\S\nodejs\node.exe",
            r"E:\dev\bench-tools\win-gui-test\mcp_stdio.mjs",
        ]
    );
    assert_eq!(
        config::split_command_line(r"\\server\share\mcp.exe .\scripts\run.mjs"),
        vec![r"\\server\share\mcp.exe", r".\scripts\run.mjs"]
    );

    // Quoted paths with spaces stay intact.
    assert_eq!(
        config::split_command_line(
            r#""C:\Program Files\nodejs\node.exe" 'E:\my tools\server.mjs'"#
        ),
        vec![
            r"C:\Program Files\nodejs\node.exe",
            r"E:\my tools\server.mjs",
        ]
    );

    // Unquoted POSIX escapes for whitespace and quotes still work.
    assert_eq!(
        config::split_command_line(r#"echo hello\ world \"quoted\" it\'s"#),
        vec!["echo", "hello world", "\"quoted\"", "it's"]
    );

    // Round-trip join -> split with spaces, single quotes, and trailing backslash.
    let cmd = r"C:\Program Files\node.exe";
    let args = vec![
        r"E:\it's a dir\script.mjs".to_string(),
        r"trailing\".to_string(),
        "--flag=1".to_string(),
    ];
    let joined = config::join_command_line(cmd, &args);
    let mut expected = vec![cmd.to_string()];
    expected.extend(args);
    assert_eq!(config::split_command_line(&joined), expected);
}

#[tokio::test]
async fn stdio_spawns_real_python_testserver_when_available() {
    let manifest_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let script = manifest_dir
        .join("../../tools/testserver/mcp_stdio.py")
        .canonicalize()
        .unwrap();

    // Windows ships a Store alias stub `python3.exe` that exits non-zero rather than failing to spawn.
    let Some(python_cmd) = ["python3", "python"].into_iter().find(|cmd| {
        std::process::Command::new(cmd)
            .args(["-c", "import sys"])
            .output()
            .is_ok_and(|out| out.status.success())
    }) else {
        return;
    };

    let mut c = McpClient::from_target(
        None,
        McpTarget::Stdio {
            command: python_cmd.into(),
            args: vec![script.to_string_lossy().into_owned()],
            cwd: None,
            env: vec![("GETCAT_TEST_VAR".into(), "ok".into())],
            inherit_env: true,
        },
    )
    .unwrap();

    let info = c.initialize().await.unwrap();
    assert_eq!(info.unwrap()["name"], "GetCat Stdio TestServer");
    let tools = c.list_tools().await.unwrap();
    assert!(tools.iter().any(|t| t.name == "stderr_demo"));

    let out = c
        .call_tool("stderr_demo", json!({"note": "hello-stderr"}))
        .await
        .unwrap();
    assert_eq!(out.texts(), vec!["logged: hello-stderr".to_string()]);
    assert_eq!(out.notifications.len(), 1);
    assert!(c.stderr_snapshot().contains("hello-stderr"));

    let env_out = c
        .call_tool("inspect_env", json!({"key": "GETCAT_TEST_VAR"}))
        .await
        .unwrap();
    assert!(env_out.texts()[0].contains("\"value\": \"ok\""));
    c.close().await;
}
