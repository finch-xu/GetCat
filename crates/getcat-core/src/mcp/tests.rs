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
        },
        ..Default::default()
    };
    let t = target_from_draft(&d).unwrap();
    assert_eq!(t.url, "https://h/mcp?tenant=a");
    assert!(t.headers.contains(&("X-Trace".into(), "1".into())));
    assert!(
        t.headers
            .iter()
            .any(|(k, v)| k.eq_ignore_ascii_case("authorization") && v == "Bearer t0k")
    );
    assert!(
        !t.headers
            .iter()
            .any(|(k, _)| k.eq_ignore_ascii_case("content-type"))
    );
    assert_eq!(t.version, McpVersion::Session2025);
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
