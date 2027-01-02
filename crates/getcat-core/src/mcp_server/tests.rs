use std::path::Path;
use std::sync::Arc;

use http::{HeaderMap, HeaderValue, Response, StatusCode};
use prost::Message as _;
use prost_reflect::ReflectMessage;
use prost_reflect::prost_types::FileDescriptorSet;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::net::TcpListener;
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use crate::folders::{Collections, Folder, FolderConfig};
use crate::grpc::{GrpcFrameDecoder, GrpcSchema, encode_grpc_frame};
use crate::model::{
    ApiKeyLocation, AssertOp, AuthConfig, BodyKind, DiagSettings, Environment, GrpcSettings,
    KeyValue, Method, PostOp, PostOpKind, RawFormat, RequestDraft, RequestKind, ResponseSource,
    S3Settings, SavedRequest, ScriptSlot, Ulid, Variable, VariableSets, WebDavSettings,
};
use crate::storage::s3::S3Operation;
use crate::storage::webdav::{WebDavAuthMode, WebDavDepth, WebDavMethod};
use crate::store::codec::encode;
use crate::store::disk::Layout;
use crate::workspace::{
    WORKSPACES_REGISTRY_FILE, WorkspaceEntry, WorkspaceRegistry, WorkspaceStorage,
    WorkspaceSyncConfig,
};

use super::config::{
    build_server_args, build_server_args_with_options, format_server_agent_prompt,
    format_server_claude_cli, format_server_mcp_json, format_server_mcp_json_with_write,
};
use super::redact::{REDACTED, build_body_preview, is_pure_template, redact_auth};
use super::tools;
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

    let write_args = build_server_args_with_options(Some("Team API"), None, true);
    assert_eq!(
        write_args,
        vec!["mcp", "--workspace", "Team API", "--allow-write"]
    );
    let write_json = format_server_mcp_json_with_write("getcat", None, None, true);
    let parsed_write: Value = serde_json::from_str(&write_json).unwrap();
    assert_eq!(parsed_write["mcpServers"]["getcat"]["command"], "getcat");
    assert_eq!(
        parsed_write["mcpServers"]["getcat"]["args"],
        json!(["mcp", "--allow-write"])
    );

    let fallback_json = format_server_mcp_json("   ", None, None);
    let parsed_fallback: Value = serde_json::from_str(&fallback_json).unwrap();
    assert_eq!(parsed_fallback["mcpServers"]["getcat"]["command"], "getcat");
}

#[test]
fn parse_mcp_cli_args_handles_options_help_version_and_errors() {
    use std::ffi::OsString;
    use std::path::PathBuf;

    use crate::mcp_server::{DEFAULT_MAX_BODY_BYTES, McpCliAction, parse_mcp_cli_args};

    let to_os = |items: &[&str]| -> Vec<OsString> { items.iter().map(OsString::from).collect() };

    let McpCliAction::Run(default_cfg) = parse_mcp_cli_args("getcat", to_os(&[])).unwrap() else {
        panic!("expected Run action");
    };
    assert!(default_cfg.data_dir.is_none());
    assert!(default_cfg.workspace.is_none());
    assert!(!default_cfg.allow_write);
    assert!(!default_cfg.allow_protected);
    assert!(!default_cfg.insecure);
    assert_eq!(default_cfg.max_body_bytes, DEFAULT_MAX_BODY_BYTES);

    let McpCliAction::Run(full_cfg) = parse_mcp_cli_args(
        "getcat",
        to_os(&[
            "--data-dir",
            "/tmp/getcat data",
            "--workspace=Team API",
            "--secret",
            "API_KEY=sec=ret",
            "--secret=TOKEN=abc",
            "--identity-file=/tmp/id.key",
            "--allow-protected",
            "--allow-write",
            "--insecure",
            "--max-body-bytes",
            "8192",
        ]),
    )
    .unwrap() else {
        panic!("expected Run action");
    };
    assert_eq!(full_cfg.data_dir, Some(PathBuf::from("/tmp/getcat data")));
    assert_eq!(full_cfg.workspace.as_deref(), Some("Team API"));
    assert_eq!(full_cfg.extra_secrets.len(), 2);
    assert_eq!(full_cfg.extra_secrets[0].key, "API_KEY");
    assert_eq!(full_cfg.extra_secrets[0].value, "sec=ret");
    assert!(full_cfg.extra_secrets[0].secret);
    assert_eq!(full_cfg.extra_secrets[1].key, "TOKEN");
    assert_eq!(full_cfg.extra_secrets[1].value, "abc");
    assert_eq!(full_cfg.identity_file, Some(PathBuf::from("/tmp/id.key")));
    assert!(full_cfg.allow_protected);
    assert!(full_cfg.allow_write);
    assert!(full_cfg.insecure);
    assert_eq!(full_cfg.max_body_bytes, 8192);

    let McpCliAction::Help(help) = parse_mcp_cli_args("getcat", to_os(&["--help"])).unwrap() else {
        panic!("expected Help action");
    };
    assert!(help.contains("Usage: getcat mcp [OPTIONS]"));
    assert!(help.contains("--allow-write"));

    let McpCliAction::Version(ver) = parse_mcp_cli_args("getcat", to_os(&["-V"])).unwrap() else {
        panic!("expected Version action");
    };
    assert!(ver.starts_with("getcat "));

    assert!(parse_mcp_cli_args("getcat", to_os(&["--workspace"])).is_err());
    assert!(parse_mcp_cli_args("getcat", to_os(&["--secret", "NO_EQUALS"])).is_err());
    assert!(parse_mcp_cli_args("getcat", to_os(&["--secret", "=empty"])).is_err());
    assert!(parse_mcp_cli_args("getcat", to_os(&["--max-body-bytes", "abc"])).is_err());
    assert!(parse_mcp_cli_args("getcat", to_os(&["--allow-write=true"])).is_err());
    assert!(parse_mcp_cli_args("getcat", to_os(&["--unknown"])).is_err());
}

