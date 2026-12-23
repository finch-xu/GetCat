use std::path::Path;

use serde_json::{Value, json};
use tempfile::TempDir;
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use crate::folders::{Collections, Folder, FolderConfig};
use crate::model::{
    ApiKeyLocation, AssertOp, AuthConfig, BodyKind, Environment, KeyValue, Method, PostOp,
    PostOpKind, RawFormat, RequestDraft, RequestKind, ResponseSource, SavedRequest, ScriptSlot,
    Variable, VariableSets,
};
use crate::store::codec::encode;
use crate::store::disk::Layout;

use super::config::{
    build_server_args, format_server_agent_prompt, format_server_claude_cli, format_server_mcp_json,
};
use super::redact::{REDACTED, build_body_preview, is_pure_template, redact_auth};
use super::{McpServer, McpServerConfig};

fn write_json_file<T: serde::Serialize>(path: &Path, value: &T) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    let bytes = encode(value).unwrap();
    std::fs::write(path, bytes).unwrap();
}

struct Fixture {
    dir: TempDir,
    list_users_id: String,
    create_user_id: String,
    raw_secret_req_id: String,
    ws_req_id: String,
}

fn build_fixture(base_url: &str) -> Fixture {
    let dir = TempDir::new().unwrap();
    let layout = Layout::new(dir.path().to_path_buf());

    let mut collections = Collections::default();
    let mut api_folder = Folder::new("API", None);
    api_folder.config = FolderConfig {
        base_url: base_url.to_string(),
        auth: AuthConfig::Bearer {
            token: "{{api_token}}".to_string(),
        },
        ..Default::default()
    };
    let users_folder = Folder::new("Users", Some(api_folder.id));
    let api_id = api_folder.id;
    let users_id = users_folder.id;
    collections.folders.push(api_folder);
    collections.folders.push(users_folder);
    write_json_file(&layout.collections_path(), &collections);

    let mut dev_env = Environment::new("Dev");
    let mut dev_token = Variable::new("api_token", "super-secret-dev-token");
    dev_token.secret = true;
    dev_env.variables.push(dev_token);
    dev_env.variables.push(Variable::new("base_host", base_url));

    let mut prod_env = Environment::new("Prod");
    prod_env.protected = true;
    let mut prod_token = Variable::new("api_token", "super-secret-prod-token");
    prod_token.secret = true;
    prod_env.variables.push(prod_token);

    let mut global_key = Variable::new("global_secret", "global-secret-xyz");
    global_key.secret = true;

    let sets = VariableSets {
        active_environment: Some(dev_env.id),
        globals: vec![global_key, Variable::new("app_name", "getcat-test")],
        environments: vec![dev_env, prod_env],
        ..Default::default()
    };
    write_json_file(&layout.variables_path(), &sets);

    // 1. GET /users (inherits folder base_url + bearer {{api_token}})
    let mut list_users = SavedRequest::new(
        "List Users",
        RequestDraft {
            method: Method::Get,
            url: "/users".to_string(),
            post_ops: vec![PostOp {
                enabled: true,
                kind: PostOpKind::Assert {
                    subject: ResponseSource::Status,
                    op: AssertOp::Equals,
                    expected: "200".to_string(),
                },
            }],
            ..Default::default()
        },
    );
    list_users.folder = Some(users_id);
    let list_users_id = list_users.id.to_string();
    write_json_file(&layout.request_path(list_users.id), &list_users);

    // 2. POST /users (mutating — blocked on Prod unless allow_protected)
    let mut create_user = SavedRequest::new(
        "Create User",
        RequestDraft {
            method: Method::Post,
            url: "/users".to_string(),
            body: BodyKind::Raw {
                format: RawFormat::Json,
                text: r#"{"name":"alice"}"#.to_string(),
            },
            post_script: ScriptSlot {
                enabled: true,
                code: r#"test("status 201", () => expect(response.status).toBe(201)); console.log("token=" + env.get("api_token"));"#.to_string(),
            },
            ..Default::default()
        },
    );
    create_user.folder = Some(users_id);
    let create_user_id = create_user.id.to_string();
    write_json_file(&layout.request_path(create_user.id), &create_user);

    // 3. Request with raw hardcoded auth + sensitive header
    let mut raw_secret_req = SavedRequest::new(
        "Hardcoded Secret",
        RequestDraft {
            method: Method::Get,
            url: format!("{base_url}/raw"),
            auth: AuthConfig::ApiKey {
                key: "X-Custom-Key".to_string(),
                value: "raw-hardcoded-value".to_string(),
                location: ApiKeyLocation::Header,
            },
            headers: vec![
                KeyValue::new("Authorization", "Bearer literal-jwt-123"),
                KeyValue::new("X-Trace", "{{api_token}}"),
                KeyValue::new("Accept", "application/json"),
            ],
            ..Default::default()
        },
    );
    raw_secret_req.folder = Some(api_id);
    let raw_secret_req_id = raw_secret_req.id.to_string();
    write_json_file(&layout.request_path(raw_secret_req.id), &raw_secret_req);

    // 4. WebSocket request (skipped by HTTP runner and rejected by run_request)
    let mut ws_req = SavedRequest::new(
        "Events Socket",
        RequestDraft {
            kind: RequestKind::WebSocket,
            url: "wss://example.com/events".to_string(),
            ..Default::default()
        },
    );
    ws_req.folder = Some(users_id);
    let ws_req_id = ws_req.id.to_string();
    write_json_file(&layout.request_path(ws_req.id), &ws_req);

    Fixture {
        dir,
        list_users_id,
        create_user_id,
        raw_secret_req_id,
        ws_req_id,
    }
}

