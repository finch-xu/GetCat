#![allow(clippy::unwrap_used)]

use std::path::Path;

use getcat_core::folders::{Collections, Folder};
use getcat_core::mcp::{McpClient, McpTarget};
use getcat_core::model::{
    AuthConfig, Environment, KeyValue, Method, RequestDraft, SavedRequest, Variable, VariableSets,
};
use getcat_core::store::codec::encode;
use getcat_core::store::disk::Layout;
use serde_json::{Value, json};
use tempfile::TempDir;
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn write_json(file: &Path, bytes: Vec<u8>) {
    if let Some(parent) = file.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(file, bytes).unwrap();
}

#[tokio::test]
async fn getcat_cli_mcp_stdio_roundtrip_and_redaction() {
    let mock = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/ping"))
        .and(header("authorization", "Bearer cli-secret-token"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("set-cookie", "sid=secret-sid")
                .set_body_json(json!({ "echo": "cli-secret-token", "ok": true })),
        )
        .mount(&mock)
        .await;

    let dir = TempDir::new().unwrap();
    let layout = Layout::new(dir.path().to_path_buf());

    let mut collections = Collections::default();
    let folder = Folder::new("Smoke", None);
    let fid = folder.id;
    collections.folders.push(folder);
    write_json(&layout.collections_path(), encode(&collections).unwrap());

    let mut env = Environment::new("Local");
    let mut tok = Variable::new("token", "cli-secret-token");
    tok.secret = true;
    env.variables.push(tok);
    let sets = VariableSets {
        active_environment: Some(env.id),
        globals: Vec::new(),
        environments: vec![env],
        ..Default::default()
    };
    write_json(&layout.variables_path(), encode(&sets).unwrap());

    let mut req = SavedRequest::new(
        "Ping",
        RequestDraft {
            method: Method::Get,
            url: format!("{}/ping", mock.uri()),
            auth: AuthConfig::Bearer {
                token: "{{token}}".to_string(),
            },
            headers: vec![KeyValue::new("Accept", "application/json")],
            ..Default::default()
        },
    );
    req.folder = Some(fid);
    write_json(&layout.request_path(req.id), encode(&req).unwrap());

    let mut client = McpClient::from_target(
        None,
        McpTarget::Stdio {
            command: env!("CARGO_BIN_EXE_getcat-cli").to_string(),
            args: vec![
                "mcp".to_string(),
                "--data-dir".to_string(),
                dir.path().display().to_string(),
            ],
            cwd: None,
            env: Vec::new(),
            inherit_env: true,
        },
    )
    .expect("create stdio client");
    client
        .initialize()
        .await
        .expect("initialize getcat-cli mcp");

    let tools = client.list_tools().await.expect("list_tools");
    let names: Vec<&str> = tools.iter().map(|t| t.name.as_str()).collect();
    assert!(names.contains(&"search_requests"));
    assert!(names.contains(&"run_request"));
    assert!(names.contains(&"run_folder"));
    // Default read-only mode must never advertise write tools.
    assert!(!names.contains(&"upsert_request"));
    assert!(!names.contains(&"create_folder"));
    assert!(!names.contains(&"set_variable"));
    assert!(!names.contains(&"import_collection"));

    // Invoking a write tool in default read-only mode returns a permission error.
    let denied = client
        .call_tool("create_folder", json!({ "path": "ShouldFail" }))
        .await
        .expect("call create_folder");
    assert!(denied.is_tool_error());
    assert!(denied.texts()[0].contains("--allow-write"));

    let search = client
        .call_tool("search_requests", json!({ "query": "ping" }))
        .await
        .expect("search_requests");
    assert!(!search.is_tool_error());
    let search_json: Value = serde_json::from_str(&search.texts()[0]).unwrap();
    assert_eq!(search_json["total"], 1);

    let run = client
        .call_tool("run_request", json!({ "path": "Smoke/Ping" }))
        .await
        .expect("run_request");
    assert!(!run.is_tool_error());
    let run_text = &run.texts()[0];
    assert!(!run_text.contains("cli-secret-token"));
    assert!(!run_text.contains("secret-sid"));
    assert!(run_text.contains("[REDACTED]"));

    let run_json: Value = serde_json::from_str(run_text).unwrap();
    assert_eq!(run_json["status"], 200);
    assert_eq!(run_json["passed"], true);

    client.close().await;
}

#[tokio::test]
async fn getcat_cli_mcp_stdio_allow_write_authoring_roundtrip() {
    let mock = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/items"))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({ "created": true })))
        .mount(&mock)
        .await;

    let dir = TempDir::new().unwrap();
    let layout = Layout::new(dir.path().to_path_buf());
    let mut env = Environment::new("Dev");
    let mut secret_var = Variable::new("api_secret", "super-secret-value");
    secret_var.secret = true;
    env.variables.push(secret_var);
    let mut prod = Environment::new("Prod");
    prod.protected = true;
    let sets = VariableSets {
        active_environment: Some(env.id),
        globals: Vec::new(),
        environments: vec![env, prod],
        ..Default::default()
    };
    write_json(&layout.variables_path(), encode(&sets).unwrap());

    let mut client = McpClient::from_target(
        None,
        McpTarget::Stdio {
            command: env!("CARGO_BIN_EXE_getcat-cli").to_string(),
            args: vec![
                "mcp".to_string(),
                "--data-dir".to_string(),
                dir.path().display().to_string(),
                "--allow-write".to_string(),
            ],
            cwd: None,
            env: Vec::new(),
            inherit_env: true,
        },
    )
    .expect("create stdio client with --allow-write");
    client
        .initialize()
        .await
        .expect("initialize getcat-cli mcp --allow-write");

    let tools = client.list_tools().await.expect("list_tools");
    let names: Vec<&str> = tools.iter().map(|t| t.name.as_str()).collect();
    assert!(names.contains(&"create_folder"));
    assert!(names.contains(&"upsert_request"));
    assert!(names.contains(&"set_variable"));
    assert!(names.contains(&"import_collection"));

    // 1. Create folder with inherited base_url
    let folder = client
        .call_tool(
            "create_folder",
            json!({
                "path": "API/Inventory",
                "base_url": mock.uri(),
                "description": "Inventory endpoints"
            }),
        )
        .await
        .expect("create_folder");
    assert!(!folder.is_tool_error(), "{}", folder.texts()[0]);

    // 2. Set a non-secret global variable and ensure protected env is blocked
    let set_var = client
        .call_tool(
            "set_variable",
            json!({ "scope": "global", "key": "item_name", "value": "widget" }),
        )
        .await
        .expect("set_variable");
    assert!(!set_var.is_tool_error(), "{}", set_var.texts()[0]);

    let blocked_prod = client
        .call_tool(
            "set_variable",
            json!({
                "scope": "environment",
                "environment": "Prod",
                "key": "item_name",
                "value": "blocked"
            }),
        )
        .await
        .expect("set_variable on Prod");
    assert!(blocked_prod.is_tool_error());
    assert!(blocked_prod.texts()[0].contains("protected environment"));

    // 3. Upsert a POST request and execute it via run_request
    let upsert = client
        .call_tool(
            "upsert_request",
            json!({
                "name": "Create Item",
                "folder_path": "API/Inventory",
                "method": "POST",
                "url": "/items",
                "body": { "kind": "json", "text": "{\"name\":\"{{item_name}}\"}" }
            }),
        )
        .await
        .expect("upsert_request");
    assert!(!upsert.is_tool_error(), "{}", upsert.texts()[0]);
    let upsert_json: Value = serde_json::from_str(&upsert.texts()[0]).unwrap();
    assert_eq!(upsert_json["created"], true);

    let run = client
        .call_tool(
            "run_request",
            json!({ "path": "API/Inventory/Create Item" }),
        )
        .await
        .expect("run_request");
    assert!(!run.is_tool_error(), "{}", run.texts()[0]);
    let run_json: Value = serde_json::from_str(&run.texts()[0]).unwrap();
    assert_eq!(run_json["status"], 201);
    assert_eq!(run_json["passed"], true);

    // 4. Import a Bruno request atomically
    let imported = client
        .call_tool(
            "import_collection",
            json!({
                "content": "meta {\n  name: Health\n}\n\nget {\n  url: https://example.com/health\n}\n",
                "target_folder": "API"
            }),
        )
        .await
        .expect("import_collection");
    assert!(!imported.is_tool_error(), "{}", imported.texts()[0]);
    let imported_json: Value = serde_json::from_str(&imported.texts()[0]).unwrap();
    assert_eq!(imported_json["format"], "bruno");
    assert_eq!(imported_json["requests_imported"], 1);

    client.close().await;
}
