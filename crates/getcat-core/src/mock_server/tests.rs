use std::time::Duration;

use crate::folders::{Collections, Folder, FolderConfig};
use crate::mock_server::router::extract_route_path;
use crate::mock_server::{MockRouter, MockServer, MockServerConfig};
use crate::model::{
    Environment, Method, RequestDraft, RequestKind, ResponseExample, SavedRequest, Variable,
    VariableSets,
};

fn make_example(
    name: &str,
    status: u16,
    headers: Vec<(&str, &str)>,
    body: &str,
) -> ResponseExample {
    ResponseExample {
        name: name.to_string(),
        status,
        status_text: String::new(),
        headers: headers
            .into_iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect(),
        body: body.to_string(),
        ..ResponseExample::default()
    }
}

fn make_request(
    name: &str,
    method: Method,
    url: &str,
    folder: Option<crate::model::Ulid>,
    examples: Vec<ResponseExample>,
) -> SavedRequest {
    let mut req = SavedRequest::new(
        name,
        RequestDraft {
            method,
            url: url.to_string(),
            ..RequestDraft::default()
        },
    );
    req.folder = folder;
    req.examples = examples;
    req
}

#[test]
fn extract_route_path_handles_schemes_vars_and_relative_paths() {
    assert_eq!(
        extract_route_path("https://api.example.com/v1/users/{id}?active=true#top"),
        "/v1/users/{id}"
    );
    assert_eq!(extract_route_path("/items/{id}/"), "/items/{id}");
    assert_eq!(
        extract_route_path("{{baseUrl}}/v2/orders/{orderId}"),
        "/v2/orders/{orderId}"
    );
    assert_eq!(extract_route_path("localhost:8080/health"), "/health");
    assert_eq!(extract_route_path("https://api.example.com"), "/");
    assert_eq!(extract_route_path(""), "/");
}

#[test]
fn router_filters_by_folder_resolves_base_url_and_prioritizes_literals() {
    let mut api = Folder::new("API", None);
    api.config = FolderConfig {
        base_url: "https://api.example.com/v1".to_string(),
        ..FolderConfig::default()
    };
    let users = Folder::new("Users", Some(api.id));
    let other = Folder::new("Other", None);
    let api_id = api.id;
    let users_id = users.id;
    let other_id = other.id;

    let collections = Collections {
        folders: vec![api, users, other],
    };

    let dynamic_user = make_request(
        "Get User By Id",
        Method::Get,
        "/users/{id}",
        Some(users_id),
        vec![],
    );
    let literal_me = make_request(
        "Get Current User",
        Method::Get,
        "/users/me",
        Some(users_id),
        vec![],
    );
    let other_req = make_request(
        "Other Endpoint",
        Method::Get,
        "/other",
        Some(other_id),
        vec![],
    );
    let mut ws_req = make_request("Live Feed", Method::Get, "/ws/feed", Some(users_id), vec![]);
    ws_req.draft.kind = RequestKind::WebSocket;

    let requests = vec![dynamic_user, literal_me, other_req, ws_req];
    let sets = VariableSets::default();

    let router = MockRouter::compile(&collections, &requests, &sets, Some(api_id), None);
    assert_eq!(router.routes().len(), 2, "only HTTP requests under API/");

    let (matched_me, params_me) = router
        .match_route("GET", "/v1/users/me")
        .expect("literal route should match");
    assert_eq!(matched_me.request_name, "Get Current User");
    assert!(params_me.is_empty());

    let (matched_id, params_id) = router
        .match_route("GET", "/v1/users/alice%20smith")
        .expect("param route should match");
    assert_eq!(matched_id.request_name, "Get User By Id");
    assert_eq!(params_id.get("id").map(String::as_str), Some("alice smith"));

    assert!(
        router.match_route("GET", "/other").is_none(),
        "requests outside filtered folder must be excluded"
    );
}