fn server_for(dir: &Path, allow_protected: bool) -> McpServer {
    McpServer::new(McpServerConfig {
        data_dir: Some(dir.to_path_buf()),
        allow_protected,
        ..Default::default()
    })
}

async fn call_tool_json(server: &mut McpServer, name: &str, args: Value) -> (bool, Value) {
    let req = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": {
            "name": name,
            "arguments": args,
        }
    });
    let resp = server.handle_line(&req.to_string()).await.unwrap();
    let result = &resp["result"];
    let is_error = result["isError"].as_bool().unwrap_or(false);
    let text = result["content"][0]["text"].as_str().unwrap_or("");
    let body = serde_json::from_str(text).unwrap_or_else(|_| Value::String(text.to_string()));
    (is_error, body)
}

#[tokio::test]
async fn lifecycle_and_jsonrpc_errors() {
    let dir = TempDir::new().unwrap();
    let mut server = server_for(dir.path(), false);

    // Invalid JSON -> -32700
    let parse_err = server.handle_line("{bad json").await.unwrap();
    assert_eq!(parse_err["error"]["code"], -32700);

    // Initialize echoes supported version
    let init = server
        .handle_line(
            &json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": { "protocolVersion": "2025-06-18" }
            })
            .to_string(),
        )
        .await
        .unwrap();
    assert_eq!(init["result"]["protocolVersion"], "2025-06-18");
    assert_eq!(init["result"]["serverInfo"]["name"], "getcat");

    // Notification emits no response
    let notif = server
        .handle_line(
            &json!({
                "jsonrpc": "2.0",
                "method": "notifications/initialized"
            })
            .to_string(),
        )
        .await;
    assert!(notif.is_none());
    assert!(server.is_initialized());

    // Ping succeeds
    let ping = server
        .handle_line(&json!({ "jsonrpc": "2.0", "id": 2, "method": "ping" }).to_string())
        .await
        .unwrap();
    assert_eq!(ping["result"], json!({}));

    // Unknown method -> -32601
    let unknown = server
        .handle_line(&json!({ "jsonrpc": "2.0", "id": 3, "method": "nope" }).to_string())
        .await
        .unwrap();
    assert_eq!(unknown["error"]["code"], -32601);

    // Unknown tool -> -32602
    let unknown_tool = server
        .handle_line(
            &json!({
                "jsonrpc": "2.0",
                "id": 4,
                "method": "tools/call",
                "params": { "name": "delete_everything", "arguments": {} }
            })
            .to_string(),
        )
        .await
        .unwrap();
    assert_eq!(unknown_tool["error"]["code"], -32602);
}