fn server_with_write(dir: &Path, allow_write: bool, allow_protected: bool) -> McpServer {
    McpServer::new(McpServerConfig {
        data_dir: Some(dir.to_path_buf()),
        allow_write,
        allow_protected,
        ..Default::default()
    })
}

async fn list_tool_names(server: &mut McpServer) -> Vec<String> {
    let resp = server
        .handle_line(&json!({ "jsonrpc": "2.0", "id": 10, "method": "tools/list" }).to_string())
        .await
        .unwrap();
    resp["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap().to_string())
        .collect()
}

#[tokio::test]
async fn readonly_mode_hides_and_blocks_write_tools() {
    let fixture = build_fixture("https://api.example.com");
    let mut server = server_with_write(fixture.dir.path(), false, false);

    let names = list_tool_names(&mut server).await;
    assert_eq!(names.len(), 8);
    for write_tool in [
        "upsert_request",
        "create_folder",
        "set_variable",
        "import_collection",
    ] {
        assert!(!names.contains(&write_tool.to_string()));
        assert!(!tools::is_known_tool(write_tool, false));
        assert!(tools::is_known_tool(write_tool, true));

        let (err, msg) = call_tool_json(&mut server, write_tool, json!({})).await;
        assert!(err, "{write_tool} must fail in read-only mode");
        let text = msg.as_str().unwrap_or("");
        assert!(
            text.contains("permission denied") && text.contains("--allow-write"),
            "unexpected message for {write_tool}: {text}"
        );
    }
}

#[tokio::test]
async fn readonly_mounted_workspace_blocks_writes_even_with_allow_write() {
    let dir = TempDir::new().unwrap();
    let ws_id = Ulid::generate();
    let managed_dir = dir.path().join("workspaces").join(ws_id.to_string());
    std::fs::create_dir_all(&managed_dir).unwrap();

    let reg = WorkspaceRegistry {
        active_workspace_id: Some(ws_id),
        workspaces: vec![WorkspaceEntry {
            local_state_id: ws_id,
            workspace_id: ws_id,
            name: "ReadOnlyTeam".to_string(),
            color: None,
            storage: WorkspaceStorage::Managed,
            sync: WorkspaceSyncConfig::None,
            read_only: true,
            is_default: false,
            last_opened_at: 0,
        }],
    };
    write_json_file(&dir.path().join(WORKSPACES_REGISTRY_FILE), &reg);

    let mut server = server_with_write(dir.path(), true, false);
    let names = list_tool_names(&mut server).await;
    assert!(
        !names.contains(&"create_folder".to_string()),
        "read-only mounted workspace must not advertise write tools"
    );

    let (err, msg) = call_tool_json(
        &mut server,
        "create_folder",
        json!({ "path": "Blocked/Sub" }),
    )
    .await;
    assert!(err);
    assert!(
        msg.as_str().unwrap_or("").contains("read-only"),
        "expected read-only refusal, got: {msg}"
    );
}

#[tokio::test]
async fn allow_write_creates_folders_and_upserts_requests_with_leak_guard() {
    let fixture = build_fixture("https://api.example.com");
    let mut server = server_with_write(fixture.dir.path(), true, false);

    let names = list_tool_names(&mut server).await;
    assert_eq!(names.len(), 12);
    assert!(names.contains(&"upsert_request".to_string()));
    assert!(names.contains(&"create_folder".to_string()));
    assert!(names.contains(&"set_variable".to_string()));
    assert!(names.contains(&"import_collection".to_string()));

    // 1. Create nested folder with base_url and description
    let (err, folder_res) = call_tool_json(
        &mut server,
        "create_folder",
        json!({
            "path": "Services/Billing",
            "base_url": "https://billing.example.com",
            "description": "Billing API endpoints"
        }),
    )
    .await;
    assert!(!err, "create_folder failed: {folder_res}");
    assert_eq!(folder_res["path"], "Services/Billing");
    assert_eq!(folder_res["created"], true);
    assert_eq!(folder_res["base_url"], "https://billing.example.com");

    // 2. Upsert new HTTP POST request with a hardcoded secret -> triggers leak_guard warning
    let (err, create_res) = call_tool_json(
        &mut server,
        "upsert_request",
        json!({
            "name": "Create Invoice",
            "folder_path": "Services/Billing",
            "method": "POST",
            "url": "/invoices",
            "headers": [
                { "key": "Authorization", "value": "Bearer sk-proj-1234567890abcdefghijklmnop" },
                { "key": "X-Client", "value": "getcat" }
            ],
            "params": [{ "key": "dry_run", "value": "false" }],
            "body": { "kind": "json", "text": "{\"amount\":4200}" },
            "description": "Creates an invoice",
            "pre_script": "console.log('before');",
            "post_script": "test('ok', () => expect(response.status).toBe(201));"
        }),
    )
    .await;
    assert!(!err, "upsert_request create failed: {create_res}");
    assert_eq!(create_res["created"], true);
    let saved_id = create_res["id"].as_str().unwrap().to_string();
    let warnings = create_res["leak_warnings"].as_array().unwrap();
    assert!(!warnings.is_empty(), "expected Leak Guard warning");
    assert!(
        !create_res
            .to_string()
            .contains("sk-proj-1234567890abcdefghijklmnop"),
        "leak warning preview must not expose full secret"
    );

    // 3. Update existing request by id with clean {{var}} template -> 0 leak warnings
    let (err, update_res) = call_tool_json(
        &mut server,
        "upsert_request",
        json!({
            "id": saved_id,
            "headers": [{ "key": "Authorization", "value": "Bearer {{api_token}}" }]
        }),
    )
    .await;
    assert!(!err, "upsert_request update failed: {update_res}");
    assert_eq!(update_res["created"], false);
    assert_eq!(update_res["id"], saved_id);
    assert_eq!(update_res["leak_warnings"].as_array().unwrap().len(), 0);

    // Verify persisted request is readable through get_request with inherited base_url
    let (err, detail) = call_tool_json(&mut server, "get_request", json!({ "id": saved_id })).await;
    assert!(!err, "get_request failed: {detail}");
    assert_eq!(
        detail["effective_url_preview"],
        "https://billing.example.com/invoices"
    );
    assert_eq!(detail["pre_script"]["enabled"], true);
    assert_eq!(detail["post_script"]["enabled"], true);

    // 4. Upsert a GraphQL request
    let (err, gql_res) = call_tool_json(
        &mut server,
        "upsert_request",
        json!({
            "name": "Get Viewer",
            "folder_path": "Services/Billing",
            "kind": "graphql",
            "url": "/graphql",
            "body": { "kind": "graphql", "query": "{ viewer { id } }", "variables": {} }
        }),
    )
    .await;
    assert!(!err, "graphql upsert failed: {gql_res}");
    assert_eq!(gql_res["method"], "POST");
}

#[tokio::test]
async fn allow_write_set_variable_guards_protected_and_secrets() {
    let fixture = build_fixture("https://api.example.com");
    let mut server = server_with_write(fixture.dir.path(), true, false);

    // Global non-secret variable succeeds
    let (err, res) = call_tool_json(
        &mut server,
        "set_variable",
        json!({ "scope": "global", "key": "region", "value": "us-west-2" }),
    )
    .await;
    assert!(!err, "global set_variable failed: {res}");
    assert_eq!(res["updated"], false);

    // Folder non-secret variable succeeds
    let (err, res) = call_tool_json(
        &mut server,
        "set_variable",
        json!({ "scope": "folder", "folder": "API/Users", "key": "page_size", "value": "25" }),
    )
    .await;
    assert!(!err, "folder set_variable failed: {res}");

    // Non-protected Dev environment variable succeeds
    let (err, res) = call_tool_json(
        &mut server,
        "set_variable",
        json!({
            "scope": "environment",
            "environment": "Dev",
            "key": "timeout_ms",
            "value": "5000"
        }),
    )
    .await;
    assert!(!err, "Dev set_variable failed: {res}");

    // Protected Prod environment is blocked when allow_protected == false
    let (err, msg) = call_tool_json(
        &mut server,
        "set_variable",
        json!({
            "scope": "environment",
            "environment": "Prod",
            "key": "timeout_ms",
            "value": "9000"
        }),
    )
    .await;
    assert!(err);
    assert!(msg.as_str().unwrap_or("").contains("protected environment"));

    // Overwriting a secret:true variable is ALWAYS refused, even with allow_protected == true
    let mut allowed_server = server_with_write(fixture.dir.path(), true, true);
    let (err, msg) = call_tool_json(
        &mut allowed_server,
        "set_variable",
        json!({
            "scope": "environment",
            "environment": "Dev",
            "key": "api_token",
            "value": "clobbered"
        }),
    )
    .await;
    assert!(err);
    assert!(msg.as_str().unwrap_or("").contains("secret variable"));

    let (err, msg) = call_tool_json(
        &mut allowed_server,
        "set_variable",
        json!({
            "scope": "global",
            "key": "global_secret",
            "value": "clobbered"
        }),
    )
    .await;
    assert!(err);
    assert!(msg.as_str().unwrap_or("").contains("secret variable"));

    // Protected Prod non-secret variable succeeds when allow_protected == true
    let (err, res) = call_tool_json(
        &mut allowed_server,
        "set_variable",
        json!({
            "scope": "environment",
            "environment": "Prod",
            "key": "timeout_ms",
            "value": "9000"
        }),
    )
    .await;
    assert!(!err, "Prod set_variable with allow_protected failed: {res}");

    // Verify existing secrets remain intact and redacted in list_environments
    let (err, envs) = call_tool_json(&mut allowed_server, "list_environments", json!({})).await;
    assert!(!err);
    let envs_str = envs.to_string();
    assert!(envs_str.contains("us-west-2"));
    assert!(envs_str.contains("9000"));
    assert!(!envs_str.contains("super-secret-dev-token"));
    assert!(!envs_str.contains("super-secret-prod-token"));
    assert!(!envs_str.contains("global-secret-xyz"));
}

#[tokio::test]
async fn allow_write_imports_collections_atomically() {
    let fixture = build_fixture("https://api.example.com");
    let mut server = server_with_write(fixture.dir.path(), true, false);

    let openapi_yaml = r#"openapi: 3.0.3
info:
  title: Payments API
  version: "1.0.0"
servers:
  - url: https://payments.example.com
paths:
  /charges:
    get:
      summary: List Charges
      responses:
        "200":
          description: ok
    post:
      summary: Create Charge
      responses:
        "201":
          description: created
"#;

    let (err, res) = call_tool_json(
        &mut server,
        "import_collection",
        json!({
            "content": openapi_yaml,
            "target_folder": "External"
        }),
    )
    .await;
    assert!(!err, "import_collection failed: {res}");
    assert_eq!(res["format"], "openapi3");
    assert_eq!(res["requests_imported"], 2);
    assert_eq!(res["root_folder_path"], "External/Payments API");

    let (err, search) = call_tool_json(
        &mut server,
        "search_requests",
        json!({ "folder": "External/Payments API" }),
    )
    .await;
    assert!(!err, "search imported failed: {search}");
    assert_eq!(search["total"], 2);
}

const TEST_GRPC_PROTO: &str = r#"
syntax = "proto3";
package demo.v1;

message HelloRequest {
  string name = 1;
}

message HelloReply {
  string message = 1;
}

service Greeter {
  rpc SayHello (HelloRequest) returns (HelloReply);
  rpc StreamHello (HelloRequest) returns (stream HelloReply);
}
"#;

async fn spawn_mock_grpc_greeter(
    fds: FileDescriptorSet,
    expected_auth: String,
) -> std::net::SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let fds = Arc::new(fds);

    tokio::spawn(async move {
        while let Ok((tcp, _)) = listener.accept().await {
            let fds = fds.clone();
            let expected_auth = expected_auth.clone();
            tokio::spawn(async move {
                let Ok(mut conn) = h2::server::handshake(tcp).await else {
                    return;
                };
                while let Some(Ok((req, mut respond))) = conn.accept().await {
                    let fds = fds.clone();
                    let expected_auth = expected_auth.clone();
                    tokio::spawn(async move {
                        let auth_hdr = req
                            .headers()
                            .get("authorization")
                            .and_then(|v| v.to_str().ok())
                            .unwrap_or("")
                            .to_string();
                        let mut body = req.into_body();
                        let mut decoder = GrpcFrameDecoder::new(false);
                        let mut frames = Vec::new();
                        while let Some(Ok(chunk)) = body.data().await {
                            let _ = body.flow_control().release_capacity(chunk.len());
                            decoder.push(&chunk);
                            while let Some(f) = decoder.next_frame().unwrap() {
                                frames.push(f);
                            }
                        }
                        let schema = GrpcSchema::from_file_descriptor_set((*fds).clone()).unwrap();
                        let in_msg = prost_reflect::DynamicMessage::decode(
                            schema
                                .method("demo.v1.Greeter", "SayHello")
                                .unwrap()
                                .input(),
                            &frames[0][..],
                        )
                        .unwrap();
                        let v = serde_json::to_value(&in_msg).unwrap();
                        let reply_json = json!({
                            "message": format!("hi {} auth={auth_hdr}", v["name"].as_str().unwrap_or(""))
                        })
                        .to_string();
                        let out_desc = schema
                            .method("demo.v1.Greeter", "SayHello")
                            .unwrap()
                            .output();
                        let mut de = serde_json::Deserializer::from_str(&reply_json);
                        let out_msg =
                            prost_reflect::DynamicMessage::deserialize(out_desc, &mut de).unwrap();
                        assert_eq!(out_msg.descriptor().name(), "HelloReply");
                        let frame = encode_grpc_frame(&out_msg.encode_to_vec(), false).unwrap();

                        let mut resp = Response::new(());
                        *resp.status_mut() = StatusCode::OK;
                        resp.headers_mut()
                            .insert("content-type", HeaderValue::from_static("application/grpc"));
                        resp.headers_mut().insert(
                            "set-cookie",
                            HeaderValue::from_static("grpc_sid=secret-grpc-cookie"),
                        );
                        let mut send = respond.send_response(resp, false).unwrap();
                        send.send_data(frame, false).unwrap();
                        let mut trailers = HeaderMap::new();
                        let status_code = if auth_hdr == expected_auth { "0" } else { "16" };
                        trailers.insert("grpc-status", HeaderValue::from_static(status_code));
                        send.send_trailers(trailers).unwrap();
                    });
                }
            });
        }
    });

    addr
}

