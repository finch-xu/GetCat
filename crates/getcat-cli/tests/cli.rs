//! 端到端：跑编译好的 `getcat-cli` 二进制，对着 wiremock 发请求。
#![allow(clippy::unwrap_used)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use getcat_core::folders::{Collections, Folder};
use getcat_core::model::{
    AssertOp, Environment, PostOp, PostOpKind, RequestDraft, ResponseSource, SavedRequest,
    VarScope, Variable, VariableSets,
};
use getcat_core::store::codec::encode;
use getcat_core::store::{Layout, write_atomic};
use wiremock::matchers::path;
use wiremock::{Mock, MockServer, ResponseTemplate};

struct Fixture {
    dir: tempfile::TempDir,
}

impl Fixture {
    /// 文件夹 `API/Users` 里一条 `GET {{base}}/users`（断言 200 + 提取 `$.id`），环境 `Staging` 提供 base。
    fn new(base: &str) -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let layout = Layout::new(dir.path().to_path_buf());
        layout.ensure().unwrap();
        let api = Folder::new("API", None);
        let users = Folder::new("Users", Some(api.id));
        let users_id = users.id;
        let collections = Collections {
            folders: vec![api, users],
        };
        let mut req = SavedRequest::new(
            "list users",
            RequestDraft {
                url: "{{base}}/users".into(),
                ..Default::default()
            },
        );
        req.folder = Some(users_id);
        req.draft.post_ops = vec![
            PostOp {
                enabled: true,
                kind: PostOpKind::Assert {
                    subject: ResponseSource::Status,
                    op: AssertOp::Equals,
                    expected: "200".into(),
                },
            },
            PostOp {
                enabled: true,
                kind: PostOpKind::Extract {
                    scope: VarScope::Global,
                    key: "uid".into(),
                    source: ResponseSource::JsonPath {
                        path: "$.id".into(),
                    },
                },
            },
        ];
        let env = Environment {
            id: getcat_core::model::Ulid::generate(),
            name: "Staging".into(),
            variables: vec![Variable::new("base", base)],
            color: None,
            protected: false,
            parent_id: None,
        };
        let sets = VariableSets {
            environments: vec![env],
            ..Default::default()
        };
        write_atomic(&layout.collections_path(), &encode(&collections).unwrap()).unwrap();
        write_atomic(&layout.variables_path(), &encode(&sets).unwrap()).unwrap();
        write_atomic(&layout.request_path(req.id), &encode(&req).unwrap()).unwrap();
        Fixture { dir }
    }

    fn root(&self) -> &Path {
        self.dir.path()
    }

    fn run(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_getcat-cli"))
            .arg("run")
            .args(args)
            .arg("--data-dir")
            .arg(self.root())
            .output()
            .unwrap()
    }
}

fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

async fn server(status: u16) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(path("/users"))
        .respond_with(ResponseTemplate::new(status).set_body_string(r#"{"id":7}"#))
        .mount(&server)
        .await;
    server
}

/// 数据目录下所有文件（相对路径 → 内容）。
fn snapshot(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut out = BTreeMap::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).unwrap() {
            let p = entry.unwrap().path();
            if p.is_dir() {
                out.insert(p.strip_prefix(root).unwrap().to_path_buf(), Vec::new());
                stack.push(p);
            } else {
                let bytes = std::fs::read(&p).unwrap();
                out.insert(p.strip_prefix(root).unwrap().to_path_buf(), bytes);
            }
        }
    }
    out
}

#[tokio::test]
async fn cli_runs_folder_and_exits_zero() {
    let server = server(200).await;
    let f = Fixture::new(&server.uri());
    let out = f.run(&["api/users", "--env", "staging"]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}{}",
        stdout(&out),
        stderr(&out)
    );
    let text = stdout(&out);
    assert!(text.contains("list users"), "{text}");
    assert!(text.contains("1 passed, 0 failed"), "{text}");
}