#[tokio::test]
async fn list_search_get_and_generate_code_redact_secrets() {
    let fixture = build_fixture("https://api.example.com");
    let mut server = server_for(fixture.dir.path(), false);

    // list_workspaces
    let (err, ws) = call_tool_json(&mut server, "list_workspaces", json!({})).await;
    assert!(!err);
    assert_eq!(ws["workspaces"][0]["name"], "Default");

    // list_environments redacts secrets and preserves protected flag
    let (err, envs) = call_tool_json(&mut server, "list_environments", json!({})).await;
    assert!(!err);
    let raw_envs = envs.to_string();
    assert!(!raw_envs.contains("super-secret-dev-token"));
    assert!(!raw_envs.contains("super-secret-prod-token"));
    assert!(!raw_envs.contains("global-secret-xyz"));
    assert!(raw_envs.contains(REDACTED));
    assert_eq!(envs["environments"][1]["protected"], true);

    // search_requests finds items fuzzily and filters by kind/method
    let (err, search) =
        call_tool_json(&mut server, "search_requests", json!({ "query": "lstusr" })).await;
    assert!(!err);
    assert_eq!(search["requests"][0]["id"], fixture.list_users_id);

    // get_request preserves {{api_token}} template but redacts literal auth/headers
    let (err, detail) = call_tool_json(
        &mut server,
        "get_request",
        json!({ "id": fixture.raw_secret_req_id }),
    )
    .await;
    assert!(!err);
    let detail_str = detail.to_string();
    assert!(!detail_str.contains("raw-hardcoded-value"));
    assert!(!detail_str.contains("literal-jwt-123"));
    assert_eq!(detail["auth"]["value"], REDACTED);
    assert_eq!(detail["headers"][0]["value"], REDACTED);

    let (err, inherited) = call_tool_json(
        &mut server,
        "get_request",
        json!({ "path": "API/Users/List Users" }),
    )
    .await;
    assert!(!err);
    assert_eq!(inherited["effective_auth"]["token"], "{{api_token}}");
    assert_eq!(
        inherited["effective_url_preview"],
        "https://api.example.com/users"
    );

    // generate_code redacts hardcoded secrets
    let (err, code) = call_tool_json(
        &mut server,
        "generate_code",
        json!({ "id": fixture.raw_secret_req_id, "target": "curl" }),
    )
    .await;
    assert!(!err);
    let snippet = code["code"].as_str().unwrap();
    assert!(!snippet.contains("raw-hardcoded-value"));
    assert!(!snippet.contains("literal-jwt-123"));
    assert!(snippet.contains(REDACTED));
}

#[tokio::test]
async fn run_request_sends_real_secret_and_redacts_response() {
    let mock = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/users"))
        .and(header("authorization", "Bearer super-secret-dev-token"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("set-cookie", "session=top-secret-cookie")
                .set_body_json(json!({
                    "echo": "super-secret-dev-token",
                    "users": ["alice", "bob"]
                })),
        )
        .mount(&mock)
        .await;

    let fixture = build_fixture(&mock.uri());
    let mut server = server_for(fixture.dir.path(), false);

    let (err, res) = call_tool_json(
        &mut server,
        "run_request",
        json!({ "path": "API/Users/List Users" }),
    )
    .await;
    assert!(!err, "unexpected error: {res}");
    assert_eq!(res["status"], 200);
    assert_eq!(res["passed"], true);

    let serialized = res.to_string();
    assert!(!serialized.contains("super-secret-dev-token"));
    assert!(!serialized.contains("top-secret-cookie"));
    assert!(serialized.contains(REDACTED));
}

#[tokio::test]
async fn protected_environment_blocks_mutating_methods_unless_allowed() {
    let mock = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/users"))
        .and(header("authorization", "Bearer super-secret-prod-token"))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({ "ok": true })))
        .mount(&mock)
        .await;

    let fixture = build_fixture(&mock.uri());

    // Blocked by default on Prod
    let mut guarded = server_for(fixture.dir.path(), false);
    let (err, msg) = call_tool_json(
        &mut guarded,
        "run_request",
        json!({ "id": fixture.create_user_id, "environment": "Prod" }),
    )
    .await;
    assert!(err);
    assert!(msg.as_str().unwrap().contains("protected environment"));

    // Allowed with allow_protected = true; script log containing secret is masked
    let mut allowed = server_for(fixture.dir.path(), true);
    let (err, res) = call_tool_json(
        &mut allowed,
        "run_request",
        json!({ "id": fixture.create_user_id, "environment": "Prod" }),
    )
    .await;
    assert!(!err, "unexpected error: {res}");
    assert_eq!(res["status"], 201);
    assert_eq!(res["passed"], true);
    assert!(!res.to_string().contains("super-secret-prod-token"));
}

#[tokio::test]
async fn run_folder_executes_http_skips_non_http_and_guards_protected() {
    let mock = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/users"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "ok": true })))
        .mount(&mock)
        .await;
    Mock::given(method("POST"))
        .and(path("/users"))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({ "created": true })))
        .mount(&mock)
        .await;

    let fixture = build_fixture(&mock.uri());
    let mut server = server_for(fixture.dir.path(), false);

    // Protected env blocks folder containing POST
    let (err, msg) = call_tool_json(
        &mut server,
        "run_folder",
        json!({ "folder": "API/Users", "environment": "Prod" }),
    )
    .await;
    assert!(err);
    assert!(msg.as_str().unwrap().contains("protected environment"));

    // Dev runs both HTTP requests and skips WebSocket
    let (err, report) =
        call_tool_json(&mut server, "run_folder", json!({ "folder": "API/Users" })).await;
    assert!(!err, "unexpected error: {report}");
    assert_eq!(report["total"], 2);
    assert_eq!(report["passed"], 2);
    assert_eq!(report["skipped_non_http"], 1);
    assert!(!report.to_string().contains("super-secret-dev-token"));
}