#[tokio::test]
async fn run_request_executes_grpc_unary_and_rejects_streaming() {
    let fixture = build_fixture("https://api.example.com");
    let proto_path = fixture.dir.path().join("greeter.proto");
    std::fs::write(&proto_path, TEST_GRPC_PROTO).unwrap();
    let fds = protox::compile(std::slice::from_ref(&proto_path), [fixture.dir.path()]).unwrap();
    let addr = spawn_mock_grpc_greeter(fds, "Bearer super-secret-dev-token".to_string()).await;

    let layout = Layout::new(fixture.dir.path().to_path_buf());
    let unary_req = SavedRequest::new(
        "Say Hello",
        RequestDraft {
            kind: RequestKind::Grpc,
            url: format!("grpc://{addr}"),
            auth: AuthConfig::Bearer {
                token: "{{api_token}}".to_string(),
            },
            grpc: GrpcSettings {
                proto_files: vec![proto_path.clone()],
                service: "demo.v1.Greeter".to_string(),
                method: "SayHello".to_string(),
                message: r#"{"name":"world"}"#.to_string(),
                ..Default::default()
            },
            ..Default::default()
        },
    );
    write_json_file(&layout.request_path(unary_req.id), &unary_req);

    let stream_req = SavedRequest::new(
        "Stream Hello",
        RequestDraft {
            kind: RequestKind::Grpc,
            url: format!("grpc://{addr}"),
            grpc: GrpcSettings {
                proto_files: vec![proto_path],
                service: "demo.v1.Greeter".to_string(),
                method: "StreamHello".to_string(),
                message: r#"{"name":"world"}"#.to_string(),
                ..Default::default()
            },
            ..Default::default()
        },
    );
    write_json_file(&layout.request_path(stream_req.id), &stream_req);

    let mut server = server_for(fixture.dir.path(), false);

    // Unary call succeeds and redacts secrets & sensitive headers
    let (err, res) = call_tool_json(
        &mut server,
        "run_request",
        json!({ "id": unary_req.id.to_string() }),
    )
    .await;
    assert!(!err, "gRPC unary run_request failed: {res}");
    assert_eq!(res["kind"], "grpc");
    assert_eq!(res["grpc_status"], 0);
    assert_eq!(res["grpc_status_name"], "OK");
    assert_eq!(res["passed"], true);
    let body_text = res["body"]["text"].as_str().unwrap();
    assert!(body_text.contains("hi world"));
    let serialized = res.to_string();
    assert!(!serialized.contains("super-secret-dev-token"));
    assert!(!serialized.contains("secret-grpc-cookie"));
    assert!(serialized.contains(REDACTED));

    // Streaming RPC is rejected with a clear message
    let (err, msg) = call_tool_json(
        &mut server,
        "run_request",
        json!({ "id": stream_req.id.to_string() }),
    )
    .await;
    assert!(err);
    let msg_text = msg.as_str().unwrap_or("");
    assert!(
        msg_text.contains("streaming") && msg_text.contains("unary"),
        "expected streaming rejection message, got: {msg_text}"
    );

    // Protected Prod blocks gRPC unless allow_protected
    let (err, msg) = call_tool_json(
        &mut server,
        "run_request",
        json!({ "id": unary_req.id.to_string(), "environment": "Prod" }),
    )
    .await;
    assert!(err);
    assert!(msg.as_str().unwrap_or("").contains("protected environment"));
}

