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