#[tokio::test]
async fn rejects_non_http_in_run_request_and_probe_network() {
    let fixture = build_fixture("https://api.example.com");
    let mut server = server_for(fixture.dir.path(), false);

    let (err, msg) = call_tool_json(
        &mut server,
        "run_request",
        json!({ "id": fixture.ws_req_id }),
    )
    .await;
    assert!(err);
    assert!(msg.as_str().unwrap().contains("websocket"));

    let (err, msg) = call_tool_json(
        &mut server,
        "probe_network",
        json!({ "id": fixture.list_users_id }),
    )
    .await;
    assert!(err);
    assert!(msg.as_str().unwrap().contains("probe_network"));
}

#[tokio::test]
async fn resources_list_and_read_work_and_redact() {
    let fixture = build_fixture("https://api.example.com");
    let mut server = server_for(fixture.dir.path(), false);

    let list = server
        .handle_line(&json!({ "jsonrpc": "2.0", "id": 1, "method": "resources/list" }).to_string())
        .await
        .unwrap();
    assert_eq!(list["result"]["resources"].as_array().unwrap().len(), 3);

    let read_env = server
        .handle_line(
            &json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "resources/read",
                "params": { "uri": "getcat://environments" }
            })
            .to_string(),
        )
        .await
        .unwrap();
    let env_text = read_env["result"]["contents"][0]["text"].as_str().unwrap();
    assert!(!env_text.contains("super-secret-dev-token"));

    let read_req = server
        .handle_line(
            &json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "resources/read",
                "params": { "uri": format!("getcat://requests/{}", fixture.raw_secret_req_id) }
            })
            .to_string(),
        )
        .await
        .unwrap();
    let req_text = read_req["result"]["contents"][0]["text"].as_str().unwrap();
    assert!(!req_text.contains("literal-jwt-123"));
}

#[test]
fn redact_and_config_helpers() {
    assert!(is_pure_template("{{api_token}}"));
    assert!(!is_pure_template("Bearer {{api_token}}"));
    assert!(!is_pure_template("{{}}"));

    let auth = redact_auth(&AuthConfig::Bearer {
        token: "plain-token".to_string(),
    });
    assert_eq!(auth["token"], REDACTED);

    let big_json = serde_json::to_vec(&json!({
        "a": "x".repeat(2000),
        "b": 123,
        "secret": "top-secret-val"
    }))
    .unwrap();
    let preview = build_body_preview(
        &big_json,
        big_json.len() as u64,
        Some("application/json"),
        1024,
        &["top-secret-val".to_string()],
    );
    assert_eq!(preview["truncated"], true);
    assert_eq!(preview["json_summary"]["type"], "object");
    assert_eq!(preview["json_summary"]["key_count"], 3);
    assert!(!preview["text"].as_str().unwrap().contains("top-secret-val"));

    let args = build_server_args(Some("Team API"), Some(Path::new("/tmp/my data")));
    assert_eq!(
        args,
        vec![
            "mcp",
            "--workspace",
            "Team API",
            "--data-dir",
            "/tmp/my data"
        ]
    );

    let mcp_json = format_server_mcp_json("getcat-cli", Some("Team API"), None);
    let parsed: Value = serde_json::from_str(&mcp_json).unwrap();
    assert_eq!(parsed["mcpServers"]["getcat"]["command"], "getcat-cli");
    assert_eq!(
        parsed["mcpServers"]["getcat"]["args"],
        json!(["mcp", "--workspace", "Team API"])
    );

    let claude = format_server_claude_cli("/opt/get cat/getcat-cli", Some("Team API"), None);
    assert!(claude.starts_with("claude mcp add --transport stdio getcat -- "));
    assert!(claude.contains("'Team API'"));

    let default_prompt = format_server_agent_prompt("getcat-cli", None, None);
    assert!(default_prompt.contains("list_workspaces"));
    assert!(default_prompt.contains("read-only"));
    assert!(default_prompt.contains("```json"));
    assert!(default_prompt.contains(r#"Args: `["mcp"]`"#));
    assert!(default_prompt.contains(r#""command": "getcat-cli""#));
    assert!(default_prompt.contains("probe_network"));

    let scoped_prompt = format_server_agent_prompt(
        "/opt/get cat/getcat-cli",
        Some("Team API"),
        Some(Path::new("/tmp/my data")),
    );
    assert!(scoped_prompt.contains(r#"Command: `/opt/get cat/getcat-cli`"#));
    assert!(scoped_prompt.contains("Team API"));
    assert!(scoped_prompt.contains("--workspace"));
    assert!(scoped_prompt.contains("--data-dir"));
    assert!(scoped_prompt.contains("/tmp/my data"));
}