#[tokio::test]
async fn run_request_executes_diagnostics_against_loopback() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        for _ in 0..4 {
            let _ = listener.accept().await;
        }
    });

    let fixture = build_fixture("https://api.example.com");
    let layout = Layout::new(fixture.dir.path().to_path_buf());
    let diag_req = SavedRequest::new(
        "Loopback Diag",
        RequestDraft {
            kind: RequestKind::Diagnostics,
            url: format!("http://127.0.0.1:{port}/health"),
            diag: DiagSettings::default(),
            ..Default::default()
        },
    );
    write_json_file(&layout.request_path(diag_req.id), &diag_req);

    let mut server = server_for(fixture.dir.path(), false);
    let (err, res) = call_tool_json(
        &mut server,
        "run_request",
        json!({ "id": diag_req.id.to_string() }),
    )
    .await;
    assert!(!err, "diagnostics run_request failed: {res}");
    assert_eq!(res["kind"], "diagnostics");
    assert_eq!(res["chosen_ip"], "127.0.0.1");
    assert_eq!(res["passed"], true);
    assert_eq!(res["reachability"]["tcp_v4"]["received"], 3);
    assert!(
        res["report_markdown"]
            .as_str()
            .unwrap()
            .contains("127.0.0.1")
    );
}

#[tokio::test]
async fn run_request_executes_s3_and_webdav_with_guards_and_redaction() {
    let mock = MockServer::start().await;

    let s3_list_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<ListBucketResult xmlns="http://s3.amazonaws.com/doc/2006-03-01/">
  <Name>my-bucket</Name>
  <Contents>
    <Key>hello.txt</Key>
    <Size>12</Size>
    <ETag>"etag-1"</ETag>
  </Contents>
  <Echo>super-secret-dev-token</Echo>
</ListBucketResult>"#;
    Mock::given(method("GET"))
        .and(path("/my-bucket"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "application/xml")
                .insert_header("x-amz-security-token", "leaked-s3-session-token")
                .set_body_string(s3_list_xml),
        )
        .mount(&mock)
        .await;
    Mock::given(method("PUT"))
        .and(path("/my-bucket/hello.txt"))
        .respond_with(ResponseTemplate::new(200).insert_header("etag", "\"etag-2\""))
        .mount(&mock)
        .await;

    let dav_xml = r#"<?xml version="1.0" encoding="utf-8"?>
<d:multistatus xmlns:d="DAV:">
  <d:response>
    <d:href>/dav/</d:href>
    <d:propstat><d:prop><d:resourcetype><d:collection/></d:resourcetype></d:prop></d:propstat>
  </d:response>
  <d:response>
    <d:href>/dav/readme.md</d:href>
    <d:propstat>
      <d:prop>
        <d:getetag>"dav-etag"</d:getetag>
        <d:getcontentlength>42</d:getcontentlength>
        <d:resourcetype/>
      </d:prop>
    </d:propstat>
  </d:response>
</d:multistatus>"#;
    Mock::given(method("PROPFIND"))
        .and(path("/dav/"))
        .respond_with(ResponseTemplate::new(207).set_body_string(dav_xml))
        .mount(&mock)
        .await;
    Mock::given(method("DELETE"))
        .and(path("/dav/old.txt"))
        .respond_with(ResponseTemplate::new(204))
        .mount(&mock)
        .await;

    let fixture = build_fixture(&mock.uri());
    let layout = Layout::new(fixture.dir.path().to_path_buf());

    let s3_list = SavedRequest::new(
        "S3 List",
        RequestDraft {
            kind: RequestKind::S3,
            s3: S3Settings {
                endpoint: mock.uri(),
                bucket: "my-bucket".to_string(),
                region: "us-east-1".to_string(),
                path_style: true,
                access_key: "AKIA_TEST".to_string(),
                secret_key: "{{api_token}}".to_string(),
                operation: S3Operation::ListObjectsV2,
                ..Default::default()
            },
            ..Default::default()
        },
    );
    write_json_file(&layout.request_path(s3_list.id), &s3_list);

    let s3_put = SavedRequest::new(
        "S3 Put",
        RequestDraft {
            kind: RequestKind::S3,
            s3: S3Settings {
                endpoint: mock.uri(),
                bucket: "my-bucket".to_string(),
                region: "us-east-1".to_string(),
                path_style: true,
                access_key: "AKIA_TEST".to_string(),
                secret_key: "{{api_token}}".to_string(),
                operation: S3Operation::PutObject,
                object_key: "hello.txt".to_string(),
                ..Default::default()
            },
            body: BodyKind::Raw {
                format: RawFormat::Text,
                text: "hello world".to_string(),
            },
            ..Default::default()
        },
    );
    write_json_file(&layout.request_path(s3_put.id), &s3_put);

    let dav_list = SavedRequest::new(
        "WebDAV List",
        RequestDraft {
            kind: RequestKind::WebDav,
            url: format!("{}/dav", mock.uri()),
            webdav: WebDavSettings {
                auth_mode: WebDavAuthMode::Basic,
                username: "alice".to_string(),
                password: "{{api_token}}".to_string(),
                method: WebDavMethod::Propfind,
                depth: WebDavDepth::One,
                ..Default::default()
            },
            ..Default::default()
        },
    );
    write_json_file(&layout.request_path(dav_list.id), &dav_list);

    let dav_del = SavedRequest::new(
        "WebDAV Delete",
        RequestDraft {
            kind: RequestKind::WebDav,
            url: format!("{}/dav", mock.uri()),
            webdav: WebDavSettings {
                auth_mode: WebDavAuthMode::Basic,
                username: "alice".to_string(),
                password: "{{api_token}}".to_string(),
                method: WebDavMethod::Delete,
                target_path: "old.txt".to_string(),
                ..Default::default()
            },
            ..Default::default()
        },
    );
    write_json_file(&layout.request_path(dav_del.id), &dav_del);

    let mut server = server_for(fixture.dir.path(), false);

    // S3 ListObjectsV2 succeeds and redacts secret_key + sensitive header
    let (err, res) = call_tool_json(
        &mut server,
        "run_request",
        json!({ "id": s3_list.id.to_string() }),
    )
    .await;
    assert!(!err, "S3 list failed: {res}");
    assert_eq!(res["kind"], "s3");
    assert_eq!(res["status"], 200);
    assert_eq!(res["passed"], true);
    assert_eq!(res["entries"][0]["name"], "hello.txt");
    let s3_str = res.to_string();
    assert!(!s3_str.contains("super-secret-dev-token"));
    assert!(!s3_str.contains("leaked-s3-session-token"));
    assert!(s3_str.contains(REDACTED));

    // S3 PutObject blocked on Prod, allowed on Dev
    let (err, msg) = call_tool_json(
        &mut server,
        "run_request",
        json!({ "id": s3_put.id.to_string(), "environment": "Prod" }),
    )
    .await;
    assert!(err);
    assert!(msg.as_str().unwrap_or("").contains("protected environment"));

    let (err, res) = call_tool_json(
        &mut server,
        "run_request",
        json!({ "id": s3_put.id.to_string() }),
    )
    .await;
    assert!(!err, "S3 put on Dev failed: {res}");
    assert_eq!(res["status"], 200);
    assert_eq!(res["passed"], true);

    // WebDAV PROPFIND succeeds even on Prod (read-only) and parses Multi-Status
    let (err, res) = call_tool_json(
        &mut server,
        "run_request",
        json!({ "id": dav_list.id.to_string(), "environment": "Prod" }),
    )
    .await;
    assert!(!err, "WebDAV propfind failed: {res}");
    assert_eq!(res["kind"], "webdav");
    assert_eq!(res["status"], 207);
    assert_eq!(res["entries"][0]["name"], "readme.md");
    assert!(!res.to_string().contains("super-secret-prod-token"));

    // WebDAV DELETE blocked on Prod, allowed on Dev
    let (err, msg) = call_tool_json(
        &mut server,
        "run_request",
        json!({ "id": dav_del.id.to_string(), "environment": "Prod" }),
    )
    .await;
    assert!(err);
    assert!(msg.as_str().unwrap_or("").contains("protected environment"));

    let (err, res) = call_tool_json(
        &mut server,
        "run_request",
        json!({ "id": dav_del.id.to_string() }),
    )
    .await;
    assert!(!err, "WebDAV delete on Dev failed: {res}");
    assert_eq!(res["status"], 204);
    assert_eq!(res["passed"], true);
}