#[tokio::test]
async fn cli_exits_one_on_failed_assertion() {
    let server = server(500).await;
    let f = Fixture::new(&server.uri());
    let out = f.run(&["API/Users", "--env", "Staging"]);
    assert_eq!(
        out.status.code(),
        Some(1),
        "{}{}",
        stdout(&out),
        stderr(&out)
    );
    let text = stdout(&out);
    assert!(text.contains("expected \"200\", got \"500\""), "{text}");
    assert!(text.contains("0 passed, 1 failed"), "{text}");
}

#[tokio::test]
async fn cli_reports_unknown_folder() {
    let f = Fixture::new("http://127.0.0.1:9");
    let out = f.run(&["API/Nope"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(stderr(&out).contains("API/Nope"), "{}", stderr(&out));
    let out = f.run(&["API", "--env", "prod"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(stderr(&out).contains("prod"), "{}", stderr(&out));
    let out = f.run(&["API", "--data", "missing.csv"]);
    assert_eq!(out.status.code(), Some(2));
}

#[tokio::test]
async fn cli_writes_junit_file() {
    let server = server(200).await;
    let f = Fixture::new(&server.uri());
    let report_dir = tempfile::tempdir().unwrap();
    let report = report_dir.path().join("report.xml");
    let out = f.run(&[
        "API",
        "--env",
        "Staging",
        "--reporter",
        "junit",
        "--out",
        report.to_str().unwrap(),
        "--iterations",
        "2",
    ]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let xml = std::fs::read_to_string(&report).unwrap();
    assert!(xml.starts_with("<?xml"), "{xml}");
    assert_eq!(xml.matches("<testcase ").count(), 2, "{xml}");
    assert!(
        xml.contains("tests=\"2\" failures=\"0\" errors=\"0\""),
        "{xml}"
    );
}

#[tokio::test]
async fn cli_json_reporter_writes_to_stdout_with_data_rows() {
    let server = server(200).await;
    let f = Fixture::new(&server.uri());
    let data_dir = tempfile::tempdir().unwrap();
    let data = data_dir.path().join("rows.csv");
    std::fs::write(&data, format!("base\n{0}\n{0}\n{0}\n", server.uri())).unwrap();
    let out = f.run(&[
        "API",
        "--data",
        data.to_str().unwrap(),
        "--reporter",
        "json",
    ]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["iterations"], 3);
    assert_eq!(v["passed"], 3);
}

#[tokio::test]
async fn cli_does_not_modify_data_dir() {
    let server = server(200).await;
    let f = Fixture::new(&server.uri());
    let layout = Layout::new(f.root().to_path_buf());
    // 坏文件：只读加载只报告不隔离
    std::fs::write(layout.drafts_dir().join("broken.json"), b"{oops").unwrap();
    let before = snapshot(f.root());
    let out = f.run(&["API", "--env", "Staging"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert!(stderr(&out).contains("broken.json"), "{}", stderr(&out));
    assert_eq!(snapshot(f.root()), before);
}

#[tokio::test]
async fn cli_skips_websocket_requests_with_a_notice() {
    let server = server(200).await;
    let f = Fixture::new(&server.uri());
    let layout = Layout::new(f.root().to_path_buf());
    let collections: Collections =
        getcat_core::store::codec::decode(&std::fs::read(layout.collections_path()).unwrap())
            .unwrap();
    let folder = collections
        .folders
        .iter()
        .find(|x| x.name == "API")
        .unwrap()
        .id;
    let mut ws = SavedRequest::new(
        "feed",
        RequestDraft {
            url: "wss://example.invalid/feed".into(),
            ..Default::default()
        },
    );
    ws.folder = Some(folder);
    write_atomic(&layout.request_path(ws.id), &encode(&ws).unwrap()).unwrap();
    let out = f.run(&["API", "--env", "Staging"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert!(stderr(&out).contains("Skipped 1"), "{}", stderr(&out));
}

#[tokio::test]
async fn cli_runs_external_workspace_with_pq_encrypted_team_secret_and_cli_secret() {
    use getcat_core::crypto::{
        HybridKemKeyPair,
        vault::{TeamSecretEntry, TeamSecrets},
    };
    use getcat_core::model::{AuthConfig, KeyValue};
    use getcat_core::store::{FolderFile, GlobalsFile};
    use wiremock::matchers::{header, method, path};

    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/secure"))
        .and(header("authorization", "Bearer pq-team-tok"))
        .and(header("x-ci-key", "ci-secret-42"))
        .respond_with(ResponseTemplate::new(200).set_body_string("ok"))
        .mount(&server)
        .await;

    let dir = tempfile::tempdir().unwrap();
    let ws_dir = dir.path().join("repo/.getcat");
    let layout = Layout::split(ws_dir.clone(), ws_dir.clone(), true);
    layout.ensure().unwrap();

    let folder = Folder::new("Orders", None);
    let mut req = SavedRequest::new(
        "Secure Check",
        RequestDraft {
            url: format!("{}/secure", server.uri()),
            auth: AuthConfig::Bearer {
                token: "{{TEAM_TOKEN}}".into(),
            },
            headers: vec![KeyValue::new("X-CI-Key", "{{CI_KEY}}")],
            ..Default::default()
        },
    );
    req.folder = Some(folder.id);

    write_atomic(
        &layout.folder_path(folder.id),
        &encode(&FolderFile {
            folder,
            variables: Vec::new(),
        })
        .unwrap(),
    )
    .unwrap();
    write_atomic(
        &layout.globals_path(),
        &encode(&GlobalsFile::default()).unwrap(),
    )
    .unwrap();
    write_atomic(&layout.request_path(req.id), &encode(&req).unwrap()).unwrap();

    // Encrypt TEAM_TOKEN into secrets.shared.enc for the CI post-quantum identity.
    let ci_identity = HybridKemKeyPair::generate().unwrap();
    let ci_id = getcat_core::model::Ulid::generate();
    let ws_id = getcat_core::model::Ulid::generate();
    let mut team = TeamSecrets::default();
    team.globals.push(TeamSecretEntry {
        key: "TEAM_TOKEN".into(),
        value: "pq-team-tok".into(),
        allowed_hosts: Vec::new(),
        conceal_in_ui: true,
        description: String::new(),
    });
    team.save_encrypted(
        &layout.secrets_shared_path(),
        ws_id,
        &[(ci_id, ci_identity.public_key_bytes().to_vec())],
        true,
    )
    .unwrap();

    let id_file = dir.path().join("ci-identity.key");
    std::fs::write(&id_file, &*ci_identity.to_secret_bytes().unwrap()).unwrap();

    let out = Command::new(env!("CARGO_BIN_EXE_getcat-cli"))
        .args([
            "run",
            "Orders",
            "--workspace",
            ws_dir.to_str().unwrap(),
            "--identity-file",
            id_file.to_str().unwrap(),
            "--secret",
            "CI_KEY=ci-secret-42",
        ])
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "stdout={} stderr={}",
        stdout(&out),
        stderr(&out)
    );
}

#[tokio::test]
async fn cli_enforces_team_secret_allowed_hosts_per_request() {
    use getcat_core::crypto::{
        HybridKemKeyPair,
        vault::{TeamSecretEntry, TeamSecrets},
    };
    use getcat_core::model::{KeyValue, Method};
    use getcat_core::store::{FolderFile, GlobalsFile};

    let trusted = MockServer::start().await;
    Mock::given(path("/ok"))
        .and(wiremock::matchers::header("x-team", "scoped-secret-xyz"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&trusted)
        .await;

    let untrusted = MockServer::start().await;
    Mock::given(path("/blocked"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&untrusted)
        .await;

    let dir = tempfile::tempdir().unwrap();
    let ws_dir = dir.path().join("team-ws");
    let layout = Layout::split(ws_dir.clone(), ws_dir.clone(), true);
    layout.ensure().unwrap();

    let folder = Folder::new("Scoped", None);
    let folder_id = folder.id;
    let mut blocked_req = SavedRequest::new(
        "01-Untrusted",
        RequestDraft {
            method: Method::Get,
            url: format!(
                "{}/blocked",
                untrusted.uri().replace("127.0.0.1", "localhost")
            ),
            headers: vec![KeyValue::new("X-Team", "{{SCOPED_KEY}}")],
            ..Default::default()
        },
    );
    blocked_req.folder = Some(folder_id);
    let mut allowed_req = SavedRequest::new(
        "02-Trusted",
        RequestDraft {
            method: Method::Get,
            url: format!("{}/ok", trusted.uri()),
            headers: vec![KeyValue::new("X-Team", "{{SCOPED_KEY}}")],
            ..Default::default()
        },
    );
    allowed_req.folder = Some(folder_id);

    write_atomic(
        &layout.folder_path(folder_id),
        &encode(&FolderFile {
            folder,
            variables: Vec::new(),
        })
        .unwrap(),
    )
    .unwrap();
    write_atomic(
        &layout.globals_path(),
        &encode(&GlobalsFile::default()).unwrap(),
    )
    .unwrap();
    write_atomic(
        &layout.request_path(blocked_req.id),
        &encode(&blocked_req).unwrap(),
    )
    .unwrap();
    write_atomic(
        &layout.request_path(allowed_req.id),
        &encode(&allowed_req).unwrap(),
    )
    .unwrap();

    let ci_identity = HybridKemKeyPair::generate().unwrap();
    let mut team = TeamSecrets::default();
    team.globals.push(TeamSecretEntry {
        key: "SCOPED_KEY".into(),
        value: "scoped-secret-xyz".into(),
        allowed_hosts: vec!["127.0.0.1".into()],
        conceal_in_ui: true,
        description: String::new(),
    });
    team.save_encrypted(
        &layout.secrets_shared_path(),
        getcat_core::model::Ulid::generate(),
        &[(
            getcat_core::model::Ulid::generate(),
            ci_identity.public_key_bytes().to_vec(),
        )],
        true,
    )
    .unwrap();

    let id_file = dir.path().join("ci-identity.key");
    std::fs::write(&id_file, &*ci_identity.to_secret_bytes().unwrap()).unwrap();

    let out = Command::new(env!("CARGO_BIN_EXE_getcat-cli"))
        .args([
            "run",
            "Scoped",
            "--workspace",
            ws_dir.to_str().unwrap(),
            "--identity-file",
            id_file.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "stdout={} stderr={}",
        stdout(&out),
        stderr(&out)
    );

    let untrusted_hits = untrusted.received_requests().await.unwrap();
    assert_eq!(untrusted_hits.len(), 1);
    let leaked = untrusted_hits[0]
        .headers
        .get("x-team")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(
        !leaked.contains("scoped-secret-xyz"),
        "CLI leaked host-restricted team secret to disallowed host: {leaked:?}"
    );
    let trusted_hits = trusted.received_requests().await.unwrap();
    assert_eq!(trusted_hits.len(), 1);
}

#[tokio::test]
async fn cli_runs_js_pre_and_post_scripts_and_reports_failing_test() {
    let server = MockServer::start().await;
    Mock::given(path("/signed"))
        .and(wiremock::matchers::header("x-cli-sig", "hello-signed"))
        .respond_with(ResponseTemplate::new(200).set_body_string(r#"{"ok":true}"#))
        .mount(&server)
        .await;

    let dir = tempfile::tempdir().unwrap();
    let layout = Layout::new(dir.path().to_path_buf());
    layout.ensure().unwrap();
    let folder = Folder::new("Scripts", None);
    let folder_id = folder.id;
    let collections = Collections {
        folders: vec![folder],
    };
    let mut req = SavedRequest::new(
        "check",
        RequestDraft {
            url: format!("{}/signed", server.uri()),
            pre_script: getcat_core::model::ScriptSlot {
                enabled: true,
                code: "request.setHeader('X-Cli-Sig', 'hello-signed');".into(),
            },
            post_script: getcat_core::model::ScriptSlot {
                enabled: true,
                code: r#"
                    test("body ok is true", () => {
                        expect(response.json().ok).toBe(true);
                    });
                "#
                .into(),
            },
            ..Default::default()
        },
    );
    req.folder = Some(folder_id);
    write_atomic(&layout.collections_path(), &encode(&collections).unwrap()).unwrap();
    write_atomic(
        &layout.variables_path(),
        &encode(&VariableSets::default()).unwrap(),
    )
    .unwrap();
    write_atomic(&layout.request_path(req.id), &encode(&req).unwrap()).unwrap();

    let out = Command::new(env!("CARGO_BIN_EXE_getcat-cli"))
        .args(["run", "Scripts", "--reporter", "json", "--data-dir"])
        .arg(dir.path())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "stdout={}", stdout(&out));
    let json: serde_json::Value = serde_json::from_str(&stdout(&out)).unwrap();
    assert_eq!(json["passed"], 1);
    assert_eq!(json["results"][0]["checks"][0]["name"], "body ok is true");
    assert_eq!(json["results"][0]["checks"][0]["outcome"], "passed");

    // Failing test flips exit code to 1 without touching disk.
    req.draft.post_script.code = "test('must fail', () => { expect(1).toBe(2); });".into();
    write_atomic(&layout.request_path(req.id), &encode(&req).unwrap()).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_getcat-cli"))
        .args(["run", "Scripts", "--data-dir"])
        .arg(dir.path())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1), "stdout={}", stdout(&out));
    assert!(
        stdout(&out).contains("must fail"),
        "stdout={}",
        stdout(&out)
    );
}

#[tokio::test]
async fn cli_sends_workspace_global_headers_from_workspace_meta() {
    use getcat_core::model::{KeyValue, Variable};
    use getcat_core::workspace::WorkspaceMeta;

    let server = MockServer::start().await;
    Mock::given(path("/ping"))
        .and(wiremock::matchers::header("x-tenant", "team-alpha"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;

    let dir = tempfile::tempdir().unwrap();
    let layout = Layout::new(dir.path().to_path_buf());
    layout.ensure().unwrap();
    let folder = Folder::new("API", None);
    let folder_id = folder.id;
    let collections = Collections {
        folders: vec![folder],
    };
    let mut meta = WorkspaceMeta::new_unsigned(getcat_core::model::Ulid::generate(), "CLI WS");
    meta.default_request.headers = vec![KeyValue::new("X-Tenant", "{{tenant}}")];
    let mut sets = VariableSets::default();
    sets.globals.push(Variable::new("tenant", "team-alpha"));

    let mut req = SavedRequest::new(
        "ping",
        RequestDraft {
            url: format!("{}/ping", server.uri()),
            ..Default::default()
        },
    );
    req.folder = Some(folder_id);
    write_atomic(&layout.workspace_meta_path(), &encode(&meta).unwrap()).unwrap();
    write_atomic(&layout.collections_path(), &encode(&collections).unwrap()).unwrap();
    write_atomic(&layout.variables_path(), &encode(&sets).unwrap()).unwrap();
    write_atomic(&layout.request_path(req.id), &encode(&req).unwrap()).unwrap();

    let out = Command::new(env!("CARGO_BIN_EXE_getcat-cli"))
        .args(["run", "API", "--data-dir"])
        .arg(dir.path())
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "stdout={}\nstderr={}",
        stdout(&out),
        stderr(&out)
    );
}

#[tokio::test]
async fn cli_runs_single_request_by_name_and_id() {
    let server = server(200).await;
    let f = Fixture::new(&server.uri());

    // By name (case-insensitive)
    let out = f.run(&["--request", "LIST USERS", "--env", "staging"]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stdout={}\nstderr={}",
        stdout(&out),
        stderr(&out)
    );
    assert!(stdout(&out).contains("1 passed, 0 failed"));

    // Extract saved request ID from requests/ directory and run by ULID.
    let req_id = std::fs::read_dir(f.root().join("requests"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path()
        .file_stem()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let out_id = f.run(&["--request", &req_id, "--env", "staging"]);
    assert_eq!(
        out_id.status.code(),
        Some(0),
        "stdout={}\nstderr={}",
        stdout(&out_id),
        stderr(&out_id)
    );
    assert!(stdout(&out_id).contains("1 passed, 0 failed"));
}

#[tokio::test]
async fn cli_html_reporter_writes_self_contained_report_and_stays_readonly() {
    let server = server(200).await;
    let f = Fixture::new(&server.uri());
    let before = snapshot(f.root());

    let report_dir = tempfile::tempdir().unwrap();
    let html_file = report_dir.path().join("report.html");
    let out = f.run(&[
        "API/Users",
        "--env",
        "Staging",
        "--reporter",
        "html",
        "--out",
        html_file.to_str().unwrap(),
    ]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stdout={}\nstderr={}",
        stdout(&out),
        stderr(&out)
    );
    let html = std::fs::read_to_string(&html_file).unwrap();
    assert!(html.starts_with("<!DOCTYPE html>"), "{html}");
    assert!(html.contains("prefers-color-scheme: dark"));
    assert!(html.contains("API/Users"));
    assert!(html.contains("list users"));
    assert!(!html.contains("src=\"http"));
    assert!(!html.contains("href=\"http"));
    assert_eq!(snapshot(f.root()), before);

    // Also verify stdout mode prints pure HTML.
    let out_stdout = f.run(&["API/Users", "--env", "Staging", "--reporter", "html"]);
    assert_eq!(out_stdout.status.code(), Some(0));
    assert!(stdout(&out_stdout).starts_with("<!DOCTYPE html>"));
}

#[tokio::test]
async fn cli_load_test_concurrency_and_duration_with_json_and_html_reports() {
    let server = server(200).await;
    let f = Fixture::new(&server.uri());
    let before = snapshot(f.root());

    // Concurrency + explicit iterations -> JSON load test summary.
    let out = f.run(&[
        "API/Users",
        "--env",
        "Staging",
        "--concurrency",
        "4",
        "--iterations",
        "12",
        "--reporter",
        "json",
    ]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stdout={}\nstderr={}",
        stdout(&out),
        stderr(&out)
    );
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["total_requests"], 12);
    assert_eq!(v["succeeded"], 12);
    assert_eq!(v["failed"], 0);
    assert_eq!(v["status_counts"]["200"], 12);
    assert!(v["rps"].as_f64().unwrap_or(0.0) > 0.0);
    assert!(v["latency_p50_ms"].as_f64().is_some());
    assert!(v["latency_p95_ms"].as_f64().is_some());
    assert!(v["latency_p99_ms"].as_f64().is_some());

    // Duration-based load test with HTML report output.
    let report_dir = tempfile::tempdir().unwrap();
    let html_file = report_dir.path().join("loadtest.html");
    let out_dur = f.run(&[
        "API/Users",
        "--env",
        "Staging",
        "--concurrency",
        "2",
        "--duration",
        "1",
        "--reporter",
        "html",
        "--out",
        html_file.to_str().unwrap(),
    ]);
    assert_eq!(
        out_dur.status.code(),
        Some(0),
        "stdout={}\nstderr={}",
        stdout(&out_dur),
        stderr(&out_dur)
    );
    let html = std::fs::read_to_string(&html_file).unwrap();
    assert!(html.starts_with("<!DOCTYPE html>"));
    assert!(html.contains("GetCat Load Test Report"));
    assert!(html.contains("Latency Percentiles"));
    assert_eq!(snapshot(f.root()), before);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cli_runs_unary_grpc_and_skips_streaming_grpc_in_folder_and_single_request() {
    use getcat_core::grpc::encode_grpc_frame;
    use getcat_core::model::{GrpcSettings, RequestKind};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    let dir = tempfile::tempdir().unwrap();
    let proto_path = dir.path().join("greet.proto");
    std::fs::write(
        &proto_path,
        r#"
        syntax = "proto3";
        package cli.v1;
        message HelloReq { string name = 1; }
        message HelloRep { string greeting = 1; }
        service Greeter {
          rpc SayHello (HelloReq) returns (HelloRep);
          rpc Watch (HelloReq) returns (stream HelloRep);
        }
        "#,
    )
    .unwrap();

    // Minimal pure-tokio HTTP/2 cleartext (h2c) unary gRPC responder (no extra dev-deps).
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        fn h2_frame(ty: u8, flags: u8, stream_id: u32, payload: &[u8]) -> Vec<u8> {
            let len = payload.len() as u32;
            let mut out = Vec::with_capacity(9 + payload.len());
            out.push(((len >> 16) & 0xff) as u8);
            out.push(((len >> 8) & 0xff) as u8);
            out.push((len & 0xff) as u8);
            out.push(ty);
            out.push(flags);
            out.extend_from_slice(&(stream_id & 0x7fff_ffff).to_be_bytes());
            out.extend_from_slice(payload);
            out
        }
        fn hpack_literal(name: &[u8], value: &[u8]) -> Vec<u8> {
            let mut out = Vec::with_capacity(3 + name.len() + value.len());
            out.push(0x00); // Literal Header Field without Indexing — New Name
            out.push(name.len() as u8);
            out.extend_from_slice(name);
            out.push(value.len() as u8);
            out.extend_from_slice(value);
            out
        }

        while let Ok((mut tcp, _)) = listener.accept().await {
            tokio::spawn(async move {
                let mut preface = [0u8; 24];
                if tcp.read_exact(&mut preface).await.is_err() {
                    return;
                }
                // Send empty server SETTINGS frame.
                let _ = tcp.write_all(&h2_frame(0x04, 0x00, 0, &[])).await;
                let _ = tcp.flush().await;

                loop {
                    let mut hdr = [0u8; 9];
                    if tcp.read_exact(&mut hdr).await.is_err() {
                        return;
                    }
                    let len =
                        ((hdr[0] as usize) << 16) | ((hdr[1] as usize) << 8) | (hdr[2] as usize);
                    let ty = hdr[3];
                    let flags = hdr[4];
                    let stream_id =
                        u32::from_be_bytes([hdr[5], hdr[6], hdr[7], hdr[8]]) & 0x7fff_ffff;
                    let mut payload = vec![0u8; len];
                    if len > 0 && tcp.read_exact(&mut payload).await.is_err() {
                        return;
                    }
                    if ty == 0x04 && (flags & 0x01) == 0 {
                        // ACK client SETTINGS.
                        let _ = tcp.write_all(&h2_frame(0x04, 0x01, 0, &[])).await;
                        let _ = tcp.flush().await;
                    } else if stream_id > 0 && (ty == 0x00 || ty == 0x01) && (flags & 0x01) != 0 {
                        // Client finished sending the unary request; reply with HelloRep { greeting: "hello" }.
                        let mut resp_hdrs = vec![0x88]; // :status: 200 (HPACK static index 8)
                        resp_hdrs.extend(hpack_literal(b"content-type", b"application/grpc"));
                        let _ = tcp
                            .write_all(&h2_frame(0x01, 0x04, stream_id, &resp_hdrs))
                            .await;

                        let mut reply_pb = vec![0x0a, 5];
                        reply_pb.extend_from_slice(b"hello");
                        let grpc_frame = encode_grpc_frame(&reply_pb, false).unwrap();
                        let _ = tcp
                            .write_all(&h2_frame(0x00, 0x00, stream_id, &grpc_frame))
                            .await;

                        let trailers = hpack_literal(b"grpc-status", b"0");
                        let _ = tcp
                            .write_all(&h2_frame(0x01, 0x05, stream_id, &trailers))
                            .await;
                        let _ = tcp.flush().await;
                    }
                }
            });
        }
    });

    let layout = Layout::new(dir.path().to_path_buf());
    layout.ensure().unwrap();
    let folder = Folder::new("RPC", None);
    let folder_id = folder.id;
    let collections = Collections {
        folders: vec![folder],
    };

    let mut unary_req = SavedRequest::new(
        "SayHello",
        RequestDraft {
            kind: RequestKind::Grpc,
            url: format!("grpc://{addr}"),
            grpc: GrpcSettings {
                proto_files: vec![proto_path.clone()],
                service: "cli.v1.Greeter".into(),
                method: "SayHello".into(),
                message: r#"{"name":"world"}"#.into(),
                ..Default::default()
            },
            post_ops: vec![PostOp {
                enabled: true,
                kind: PostOpKind::Assert {
                    subject: ResponseSource::JsonPath {
                        path: "$.greeting".into(),
                    },
                    op: AssertOp::Equals,
                    expected: "hello".into(),
                },
            }],
            ..Default::default()
        },
    );
    unary_req.folder = Some(folder_id);

    let mut stream_req = SavedRequest::new(
        "WatchStream",
        RequestDraft {
            kind: RequestKind::Grpc,
            url: format!("grpc://{addr}"),
            grpc: GrpcSettings {
                proto_files: vec![proto_path],
                service: "cli.v1.Greeter".into(),
                method: "Watch".into(),
                ..Default::default()
            },
            ..Default::default()
        },
    );
    stream_req.folder = Some(folder_id);

    write_atomic(&layout.collections_path(), &encode(&collections).unwrap()).unwrap();
    write_atomic(
        &layout.variables_path(),
        &encode(&VariableSets::default()).unwrap(),
    )
    .unwrap();
    write_atomic(
        &layout.request_path(unary_req.id),
        &encode(&unary_req).unwrap(),
    )
    .unwrap();
    write_atomic(
        &layout.request_path(stream_req.id),
        &encode(&stream_req).unwrap(),
    )
    .unwrap();

    // Folder run executes unary gRPC and skips streaming gRPC with a clear notice.
    let out_folder = Command::new(env!("CARGO_BIN_EXE_getcat-cli"))
        .args(["run", "RPC", "--data-dir"])
        .arg(dir.path())
        .output()
        .unwrap();
    assert_eq!(
        out_folder.status.code(),
        Some(0),
        "stdout={}\nstderr={}",
        stdout(&out_folder),
        stderr(&out_folder)
    );
    assert!(stdout(&out_folder).contains("1 passed, 0 failed"));
    assert!(
        stderr(&out_folder).contains("Skipped 1 streaming gRPC"),
        "stderr={}",
        stderr(&out_folder)
    );

    // Single --request executes unary gRPC.
    let out_single = Command::new(env!("CARGO_BIN_EXE_getcat-cli"))
        .args(["run", "--request", "SayHello", "--data-dir"])
        .arg(dir.path())
        .output()
        .unwrap();
    assert_eq!(
        out_single.status.code(),
        Some(0),
        "stdout={}\nstderr={}",
        stdout(&out_single),
        stderr(&out_single)
    );
    assert!(stdout(&out_single).contains("1 passed, 0 failed"));

    // Single --request rejects streaming gRPC with exit code 2.
    let out_stream = Command::new(env!("CARGO_BIN_EXE_getcat-cli"))
        .args(["run", "--request", "WatchStream", "--data-dir"])
        .arg(dir.path())
        .output()
        .unwrap();
    assert_eq!(out_stream.status.code(), Some(2));
    assert!(
        stderr(&out_stream).contains("streaming"),
        "stderr={}",
        stderr(&out_stream)
    );
}