#[tokio::test]
async fn live_mock_server_handles_params_examples_dynamic_vars_cors_and_404() {
    let mut api = Folder::new("API", None);
    api.config.base_url = "{{host}}/api".to_string();
    let api_id = api.id;
    let collections = Collections { folders: vec![api] };

    let mut prod = Environment::new("Staging");
    prod.variables
        .push(Variable::new("host", "https://staging.example.com"));
    prod.variables.push(Variable::new("service", "getcat-mock"));
    let env_id = prod.id;
    let sets = VariableSets {
        environments: vec![prod],
        active_environment: Some(env_id),
        ..VariableSets::default()
    };

    let get_user = make_request(
        "Get User",
        Method::Get,
        "/users/{id}",
        Some(api_id),
        vec![
            make_example(
                "Success",
                200,
                vec![
                    ("Content-Type", "application/json"),
                    ("X-Echo-Caller", "{{$request.header.X-Caller}}"),
                    ("X-Trace-Id", "{{$randomUUID}}"),
                ],
                r#"{"id":"{{$request.path.id}}","upperId":"{{$request.path.id | upper}}","role":"{{$request.query.role}}","caller":"{{$request.header.x-caller}}","service":"{{service}}","uuid":"{{$randomUUID}}"}"#,
            ),
            make_example(
                "Missing User",
                404,
                vec![("Content-Type", "application/json")],
                r#"{"error":"user {{$request.path.id}} not found"}"#,
            ),
            make_example(
                "Admin Override",
                202,
                vec![("Content-Type", "application/json")],
                r#"{"accepted":true,"who":"{{$request.path.id}}"}"#,
            ),
        ],
    );

    let fallback_req = make_request(
        "Create Order",
        Method::Post,
        "/orders",
        Some(api_id),
        Vec::new(),
    );

    let router = MockRouter::compile(
        &collections,
        &[get_user, fallback_req],
        &sets,
        Some(api_id),
        Some(env_id),
    );

    let (handle, mut events) = MockServer::start(
        MockServerConfig {
            port: 0,
            cors: true,
            delay_ms: 0,
            ..MockServerConfig::default()
        },
        router,
    )
    .await
    .expect("mock server should bind ephemeral port");

    let client = reqwest::Client::builder()
        .no_proxy()
        .build()
        .expect("test client");
    let base = handle.url();

    // 1. Default first example with {id}, query, header, env var, and {{$randomUUID}}
    let resp1 = client
        .get(format!("{base}/api/users/u42?role=admin"))
        .header("X-Caller", "cli-test")
        .send()
        .await
        .expect("request 1");
    assert_eq!(resp1.status(), 200);
    assert_eq!(
        resp1
            .headers()
            .get("access-control-allow-origin")
            .and_then(|v| v.to_str().ok()),
        Some("*")
    );
    assert_eq!(
        resp1
            .headers()
            .get("x-echo-caller")
            .and_then(|v| v.to_str().ok()),
        Some("cli-test")
    );
    let trace_hdr_1 = resp1
        .headers()
        .get("x-trace-id")
        .and_then(|v| v.to_str().ok())
        .expect("x-trace-id header")
        .to_string();
    let json1: serde_json::Value =
        serde_json::from_slice(&resp1.bytes().await.expect("bytes1")).expect("json1");
    assert_eq!(json1["id"], "u42");
    assert_eq!(json1["upperId"], "U42");
    assert_eq!(json1["role"], "admin");
    assert_eq!(json1["caller"], "cli-test");
    assert_eq!(json1["service"], "getcat-mock");
    let uuid1 = json1["uuid"].as_str().expect("uuid1");
    assert!(uuid::Uuid::parse_str(uuid1).is_ok(), "valid uuid: {uuid1}");
    assert_eq!(
        uuid1, trace_hdr_1,
        "within a single hit, dynamic vars resolve consistently across headers and body"
    );

    // 2. Second hit generates a fresh {{$randomUUID}}
    let resp2 = client
        .get(format!("{base}/api/users/u99?role=guest"))
        .send()
        .await
        .expect("request 2");
    let json2: serde_json::Value =
        serde_json::from_slice(&resp2.bytes().await.expect("bytes2")).expect("json2");
    let uuid2 = json2["uuid"].as_str().expect("uuid2");
    assert!(uuid::Uuid::parse_str(uuid2).is_ok());
    assert_ne!(uuid1, uuid2, "each hit should produce a fresh random UUID");

    // 3. x-mock-status selects the 404 example
    let resp_status = client
        .get(format!("{base}/api/users/ghost"))
        .header("x-mock-status", "404")
        .send()
        .await
        .expect("x-mock-status request");
    assert_eq!(resp_status.status(), 404);
    let json_status: serde_json::Value =
        serde_json::from_slice(&resp_status.bytes().await.expect("bytes_status"))
            .expect("json_status");
    assert_eq!(json_status["error"], "user ghost not found");

    // 4. x-mock-example selects by name (case-insensitive)
    let resp_example = client
        .get(format!("{base}/api/users/root"))
        .header("x-mock-example", "admin override")
        .send()
        .await
        .expect("x-mock-example request");
    assert_eq!(resp_example.status(), 202);
    let json_ex: serde_json::Value =
        serde_json::from_slice(&resp_example.bytes().await.expect("bytes_ex")).expect("json_ex");
    assert_eq!(json_ex["accepted"], true);
    assert_eq!(json_ex["who"], "root");

    // 5. Request without saved examples falls back to 200 {"mock": true, "request": "<name>"}
    let resp_fallback = client
        .post(format!("{base}/api/orders"))
        .send()
        .await
        .expect("fallback request");
    assert_eq!(resp_fallback.status(), 200);
    let json_fb: serde_json::Value =
        serde_json::from_slice(&resp_fallback.bytes().await.expect("bytes_fb")).expect("json_fb");
    assert_eq!(
        json_fb,
        serde_json::json!({ "mock": true, "request": "Create Order" })
    );

    // 6. CORS OPTIONS preflight returns 204 No Content with CORS headers
    let resp_opt = client
        .request(reqwest::Method::OPTIONS, format!("{base}/api/users/u42"))
        .header("Origin", "http://localhost:3000")
        .header("Access-Control-Request-Method", "GET")
        .header("Access-Control-Request-Headers", "Authorization, X-Caller")
        .send()
        .await
        .expect("preflight request");
    assert_eq!(resp_opt.status(), 204);
    assert_eq!(
        resp_opt
            .headers()
            .get("access-control-allow-origin")
            .and_then(|v| v.to_str().ok()),
        Some("*")
    );
    assert_eq!(
        resp_opt
            .headers()
            .get("access-control-allow-headers")
            .and_then(|v| v.to_str().ok()),
        Some("Authorization, X-Caller")
    );

    // 7. Unmatched route returns 404 Not Found
    let resp_404 = client
        .get(format!("{base}/api/does-not-exist"))
        .send()
        .await
        .expect("404 request");
    assert_eq!(resp_404.status(), 404);

    // Collect all 7 emitted MockHitEvent records
    let mut hits = Vec::new();
    for _ in 0..7 {
        let ev = tokio::time::timeout(Duration::from_secs(2), events.recv())
            .await
            .expect("hit event timeout")
            .expect("hit channel open");
        hits.push(ev);
    }
    assert_eq!(hits[0].method, "GET");
    assert_eq!(hits[0].path, "/api/users/u42");
    assert_eq!(hits[0].status, 200);
    assert_eq!(hits[0].matched_request_name.as_deref(), Some("Get User"));

    assert_eq!(
        hits[4].matched_request_name.as_deref(),
        Some("Create Order")
    );
    assert_eq!(hits[5].method, "OPTIONS");
    assert_eq!(hits[5].status, 204);
    assert_eq!(hits[5].matched_request_name, None);

    assert_eq!(hits[6].path, "/api/does-not-exist");
    assert_eq!(hits[6].status, 404);
    assert_eq!(hits[6].matched_request_name, None);

    handle.shutdown().await;
}