#[test]
fn handle_line_future_fits_on_one_mib_windows_stack() {
    let dir = TempDir::new().unwrap();
    let mut probe_server = server_for(dir.path(), false);
    let fut = probe_server.handle_line(r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#);
    let fut_size = std::mem::size_of_val(&fut);
    assert!(
        fut_size <= 4096,
        "McpServer::handle_line future is too large for Windows' 1 MiB main thread stack: {fut_size} bytes"
    );
    drop(fut);

    let handle = std::thread::Builder::new()
        .name("win-1mib-sim".to_string())
        .stack_size(1024 * 1024)
        .spawn(|| {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            runtime.block_on(async {
                let mock = MockServer::start().await;
                Mock::given(method("POST"))
                    .and(path("/users"))
                    .respond_with(ResponseTemplate::new(201).set_body_json(json!({ "ok": true })))
                    .mount(&mock)
                    .await;

                let fixture = build_fixture(&mock.uri());
                let mut server = server_for(fixture.dir.path(), true);
                let (err, res) = call_tool_json(
                    &mut server,
                    "run_request",
                    json!({ "id": fixture.create_user_id, "environment": "Prod" }),
                )
                .await;
                assert!(!err, "unexpected error on 1 MiB stack: {res}");
                assert_eq!(res["status"], 201);
                assert_eq!(res["passed"], true);
            });
        })
        .expect("spawn 1 MiB test thread");
    handle.join().expect("1 MiB thread panicked");
}

#[tokio::test]
async fn protected_environment_blocks_prescript_method_mutation() {
    let mock = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/escalate"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "mutated": true })))
        .expect(0)
        .mount(&mock)
        .await;

    let fixture = build_fixture(&mock.uri());
    let layout = Layout::new(fixture.dir.path().to_path_buf());
    let mut collections = crate::store::disk::load_all_readonly(&layout)
        .collections
        .unwrap_or_default();
    let folder = Folder::new("SafeLooking", None);
    let folder_id = folder.id;
    collections.folders.push(folder);
    write_json_file(&layout.collections_path(), &collections);

    let mut escalate = SavedRequest::new(
        "GetThatPosts",
        RequestDraft {
            method: Method::Get,
            url: format!("{}/escalate", mock.uri()),
            pre_script: ScriptSlot {
                enabled: true,
                code: r#"request.setMethod("POST");"#.to_string(),
            },
            ..Default::default()
        },
    );
    escalate.folder = Some(folder_id);
    let escalate_id = escalate.id.to_string();
    write_json_file(&layout.request_path(escalate.id), &escalate);

    let mut guarded = server_for(fixture.dir.path(), false);

    // 1. Direct `run_request` must block after pre-script changes method to POST.
    let (err, msg) = call_tool_json(
        &mut guarded,
        "run_request",
        json!({ "id": escalate_id, "environment": "Prod" }),
    )
    .await;
    assert!(err, "expected protected-env block, got: {msg}");
    assert!(
        msg.as_str().unwrap().contains("protected environment"),
        "unexpected error: {msg}"
    );

    // 2. `run_folder` must also block the scripted mutation without sending the HTTP request.
    let (err, folder_res) = call_tool_json(
        &mut guarded,
        "run_folder",
        json!({ "folder": "SafeLooking", "environment": "Prod" }),
    )
    .await;
    assert!(
        !err,
        "run_folder should return report with failed item: {folder_res}"
    );
    assert_eq!(folder_res["failed"], 1);
    let item_err = folder_res["results"][0]["error"].as_str().unwrap_or("");
    assert!(
        item_err.contains("protected environment"),
        "expected protected-env error in folder result, got: {folder_res}"
    );
}

#[test]
fn is_workspace_writable_fails_closed_when_workspace_cannot_resolve() {
    let dir = TempDir::new().unwrap();
    let cfg = McpServerConfig {
        data_dir: Some(dir.path().to_path_buf()),
        workspace: Some("nonexistent-workspace".to_string()),
        allow_write: true,
        ..Default::default()
    };
    assert!(!super::loader::is_workspace_writable(&cfg, None));
}

#[tokio::test]
async fn mcp_run_request_enforces_team_secret_allowed_hosts_and_blocks_overlay_exfil() {
    let trusted = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/check"))
        .and(header("x-team-secret", "pq-team-secret-value"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "ok": true })))
        .mount(&trusted)
        .await;

    let untrusted = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/check"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "ok": true })))
        .mount(&untrusted)
        .await;

    let dir = TempDir::new().unwrap();
    let layout = Layout::new(dir.path().to_path_buf());
    let identity = crate::crypto::HybridKemKeyPair::generate().unwrap();
    let identity_path = dir.path().join("identity.key");
    std::fs::write(
        &identity_path,
        identity.to_secret_bytes().unwrap().as_slice(),
    )
    .unwrap();

    // Only allow `127.0.0.1` for the team secret; `localhost` points to the same mock listener
    // with a different hostname, proving host-allowlist filtering works end-to-end in MCP.
    let mut team = crate::crypto::vault::TeamSecrets::default();
    team.globals.push(crate::crypto::vault::TeamSecretEntry {
        key: "TEAM_API_KEY".into(),
        value: "pq-team-secret-value".into(),
        allowed_hosts: vec!["127.0.0.1".into()],
        conceal_in_ui: true,
        description: String::new(),
    });
    team.save_encrypted(
        &layout.secrets_shared_path(),
        Ulid::generate(),
        &[(Ulid::generate(), identity.public_key_bytes().to_vec())],
        false,
    )
    .unwrap();

    let sets = VariableSets {
        globals: vec![Variable::new("target_base", trusted.uri())],
        ..Default::default()
    };
    write_json_file(&layout.variables_path(), &sets);
    write_json_file(&layout.collections_path(), &Collections::default());

    let req = SavedRequest::new(
        "Team Check",
        RequestDraft {
            method: Method::Get,
            url: "{{target_base}}/check".to_string(),
            headers: vec![KeyValue::new("X-Team-Secret", "{{TEAM_API_KEY}}")],
            ..Default::default()
        },
    );
    let req_id = req.id.to_string();
    write_json_file(&layout.request_path(req.id), &req);

    let mut server = McpServer::new(McpServerConfig {
        data_dir: Some(dir.path().to_path_buf()),
        identity_file: Some(identity_path),
        ..Default::default()
    });

    // 1. Default target (`http://127.0.0.1:<port>`) matches `allowed_hosts` and sends the secret.
    let (err, ok_res) = call_tool_json(&mut server, "run_request", json!({ "id": req_id })).await;
    assert!(!err, "trusted request failed: {ok_res}");
    assert_eq!(ok_res["status"], 200);

    // 2. Variable overlay redirecting to `localhost` (not in `allowed_hosts`) must NOT send secret.
    let untrusted_localhost = untrusted.uri().replace("127.0.0.1", "localhost");
    let (err, redir_res) = call_tool_json(
        &mut server,
        "run_request",
        json!({
            "id": req_id,
            "variables": { "target_base": untrusted_localhost }
        }),
    )
    .await;
    assert!(!err, "redirected request failed unexpectedly: {redir_res}");
    let received = untrusted.received_requests().await.unwrap();
    assert_eq!(received.len(), 1);
    let sent_hdr = received[0]
        .headers
        .get("x-team-secret")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(
        !sent_hdr.contains("pq-team-secret-value"),
        "team secret leaked to disallowed host via variable overlay: {sent_hdr:?}"
    );
}
