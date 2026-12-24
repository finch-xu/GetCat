//! 运行器主循环：逐条「合成 → 前置 → 替换 → 发送 → 后置 → 提取写回」，与 app 单请求发送同一套语义
//! （前置写入只在请求确定能发出时提交；提取写进运行用的变量表，后续请求立即可用）。

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::auth::oauth2::TokenStore;
use crate::client_cert::ClientSet;
use crate::folders::Collections;
use crate::folders::effective::compose_with_globals;
use crate::http::{self, HttpResponse, RequestError};
use crate::model::{
    KeyValue, Method, PostOp, PostOpKind, PreOp, PreOpKind, Ulid, Variable, VariableSets,
};
use crate::ops::{self, OpFailure, OpOutcome, PostReport};
use crate::pipeline;
use crate::runner::RunItem;
use crate::script::{self, ScriptRunOutcome};

#[derive(Debug, Clone)]
pub struct RunOptions {
    /// 没有数据文件时的迭代次数（至少 1）。
    pub iterations: u32,
    /// 相邻两个请求之间的等待。
    pub delay: Duration,
    /// 有请求失败就不再发后面的请求。
    pub stop_on_failure: bool,
    /// 数据驱动：每行一次迭代，行里的变量盖过环境。非空时忽略 `iterations`。
    pub data: Vec<Vec<Variable>>,
}

impl Default for RunOptions {
    fn default() -> Self {
        Self {
            iterations: 1,
            delay: Duration::ZERO,
            stop_on_failure: false,
            data: Vec::new(),
        }
    }
}

impl RunOptions {
    pub fn iteration_count(&self) -> u32 {
        if self.data.is_empty() {
            self.iterations.max(1)
        } else {
            u32::try_from(self.data.len()).unwrap_or(u32::MAX)
        }
    }
}

/// 运行所需的上下文。`sets` 会被前置操作与提取改写——运行结束后由调用方决定要不要保留。
pub struct RunEnv {
    pub collections: Collections,
    pub sets: VariableSets,
    pub global_headers: Vec<KeyValue>,
    pub clients: ClientSet,
    pub tokens: Option<TokenStore>,
}

#[derive(Debug, Clone)]
pub struct RequestResult {
    /// 从 0 开始。
    pub iteration: u32,
    pub id: Ulid,
    pub name: String,
    pub method: Method,
    /// 替换变量后的 URL（发出去的那个）。
    pub url: String,
    pub status: Option<u16>,
    pub duration_ms: u64,
    pub body_len: Option<u64>,
    /// 发不出去（URL 非法等）或网络错误。
    pub error: Option<String>,
    pub pre: Vec<(PreOp, OpOutcome)>,
    pub post: Vec<(PostOp, OpOutcome)>,
    pub pre_scripts: Vec<ScriptRunOutcome>,
    pub post_scripts: Vec<ScriptRunOutcome>,
}

impl RequestResult {
    /// 失败 = 发送出错，有前置 / 后置操作失败，或脚本出错 / test 失败。4xx / 5xx 本身不算失败（要算就加断言）。
    pub fn passed(&self) -> bool {
        self.error.is_none()
            && !self
                .pre
                .iter()
                .map(|(_, o)| o)
                .chain(self.post.iter().map(|(_, o)| o))
                .any(|o| matches!(o, OpOutcome::Failed(_)))
            && self
                .pre_scripts
                .iter()
                .chain(self.post_scripts.iter())
                .all(|s| s.error.is_none() && s.failed_tests() == 0)
    }
}

#[derive(Debug, Clone)]
pub enum RunEvent {
    /// 开始发送第 `index` 条（在 `items` 里的下标）。
    Started {
        iteration: u32,
        index: usize,
    },
    Finished(Box<RequestResult>),
}

#[derive(Debug, Clone, Default)]
pub struct RunSummary {
    pub results: Vec<RequestResult>,
    pub iterations: u32,
    pub duration_ms: u64,
    /// 被调用方取消。
    pub cancelled: bool,
    /// 因「失败即停」提前结束。
    pub stopped: bool,
}

impl RunSummary {
    pub fn passed(&self) -> usize {
        self.results.iter().filter(|r| r.passed()).count()
    }

    pub fn failed(&self) -> usize {
        self.results.len() - self.passed()
    }
}