#[tokio::test]
async fn mock_server_with_cors_disabled_omits_cors_headers() {
    let req = make_request("Ping", Method::Get, "/ping", None, Vec::new());
    let router = MockRouter::compile(
        &Collections::default(),
        &[req],
        &VariableSets::default(),
        None,
        None,
    );
    let (handle, _events) = MockServer::start(
        MockServerConfig {
            port: 0,
            cors: false,
            delay_ms: 0,
            ..MockServerConfig::default()
        },
        router,
    )
    .await
    .expect("start mock server");

    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let resp = client
        .get(format!("{}/ping", handle.url()))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    assert!(resp.headers().get("access-control-allow-origin").is_none());

    let opt = client
        .request(reqwest::Method::OPTIONS, format!("{}/ping", handle.url()))
        .send()
        .await
        .unwrap();
    assert_eq!(opt.status(), 404);

    handle.shutdown().await;
}

#[test]
fn mock_router_supports_affix_params_folder_vars_and_prevents_template_injection() {
    let folder = Folder::new("Files", None);
    let folder_id = folder.id;
    let collections = Collections {
        folders: vec![folder],
    };

    let mut sets = VariableSets::default();
    sets.globals.push(Variable::new("secret", "TOP_SECRET"));
    sets.globals.push(Variable::new("scope_val", "from_global"));
    sets.folders
        .insert(folder_id, vec![Variable::new("scope_val", "from_folder")]);

    let req = make_request(
        "Download File",
        Method::Get,
        "/files/{name}.json",
        Some(folder_id),
        vec![make_example(
            "OK",
            200,
            vec![("Content-Type", "application/json")],
            r#"{"name":"{{$request.path.name}}","scope":"{{scope_val}}"}"#,
        )],
    );

    let router = MockRouter::compile(&collections, &[req], &sets, Some(folder_id), None);

    // Affix segment capture + folder var precedence over global var
    let rendered = router.handle_request("GET", "/files/report.json", None, &[]);
    assert_eq!(rendered.status, 200);
    let body: serde_json::Value = serde_json::from_slice(&rendered.body).unwrap();
    assert_eq!(body["name"], "report");
    assert_eq!(body["scope"], "from_folder");

    // Incoming path param containing {{secret}} must NOT be re-expanded into TOP_SECRET
    let injected = router.handle_request("GET", "/files/%7B%7Bsecret%7D%7D.json", None, &[]);
    assert_eq!(injected.status, 200);
    let injected_body: serde_json::Value = serde_json::from_slice(&injected.body).unwrap();
    assert_eq!(injected_body["name"], "{{secret}}");
}

