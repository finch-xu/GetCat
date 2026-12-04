//! 端到端：跑编译好的 `getcat-cli` 二进制，对着 wiremock 发请求。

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