pub async fn run(
    items: &[RunItem],
    opts: &RunOptions,
    env: &mut RunEnv,
    cancel: &AtomicBool,
    mut on_event: impl FnMut(RunEvent),
) -> RunSummary {
    let started = Instant::now();
    let iterations = opts.iteration_count();
    let mut summary = RunSummary {
        iterations,
        ..Default::default()
    };
    let mut first = true;
    'outer: for iteration in 0..iterations {
        let row: &[Variable] = opts
            .data
            .get(iteration as usize)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        for (index, item) in items.iter().enumerate() {
            if !first && !opts.delay.is_zero() {
                tokio::time::sleep(opts.delay).await;
            }
            first = false;
            if cancel.load(Ordering::Relaxed) {
                summary.cancelled = true;
                break 'outer;
            }
            on_event(RunEvent::Started { iteration, index });
            // 发送前后各取一次：前置 / 提取可能改了某个 secret 变量的值
            let mut secrets = secret_values(&env.sets, &env.collections.chain(item.folder));
            let mut result = run_one(item, iteration, row, env).await;
            secrets.extend(secret_values(
                &env.sets,
                &env.collections.chain(item.folder),
            ));
            mask_result(&mut result, secrets);
            let failed = !result.passed();
            summary.results.push(result.clone());
            on_event(RunEvent::Finished(Box::new(result)));
            if failed && opts.stop_on_failure {
                summary.stopped = true;
                break 'outer;
            }
        }
    }
    summary.duration_ms = started.elapsed().as_millis() as u64;
    summary
}

/// 当前生效的、标了 secret 的变量值（全局、文件夹链、激活环境）。
fn secret_values(sets: &VariableSets, chain: &[Ulid]) -> Vec<String> {
    let folders = chain.iter().flat_map(|id| sets.folder_vars(*id));
    let env = sets
        .active_env()
        .map(|e| e.variables.as_slice())
        .unwrap_or(&[]);
    sets.globals
        .iter()
        .chain(folders)
        .chain(env)
        .filter(|v| v.enabled && v.secret && !v.value.is_empty())
        .map(|v| v.value.clone())
        .collect()
}

const MASK: &str = "***";

/// 结果会进 CLI 输出、JSON / JUnit 报告（通常是 CI 日志与产物），把 secret 变量的值换成 `***`。
fn mask_result(result: &mut RequestResult, mut secrets: Vec<String>) {
    if secrets.is_empty() {
        return;
    }
    // 长的先换：一个 secret 是另一个的子串时不会只换掉一半
    secrets.sort_by_key(|s| std::cmp::Reverse(s.len()));
    secrets.dedup();
    let mask = |text: &mut String| {
        for secret in &secrets {
            if text.contains(secret.as_str()) {
                *text = text.replace(secret.as_str(), MASK);
            }
        }
    };
    mask(&mut result.url);
    if let Some(error) = &mut result.error {
        mask(error);
    }
    for (op, outcome) in &mut result.post {
        if let PostOpKind::Assert { expected, .. } = &mut op.kind {
            mask(expected);
        }
        if let OpOutcome::Failed(failure) = outcome {
            match failure {
                OpFailure::Mismatch { actual, expected }
                | OpFailure::UnexpectedContains { actual, expected } => {
                    mask(actual);
                    mask(expected);
                }
                OpFailure::Unexpected { actual } => mask(actual),
                OpFailure::NotNumeric { value } => mask(value),
                OpFailure::InvalidKey(text)
                | OpFailure::PathNotFound(text)
                | OpFailure::HeaderNotFound(text)
                | OpFailure::CookieNotFound(text)
                | OpFailure::InvalidRegex(text)
                | OpFailure::RegexNoMatch(text)
                | OpFailure::InvalidXPath(text)
                | OpFailure::InvalidSchema(text)
                | OpFailure::SchemaMismatch(text) => mask(text),
                _ => {}
            }
        }
    }
    for (op, _) in &mut result.pre {
        let PreOpKind::SetVariable { value, .. } = &mut op.kind;
        mask(value);
    }
    for s in result
        .pre_scripts
        .iter_mut()
        .chain(result.post_scripts.iter_mut())
    {
        if let Some(err) = &mut s.error {
            mask(err);
        }
        for log in &mut s.logs {
            mask(&mut log.message);
        }
        for t in &mut s.tests {
            mask(&mut t.name);
            if let Some(err) = &mut t.error {
                mask(err);
            }
        }
    }
}