#[tokio::test]
async fn mock_server_enforces_body_limit_reaps_keepalive_and_counts_dropped_events() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::TcpStream;

    let req = make_request(
        "Ping",
        Method::Get,
        "/ping",
        None,
        vec![make_example("OK", 200, vec![], "pong")],
    );
    let router = MockRouter::compile(
        &Collections::default(),
        &[req],
        &VariableSets::default(),
        None,
        None,
    );

    let (handle, _events) = MockServer::start(
        MockServerConfig {
            port: 0,
            max_request_body_bytes: 64,
            event_channel_capacity: 2,
            shutdown_grace: Duration::from_millis(120),
            ..MockServerConfig::default()
        },
        router.clone(),
    )
    .await
    .unwrap();
    let addr = handle.addr();

    // 1. Oversized request body returns 413 Payload Too Large.
    let client = reqwest::Client::new();
    let big = client
        .post(format!("{}/ping", handle.url()))
        .body("a".repeat(256))
        .send()
        .await
        .unwrap();
    assert_eq!(big.status(), 413);

    // 2. Flood without reading events: server never stalls and dropped_events increments.
    for _ in 0..8 {
        let r = client
            .get(format!("{}/ping", handle.url()))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
    }
    assert!(handle.dropped_events() > 0);

    // 3. Open an idle HTTP/1.1 keep-alive connection and verify shutdown reaps it promptly.
    let mut keep_alive = TcpStream::connect(addr).await.unwrap();
    keep_alive
        .write_all(b"GET /ping HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: keep-alive\r\n\r\n")
        .await
        .unwrap();
    let mut reader = BufReader::new(keep_alive);
    let mut line = String::new();
    reader.read_line(&mut line).await.unwrap();
    assert!(line.contains("200"), "{line}");

    let started = std::time::Instant::now();
    handle.shutdown().await;
    assert!(started.elapsed() < Duration::from_secs(2));

    // 4. Rapid restart on the exact same port succeeds.
    let (handle2, _events2) = MockServer::start(
        MockServerConfig {
            port: addr.port(),
            shutdown_grace: Duration::from_millis(100),
            ..MockServerConfig::default()
        },
        router,
    )
    .await
    .unwrap();
    handle2.shutdown().await;
}