async fn run_one(
    item: &RunItem,
    iteration: u32,
    row: &[Variable],
    env: &mut RunEnv,
) -> RequestResult {
    let chain = env.collections.chain(item.folder);
    let (effective, sources) = compose_with_globals(
        item.draft.clone(),
        &env.global_headers,
        &env.collections.config_chain(item.folder),
    );
    let pre_scripts = sources.effective_pre_scripts(&effective.pre_script);
    let post_scripts = sources.effective_post_scripts(&effective.post_script);
    let prepared = pipeline::prepare_send_with_scripts(
        effective,
        &pre_scripts,
        &env.sets,
        &chain,
        env.sets.active_environment,
        row,
        None,
    );
    let mut draft = prepared.resolved.draft;
    let mut result = RequestResult {
        iteration,
        id: item.id,
        name: item.name.clone(),
        method: draft.method,
        url: draft.url.clone(),
        status: None,
        duration_ms: 0,
        body_len: None,
        error: None,
        pre: prepared.pre_results,
        post: Vec::new(),
        pre_scripts: prepared.pre_scripts,
        post_scripts: Vec::new(),
    };
    let post_ops: Vec<PostOp> = std::mem::take(&mut draft.post_ops);
    if let Some(err) = prepared.pre_script_error {
        result.error = Some(RequestError::PreScript(err).to_string());
        result.post = ops::skip_all(&post_ops).results;
        return result;
    }
    let mut req = match http::prepare(&draft) {
        Ok(req) => req,
        Err(e) => {
            // 发不出去：前置写入不提交（与 app 一致）
            result.error = Some(e.to_string());
            result.post = ops::skip_all(&post_ops).results;
            return result;
        }
    };
    if let Some(next) = prepared.next {
        env.sets = next;
    }
    result.url = req.url.to_string();
    req.tokens = env.tokens.clone();
    let client = match env.clients.select(&req.url) {
        // 请求选项（HTTP / TLS 版本等）随请求保存，运行器照样遵守
        Ok(clients) => clients.get(draft.options.client_key()),
        Err(e) => {
            result.error = Some(e.to_string());
            result.post = ops::skip_all(&post_ops).results;
            return result;
        }
    };
    let sent = Instant::now();
    let outcome = http::execute(&client, req, None).await;
    result.duration_ms = sent.elapsed().as_millis() as u64;
    match outcome {
        Ok(HttpResponse { meta, body }) => {
            result.status = Some(meta.status);
            result.body_len = Some(meta.body_len);
            let mut report = if post_ops.iter().any(|o| o.enabled) {
                ops::run_post_ops(&post_ops, &meta, body.memory())
            } else {
                PostReport::default()
            };
            if !post_scripts.is_empty() {
                let script_report = script::run_post_scripts(
                    &post_scripts,
                    &meta,
                    body.memory(),
                    &env.sets,
                    &chain,
                    env.sets.active_environment,
                    row,
                    None,
                );
                report.script_outcomes = script_report.outcomes;
                report.script_mutations = script_report.mutations;
            }
            ops::apply_extracted(&mut report, &mut env.sets, &chain);
            result.post = report.results;
            result.post_scripts = report.script_outcomes;
        }
        Err(e) => {
            result.error = Some(e.to_string());
            result.post = ops::skip_all(&post_ops).results;
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{
        AssertOp, KeyValue, PostOpKind, RequestDraft, RequestSettings, ResponseSource, VarScope,
    };
    use wiremock::matchers::{header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn env() -> RunEnv {
        RunEnv {
            collections: Collections::default(),
            sets: VariableSets::default(),
            global_headers: Vec::new(),
            clients: http::build_client_set(&RequestSettings::default(), None),
            tokens: None,
        }
    }

    fn item(name: &str, url: String) -> RunItem {
        RunItem {
            id: Ulid::generate(),
            name: name.into(),
            draft: RequestDraft {
                url,
                ..Default::default()
            },
            folder: None,
        }
    }

    fn assert_status(code: &str) -> PostOp {
        PostOp {
            enabled: true,
            kind: PostOpKind::Assert {
                subject: ResponseSource::Status,
                op: AssertOp::Equals,
                expected: code.into(),
            },
        }
    }

    #[tokio::test]
    async fn run_executes_in_order_and_extracts_between_requests() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/login"))
            .respond_with(ResponseTemplate::new(200).set_body_string(r#"{"token":"abc"}"#))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/me"))
            .and(header("authorization", "Bearer abc"))
            .respond_with(ResponseTemplate::new(200))
            .mount(&server)
            .await;
        let mut login = item("login", format!("{}/login", server.uri()));
        login.draft.post_ops.push(PostOp {
            enabled: true,
            kind: PostOpKind::Extract {
                scope: VarScope::Global,
                key: "token".into(),
                source: ResponseSource::JsonPath {
                    path: "$.token".into(),
                },
            },
        });
        let mut me = item("me", format!("{}/me", server.uri()));
        me.draft
            .headers
            .push(KeyValue::new("Authorization", "Bearer {{token}}"));
        me.draft.post_ops.push(assert_status("200"));
        let mut env = env();
        let mut events = Vec::new();
        let summary = run(
            &[login, me],
            &RunOptions::default(),
            &mut env,
            &AtomicBool::new(false),
            |e| events.push(e),
        )
        .await;
        assert_eq!(summary.results.len(), 2);
        assert_eq!(summary.failed(), 0, "{:?}", summary.results);
        assert_eq!(summary.results[1].status, Some(200));
        assert_eq!(events.len(), 4);
        assert!(
            env.sets
                .globals
                .iter()
                .any(|v| v.key == "token" && v.value == "abc")
        );
    }

    /// 标了 secret 的变量值不能出现在结果里（CLI 输出与报告会进 CI 日志 / 产物）。
    #[tokio::test]
    async fn secret_values_are_masked_in_results() {
        let server = MockServer::start().await;
        Mock::given(path("/x"))
            .respond_with(ResponseTemplate::new(200).insert_header("x-echo", "s3cr3t-key"))
            .mount(&server)
            .await;
        let mut env = env();
        env.sets.globals.push(Variable {
            secret: true,
            ..Variable::new("apiKey", "s3cr3t-key")
        });
        let mut ok = item("ok", format!("{}/x?key={{{{apiKey}}}}", server.uri()));
        ok.draft.post_ops.push(PostOp {
            enabled: true,
            kind: PostOpKind::Assert {
                subject: ResponseSource::Header {
                    name: "x-echo".into(),
                },
                op: AssertOp::Equals,
                expected: "{{apiKey}}-nope".into(),
            },
        });
        let bad = item("bad", "ht!tp://{{apiKey}}".into());
        let summary = run(
            &[ok, bad],
            &RunOptions::default(),
            &mut env,
            &AtomicBool::new(false),
            |_| {},
        )
        .await;
        let dump = format!("{:?}", summary.results);
        assert!(!dump.contains("s3cr3t"), "{dump}");
        assert!(
            summary.results[0].url.contains("key=***"),
            "{}",
            summary.results[0].url
        );
        assert!(!crate::runner::report::to_json(&summary).contains("s3cr3t"));
        assert!(!crate::runner::report::to_junit(&summary, "s").contains("s3cr3t"));
    }

    #[tokio::test]
    async fn run_iterates_over_data_rows() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200))
            .expect(2)
            .mount(&server)
            .await;
        let opts = RunOptions {
            iterations: 9,
            data: vec![
                vec![Variable::new("id", "1")],
                vec![Variable::new("id", "2")],
            ],
            ..Default::default()
        };
        let summary = run(
            &[item("user", format!("{}/users/{{{{id}}}}", server.uri()))],
            &opts,
            &mut env(),
            &AtomicBool::new(false),
            |_| {},
        )
        .await;
        assert_eq!(summary.iterations, 2);
        let urls: Vec<_> = summary.results.iter().map(|r| r.url.clone()).collect();
        assert!(
            urls[0].ends_with("/users/1") && urls[1].ends_with("/users/2"),
            "{urls:?}"
        );
        assert_eq!(summary.results[1].iteration, 1);
    }

    #[tokio::test]
    async fn stop_on_failure_halts() {
        let server = MockServer::start().await;
        Mock::given(path("/a"))
            .respond_with(ResponseTemplate::new(500))
            .mount(&server)
            .await;
        Mock::given(path("/b"))
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount(&server)
            .await;
        let mut a = item("a", format!("{}/a", server.uri()));
        a.draft.post_ops.push(assert_status("200"));
        let b = item("b", format!("{}/b", server.uri()));
        let opts = RunOptions {
            stop_on_failure: true,
            iterations: 3,
            ..Default::default()
        };
        let summary = run(&[a, b], &opts, &mut env(), &AtomicBool::new(false), |_| {}).await;
        assert!(summary.stopped);
        assert_eq!(summary.results.len(), 1);
        assert_eq!(summary.failed(), 1);
    }

    #[tokio::test]
    async fn assertion_failure_marks_result_failed() {
        let server = MockServer::start().await;
        Mock::given(path("/x"))
            .respond_with(ResponseTemplate::new(404))
            .mount(&server)
            .await;
        let plain = item("plain", format!("{}/x", server.uri()));
        let mut checked = item("checked", format!("{}/x", server.uri()));
        checked.draft.post_ops.push(assert_status("200"));
        let bad = item("bad", "not a url".into());
        let summary = run(
            &[plain, checked, bad],
            &RunOptions::default(),
            &mut env(),
            &AtomicBool::new(false),
            |_| {},
        )
        .await;
        assert!(summary.results[0].passed(), "404 本身不算失败");
        assert!(!summary.results[1].passed());
        assert!(summary.results[2].error.is_some());
        assert_eq!(summary.failed(), 2);
    }

    #[tokio::test]
    async fn cancel_stops_between_requests() {
        let server = MockServer::start().await;
        Mock::given(path("/x"))
            .respond_with(ResponseTemplate::new(200))
            .expect(1)
            .mount(&server)
            .await;
        let cancel = AtomicBool::new(false);
        let items = [
            item("one", format!("{}/x", server.uri())),
            item("two", format!("{}/x", server.uri())),
        ];
        let summary = run(&items, &RunOptions::default(), &mut env(), &cancel, |e| {
            if matches!(e, RunEvent::Finished(_)) {
                cancel.store(true, Ordering::Relaxed);
            }
        })
        .await;
        assert!(summary.cancelled);
        assert_eq!(summary.results.len(), 1);
    }

    #[tokio::test]
    async fn delay_is_applied() {
        let server = MockServer::start().await;
        Mock::given(path("/x"))
            .respond_with(ResponseTemplate::new(200))
            .mount(&server)
            .await;
        let opts = RunOptions {
            delay: Duration::from_millis(150),
            iterations: 2,
            ..Default::default()
        };
        let t = Instant::now();
        let summary = run(
            &[item("x", format!("{}/x", server.uri()))],
            &opts,
            &mut env(),
            &AtomicBool::new(false),
            |_| {},
        )
        .await;
        assert_eq!(summary.results.len(), 2);
        assert!(t.elapsed() >= Duration::from_millis(150));
    }

    #[tokio::test]
    async fn runner_runs_pre_and_post_scripts_chains_vars_and_masks_secrets() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/sign"))
            .and(header(
                "x-sig",
                "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08",
            ))
            .respond_with(ResponseTemplate::new(200).set_body_string(r#"{"next":"tok-abc"}"#))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/next"))
            .and(header("authorization", "Bearer tok-abc"))
            .respond_with(ResponseTemplate::new(200))
            .mount(&server)
            .await;

        let mut env = env();
        let mut sec = Variable::new("api_secret", "test");
        sec.secret = true;
        env.sets.globals.push(sec);

        let mut first = item("sign", format!("{}/sign", server.uri()));
        first.draft.method = Method::Post;
        first.draft.pre_script = crate::model::ScriptSlot {
            enabled: true,
            code: r#"
                const sig = crypto.sha256(vars.get("api_secret"));
                request.setHeader("X-Sig", sig);
                console.log("secret=" + vars.get("api_secret"));
            "#
            .into(),
        };
        first.draft.post_script = crate::model::ScriptSlot {
            enabled: true,
            code: r#"
                test("got token", () => {
                    const data = response.json();
                    expect(data.next).toBe("tok-abc");
                    globals.set("next_tok", data.next);
                });
            "#
            .into(),
        };

        let mut second = item("next", format!("{}/next", server.uri()));
        second
            .draft
            .headers
            .push(KeyValue::new("Authorization", "Bearer {{next_tok}}"));

        let summary = run(
            &[first, second],
            &RunOptions::default(),
            &mut env,
            &AtomicBool::new(false),
            |_| {},
        )
        .await;
        assert_eq!(summary.failed(), 0, "{:?}", summary.results);
        assert_eq!(summary.results[0].post_scripts[0].tests.len(), 1);
        assert!(summary.results[0].post_scripts[0].tests[0].passed);
        assert_eq!(
            summary.results[0].pre_scripts[0].logs[0].message,
            "secret=***"
        );
    }

    #[tokio::test]
    async fn runner_applies_global_headers_with_vars_and_respects_per_request_opt_out() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/with-global"))
            .and(header("x-tenant", "acme"))
            .and(header("x-client", "cli-test"))
            .respond_with(ResponseTemplate::new(200))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/without-tenant"))
            .and(header("x-client", "cli-test"))
            .respond_with(ResponseTemplate::new(200))
            .mount(&server)
            .await;

        let mut env = env();
        env.sets.globals.push(Variable::new("tenant", "acme"));
        env.global_headers = vec![
            KeyValue::new("X-Tenant", "{{tenant}}"),
            KeyValue::new("X-Client", "cli-test"),
        ];

        let first = item("with-global", format!("{}/with-global", server.uri()));
        let mut second = item("without-tenant", format!("{}/without-tenant", server.uri()));
        second.draft.disabled_global_headers = vec!["x-tenant".into()];

        let summary = run(
            &[first, second],
            &RunOptions::default(),
            &mut env,
            &AtomicBool::new(false),
            |_| {},
        )
        .await;
        assert_eq!(summary.failed(), 0, "{:?}", summary.results);
    }
}
