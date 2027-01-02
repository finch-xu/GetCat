//! 运行器主循环：逐条「合成 → 前置 → 替换 → 发送 → 后置 → 提取写回」，与 app 单请求发送同一套语义
//! （前置写入只在请求确定能发出时提交；提取写进运行用的变量表，后续请求立即可用）。

use std::borrow::Cow;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::auth::oauth2::TokenStore;
use crate::client_cert::ClientSet;
use crate::folders::Collections;
use crate::folders::effective::compose_with_globals;
use crate::grpc::{self, GrpcCallRequest, GrpcSchema};
use crate::http::{self, HttpResponse, RequestError};
use crate::model::{
    ApiKeyLocation, AssertOp, AuthConfig, KeyValue, Method, PostOp, PostOpKind, PreOp, PreOpKind,
    ProxySettings, RequestDraft, RequestKind, ResponseMeta, ResponseSource, Ulid, Variable,
    VariableSets,
};
use crate::ops::{self, OpFailure, OpOutcome, PostReport};
use crate::pipeline;
use crate::runner::RunItem;
use crate::script::{self, NextRequestDirective, ScriptRunOutcome};

/// Hard cap on executed requests per iteration to prevent infinite `runner.setNextRequest` loops.
pub const MAX_STEPS_PER_ITERATION: usize = 500;

const DEFAULT_GRPC_TIMEOUT: Duration = Duration::from_secs(30);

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
    /// Block mutating HTTP methods (POST/PUT/PATCH/DELETE) when the active environment is marked
    /// `protected`, enforced after pre-request scripts run (used by MCP folder runs).
    pub block_protected_mutations: bool,
}

impl Default for RunOptions {
    fn default() -> Self {
        Self {
            iterations: 1,
            delay: Duration::ZERO,
            stop_on_failure: false,
            data: Vec::new(),
            block_protected_mutations: false,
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
#[derive(Clone)]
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
    Finished(Arc<RequestResult>),
}

#[derive(Debug, Clone, Default)]
pub struct RunSummary {
    pub results: Vec<Arc<RequestResult>>,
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
        if items.is_empty() {
            continue;
        }
        let row: &[Variable] = opts
            .data
            .get(iteration as usize)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let mut index: usize = 0;
        let mut steps: usize = 0;
        while index < items.len() {
            let item = &items[index];
            if !first && !opts.delay.is_zero() {
                tokio::time::sleep(opts.delay).await;
            }
            first = false;
            if cancel.load(Ordering::Relaxed) {
                summary.cancelled = true;
                break 'outer;
            }
            on_event(RunEvent::Started { iteration, index });
            // Capture secrets both before and after execution because pre/post ops may update them.
            let mut secrets = secret_values(&env.sets, &env.collections.chain(item.folder));
            let mut exec = execute_item(
                item,
                iteration,
                row,
                &env.collections,
                &env.global_headers,
                &env.clients,
                env.tokens.as_ref(),
                VarsAccess::Mutable(&mut env.sets),
                None,
                opts.block_protected_mutations,
            )
            .await;
            steps += 1;

            let mut break_iteration = false;
            let next_index = match exec.next_request {
                None => {
                    let next = index + 1;
                    if next < items.len() { Some(next) } else { None }
                }
                Some(NextRequestDirective::Stop) => {
                    break_iteration = true;
                    None
                }
                Some(NextRequestDirective::Target(ref target)) => {
                    match resolve_next_target(items, target) {
                        Some(target_idx) => Some(target_idx),
                        None => {
                            if exec.result.error.is_none() {
                                exec.result.error = Some(format!(
                                    "runner.setNextRequest target \"{target}\" not found"
                                ));
                            }
                            break_iteration = true;
                            None
                        }
                    }
                }
            };

            if !break_iteration && next_index.is_some() && steps >= MAX_STEPS_PER_ITERATION {
                if exec.next_request.is_some() && exec.result.error.is_none() {
                    exec.result.error = Some(format!(
                        "runner.setNextRequest loop guard reached (max {MAX_STEPS_PER_ITERATION} steps per iteration)"
                    ));
                }
                break_iteration = true;
            }

            secrets.extend(secret_values(
                &env.sets,
                &env.collections.chain(item.folder),
            ));
            mask_result(&mut exec.result, secrets);
            let failed = !exec.result.passed();
            let result = Arc::new(exec.result);
            summary.results.push(Arc::clone(&result));
            on_event(RunEvent::Finished(result));
            if failed && opts.stop_on_failure {
                summary.stopped = true;
                break 'outer;
            }
            if break_iteration {
                break;
            }
            match next_index {
                Some(next) => index = next,
                None => break,
            }
        }
    }
    summary.duration_ms = started.elapsed().as_millis() as u64;
    summary
}

fn resolve_next_target(items: &[RunItem], target: &str) -> Option<usize> {
    let trimmed = target.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(id) = trimmed.parse::<Ulid>()
        && let Some(pos) = items.iter().position(|item| item.id == id)
    {
        return Some(pos);
    }
    items
        .iter()
        .position(|item| item.name.trim().eq_ignore_ascii_case(trimmed))
}

/// 当前生效的、标了 secret 的变量值（全局、文件夹链、激活环境）。
pub(crate) fn secret_values(sets: &VariableSets, chain: &[Ulid]) -> Vec<String> {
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

/// 结果会进 CLI 输出、JSON / JUnit / HTML 报告（通常是 CI 日志与产物），把 secret 变量的值换成 `***`。
pub(crate) fn mask_result(result: &mut RequestResult, mut secrets: Vec<String>) {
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

pub(crate) enum VarsAccess<'a> {
    Mutable(&'a mut VariableSets),
    ReadOnly(&'a VariableSets),
}

impl VarsAccess<'_> {
    fn as_ref(&self) -> &VariableSets {
        match self {
            Self::Mutable(sets) => sets,
            Self::ReadOnly(sets) => sets,
        }
    }
}

pub(crate) struct ExecutionOutcome {
    pub result: RequestResult,
    pub next_request: Option<NextRequestDirective>,
    pub latency_ms: f64,
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn execute_item(
    item: &RunItem,
    iteration: u32,
    row: &[Variable],
    collections: &Collections,
    global_headers: &[KeyValue],
    clients: &ClientSet,
    tokens: Option<&TokenStore>,
    vars: VarsAccess<'_>,
    precompiled_grpc_schema: Option<&GrpcSchema>,
    block_protected_mutations: bool,
) -> ExecutionOutcome {
    if item.draft.resolved_kind() == RequestKind::Grpc {
        execute_grpc_item(
            item,
            iteration,
            row,
            collections,
            global_headers,
            vars,
            precompiled_grpc_schema,
        )
        .await
    } else {
        execute_http_item(
            item,
            iteration,
            row,
            collections,
            global_headers,
            clients,
            tokens,
            vars,
            block_protected_mutations,
        )
        .await
    }
}

fn post_op_needs_body(op: &PostOp) -> bool {
    if !op.enabled {
        return false;
    }
    let source = match &op.kind {
        PostOpKind::Extract { source, .. } => source,
        PostOpKind::Assert { subject, op, .. } => {
            if matches!(op, AssertOp::JsonSchema) {
                return true;
            }
            subject
        }
    };
    matches!(
        source,
        ResponseSource::JsonPath { .. }
            | ResponseSource::BodyText
            | ResponseSource::Regex { .. }
            | ResponseSource::XPath { .. }
    )
}

#[allow(clippy::too_many_arguments)]
async fn execute_http_item(
    item: &RunItem,
    iteration: u32,
    row: &[Variable],
    collections: &Collections,
    global_headers: &[KeyValue],
    clients: &ClientSet,
    tokens: Option<&TokenStore>,
    mut vars: VarsAccess<'_>,
    block_protected_mutations: bool,
) -> ExecutionOutcome {
    let chain = collections.chain(item.folder);
    let (effective, sources) = compose_with_globals(
        item.draft.clone(),
        global_headers,
        &collections.config_chain(item.folder),
    );
    let pre_scripts = sources.effective_pre_scripts(&effective.pre_script);
    let post_scripts = sources.effective_post_scripts(&effective.post_script);
    let active_env = vars.as_ref().active_environment;
    let prepared = pipeline::prepare_send_with_scripts(
        effective,
        &pre_scripts,
        vars.as_ref(),
        &chain,
        active_env,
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
        return ExecutionOutcome {
            result,
            next_request: None,
            latency_ms: 0.0,
        };
    }
    if block_protected_mutations
        && matches!(
            draft.method,
            Method::Post | Method::Put | Method::Patch | Method::Delete
        )
        && let Some(env_name) = vars.as_ref().protected_env_name(active_env)
    {
        result.error = Some(format!(
            "blocked mutating {} request against protected environment \"{env_name}\" (pass --allow-protected to override)",
            draft.method.as_str()
        ));
        result.post = ops::skip_all(&post_ops).results;
        return ExecutionOutcome {
            result,
            next_request: None,
            latency_ms: 0.0,
        };
    }
    let mut req = match http::prepare(&draft) {
        Ok(req) => req,
        Err(e) => {
            // Do not commit pre-op variable writes if the request cannot be built.
            result.error = Some(e.to_string());
            result.post = ops::skip_all(&post_ops).results;
            return ExecutionOutcome {
                result,
                next_request: None,
                latency_ms: 0.0,
            };
        }
    };
    let local_sets_override = match (&mut vars, prepared.next) {
        (VarsAccess::Mutable(sets), Some(next)) => {
            **sets = next;
            None
        }
        (VarsAccess::ReadOnly(_), Some(next)) => Some(next),
        (_, None) => None,
    };
    result.url = req.url.to_string();
    req.tokens = tokens.cloned();
    let mut resolved_options = draft.options.clone();
    if resolved_options.uses_network_variables() {
        let effective_sets = local_sets_override.as_ref().unwrap_or(vars.as_ref());
        let ctx = effective_sets.context(&chain).with_overlay(row);
        let mut resolver = crate::vars::Resolver::new(&ctx);
        resolved_options.resolve_network_variables(&mut resolver);
    }
    let client = match clients.select(&req.url) {
        // Respect per-request client options (HTTP/TLS/DNS/proxy/hosts overrides).
        Ok(clients) => clients.get(resolved_options.client_key()),
        Err(e) => {
            result.error = Some(e.to_string());
            result.post = ops::skip_all(&post_ops).results;
            return ExecutionOutcome {
                result,
                next_request: None,
                latency_ms: 0.0,
            };
        }
    };
    let sent = Instant::now();
    let needs_body = !post_scripts.is_empty() || post_ops.iter().any(post_op_needs_body);
    let outcome: Result<(ResponseMeta, Option<crate::http::BodyStore>), RequestError> =
        if needs_body {
            http::execute(&client, req, None)
                .await
                .map(|HttpResponse { meta, body }| (meta, Some(body)))
        } else {
            http::execute_count_body(&client, req)
                .await
                .map(|meta| (meta, None))
        };
    let elapsed = sent.elapsed();
    let latency_ms = elapsed.as_secs_f64() * 1000.0;
    result.duration_ms = elapsed.as_millis() as u64;
    let mut next_request = None;
    match outcome {
        Ok((meta, body)) => {
            result.status = Some(meta.status);
            result.body_len = Some(meta.body_len);
            let body_mem = body.as_ref().and_then(|b| b.memory());
            let mut report = if post_ops.iter().any(|o| o.enabled) {
                ops::run_post_ops(&post_ops, &meta, body_mem)
            } else {
                PostReport::default()
            };
            if !post_scripts.is_empty() {
                let sets_snapshot = local_sets_override
                    .as_ref()
                    .unwrap_or_else(|| vars.as_ref());
                let script_report = script::run_post_scripts(
                    &post_scripts,
                    &meta,
                    body_mem,
                    sets_snapshot,
                    &chain,
                    sets_snapshot.active_environment,
                    row,
                    None,
                );
                report.script_outcomes = script_report.outcomes;
                report.script_mutations = script_report.mutations;
                next_request = script_report.next_request;
            }
            if let VarsAccess::Mutable(sets) = &mut vars {
                ops::apply_extracted(&mut report, sets, &chain);
            }
            result.post = report.results;
            result.post_scripts = report.script_outcomes;
        }
        Err(e) => {
            result.error = Some(e.to_string());
            result.post = ops::skip_all(&post_ops).results;
        }
    }
    ExecutionOutcome {
        result,
        next_request,
        latency_ms,
    }
}

fn grpc_display_url(draft: &RequestDraft) -> String {
    let base = draft.url.trim().trim_end_matches('/');
    let svc = draft.grpc.service.trim();
    let method = draft.grpc.method.trim();
    if !svc.is_empty() && !method.is_empty() {
        format!("{base}/{svc}/{method}")
    } else {
        base.to_string()
    }
}

fn grpc_metadata_for_draft(draft: &RequestDraft) -> Vec<(String, String)> {
    let mut metadata: Vec<(String, String)> = draft
        .headers
        .iter()
        .filter(|h| h.enabled && !h.key.trim().is_empty())
        .map(|h| (h.key.clone(), h.value.clone()))
        .collect();
    let has_header = |list: &[(String, String)], name: &str| {
        list.iter()
            .any(|(k, _)| k.trim().eq_ignore_ascii_case(name))
    };
    match &draft.auth {
        AuthConfig::Bearer { token }
            if !token.trim().is_empty() && !has_header(&metadata, "authorization") =>
        {
            metadata.push(("authorization".to_string(), format!("Bearer {token}")));
        }
        AuthConfig::Basic { username, password } if !has_header(&metadata, "authorization") => {
            let encoded =
                crate::script::crypto::base64_encode(format!("{username}:{password}").as_bytes());
            metadata.push(("authorization".to_string(), format!("Basic {encoded}")));
        }
        AuthConfig::ApiKey {
            key,
            value,
            location: ApiKeyLocation::Header,
        } if !key.trim().is_empty() && !has_header(&metadata, key.trim()) => {
            metadata.push((key.trim().to_string(), value.clone()));
        }
        _ => {}
    }
    metadata
}

#[allow(clippy::too_many_arguments)]
async fn execute_grpc_item(
    item: &RunItem,
    iteration: u32,
    row: &[Variable],
    collections: &Collections,
    global_headers: &[KeyValue],
    mut vars: VarsAccess<'_>,
    precompiled_grpc_schema: Option<&GrpcSchema>,
) -> ExecutionOutcome {
    let chain = collections.chain(item.folder);
    let (effective, sources) = compose_with_globals(
        item.draft.clone(),
        global_headers,
        &collections.config_chain(item.folder),
    );
    let pre_scripts = sources.effective_pre_scripts(&effective.pre_script);
    let post_scripts = sources.effective_post_scripts(&effective.post_script);
    let active_env = vars.as_ref().active_environment;
    let prepared = pipeline::prepare_send_with_scripts(
        effective,
        &pre_scripts,
        vars.as_ref(),
        &chain,
        active_env,
        row,
        None,
    );
    let mut draft = prepared.resolved.draft;
    let mut result = RequestResult {
        iteration,
        id: item.id,
        name: item.name.clone(),
        method: Method::Post,
        url: grpc_display_url(&draft),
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
        return ExecutionOutcome {
            result,
            next_request: None,
            latency_ms: 0.0,
        };
    }
    if let Err(e) = grpc::parse_grpc_endpoint(&draft.url, draft.grpc.use_tls) {
        result.error = Some(e.to_string());
        result.post = ops::skip_all(&post_ops).results;
        return ExecutionOutcome {
            result,
            next_request: None,
            latency_ms: 0.0,
        };
    }
    let service = draft.grpc.service.trim().to_string();
    let method = draft.grpc.method.trim().to_string();
    if service.is_empty() || method.is_empty() {
        result.error = Some("gRPC service and method must not be empty".to_string());
        result.post = ops::skip_all(&post_ops).results;
        return ExecutionOutcome {
            result,
            next_request: None,
            latency_ms: 0.0,
        };
    }
    let local_sets_override = match (&mut vars, prepared.next) {
        (VarsAccess::Mutable(sets), Some(next)) => {
            **sets = next;
            None
        }
        (VarsAccess::ReadOnly(_), Some(next)) => Some(next),
        (_, None) => None,
    };

    let metadata = grpc_metadata_for_draft(&draft);
    let timeout = if draft.grpc.timeout_ms > 0 {
        Duration::from_millis(draft.grpc.timeout_ms)
    } else if let Some(secs) = draft.options.timeout_secs.filter(|s| *s > 0) {
        Duration::from_secs(secs)
    } else {
        DEFAULT_GRPC_TIMEOUT
    };
    let verify_tls = draft.options.verify_tls.unwrap_or(true);

    let schema: Cow<'_, GrpcSchema> = if let Some(s) = precompiled_grpc_schema {
        Cow::Borrowed(s)
    } else if !draft.grpc.proto_files.is_empty() {
        match GrpcSchema::from_proto_files(&draft.grpc.proto_files, &draft.grpc.import_paths) {
            Ok(s) => Cow::Owned(s),
            Err(e) => {
                result.error = Some(e.to_string());
                result.post = ops::skip_all(&post_ops).results;
                return ExecutionOutcome {
                    result,
                    next_request: None,
                    latency_ms: 0.0,
                };
            }
        }
    } else if draft.grpc.use_reflection {
        match grpc::fetch_reflection_schema(
            &draft.url,
            &metadata,
            draft.grpc.use_tls,
            verify_tls,
            timeout,
        )
        .await
        {
            Ok(s) => Cow::Owned(s),
            Err(e) => {
                result.error = Some(e.to_string());
                result.post = ops::skip_all(&post_ops).results;
                return ExecutionOutcome {
                    result,
                    next_request: None,
                    latency_ms: 0.0,
                };
            }
        }
    } else {
        result.error =
            Some("gRPC request has no .proto files and Server Reflection is disabled".to_string());
        result.post = ops::skip_all(&post_ops).results;
        return ExecutionOutcome {
            result,
            next_request: None,
            latency_ms: 0.0,
        };
    };

    match schema.method(&service, &method) {
        Ok(desc) => {
            if desc.is_client_streaming() || desc.is_server_streaming() {
                result.error = Some(format!(
                    "streaming gRPC method '{service}/{method}' is not supported by the runner (unary only)"
                ));
                result.post = ops::skip_all(&post_ops).results;
                return ExecutionOutcome {
                    result,
                    next_request: None,
                    latency_ms: 0.0,
                };
            }
        }
        Err(e) => {
            result.error = Some(e.to_string());
            result.post = ops::skip_all(&post_ops).results;
            return ExecutionOutcome {
                result,
                next_request: None,
                latency_ms: 0.0,
            };
        }
    }

    let call_req = GrpcCallRequest {
        url: draft.url.clone(),
        service,
        method,
        message_json: draft.grpc.message.clone(),
        metadata,
        use_tls: draft.grpc.use_tls,
        verify_tls,
        gzip: draft.grpc.compression_gzip,
        timeout,
        proxy: ProxySettings::default(),
        custom_ca_certs: Vec::new(),
        client_certs: Vec::new(),
    };

    let sent = Instant::now();
    let outcome = grpc::invoke_unary(schema.as_ref(), &call_req).await;
    let elapsed = sent.elapsed();
    let latency_ms = elapsed.as_secs_f64() * 1000.0;
    result.duration_ms = elapsed.as_millis() as u64;
    let mut next_request = None;

    match outcome {
        Ok(resp) => {
            result.status = Some(resp.status.0 as u16);
            let body_bytes = resp.json.as_bytes();
            result.body_len = Some(body_bytes.len().max(resp.raw_bytes.len()) as u64);
            let mut all_headers = resp.headers;
            all_headers.extend(resp.trailers);
            let meta = ResponseMeta {
                status: resp.status.0 as u16,
                status_text: resp.status.name().to_string(),
                headers: all_headers,
                duration: elapsed,
                body_len: body_bytes.len() as u64,
                ..Default::default()
            };
            let mut report = if post_ops.iter().any(|o| o.enabled) {
                ops::run_post_ops(&post_ops, &meta, Some(body_bytes))
            } else {
                PostReport::default()
            };
            if !post_scripts.is_empty() {
                let sets_snapshot = local_sets_override
                    .as_ref()
                    .unwrap_or_else(|| vars.as_ref());
                let script_report = script::run_post_scripts(
                    &post_scripts,
                    &meta,
                    Some(body_bytes),
                    sets_snapshot,
                    &chain,
                    sets_snapshot.active_environment,
                    row,
                    None,
                );
                report.script_outcomes = script_report.outcomes;
                report.script_mutations = script_report.mutations;
                next_request = script_report.next_request;
            }
            if let VarsAccess::Mutable(sets) = &mut vars {
                ops::apply_extracted(&mut report, sets, &chain);
            }
            result.post = report.results;
            result.post_scripts = report.script_outcomes;
            if !resp.status.is_ok() {
                result.error = Some(if resp.grpc_message.is_empty() {
                    format!("gRPC {} ({})", resp.status.name(), resp.status.0)
                } else {
                    format!(
                        "gRPC {} ({}): {}",
                        resp.status.name(),
                        resp.status.0,
                        resp.grpc_message
                    )
                });
            }
        }
        Err(e) => {
            result.error = Some(e.to_string());
            result.post = ops::skip_all(&post_ops).results;
        }
    }

    ExecutionOutcome {
        result,
        next_request,
        latency_ms,
    }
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

    #[tokio::test]
    async fn set_next_request_jumps_by_name_and_ulid_and_stops_iteration() {
        let server = MockServer::start().await;
        for p in ["/step-a", "/step-b", "/step-c"] {
            Mock::given(method("GET"))
                .and(path(p))
                .respond_with(ResponseTemplate::new(200).set_body_string(r#"{"ok":true}"#))
                .mount(&server)
                .await;
        }

        let mut step_a = item("Step A", format!("{}/step-a", server.uri()));
        let mut step_b = item("Step B", format!("{}/step-b", server.uri()));
        let mut step_c = item("Step C", format!("{}/step-c", server.uri()));

        // A jumps directly to C (by case-insensitive name), skipping B initially.
        step_a.draft.post_script = crate::model::ScriptSlot {
            enabled: true,
            code: "runner.setNextRequest('step c');".into(),
        };
        // C jumps back to B by ULID.
        let b_id = step_b.id;
        step_c.draft.post_script = crate::model::ScriptSlot {
            enabled: true,
            code: format!("runner.setNextRequest('{b_id}');"),
        };
        // B stops the current iteration with null so C does not run a second time.
        step_b.draft.post_script = crate::model::ScriptSlot {
            enabled: true,
            code: "runner.setNextRequest(null);".into(),
        };

        let opts = RunOptions {
            iterations: 2,
            ..Default::default()
        };
        let summary = run(
            &[step_a, step_b, step_c],
            &opts,
            &mut env(),
            &AtomicBool::new(false),
            |_| {},
        )
        .await;
        assert_eq!(summary.failed(), 0, "{:?}", summary.results);
        let order: Vec<(&str, u32)> = summary
            .results
            .iter()
            .map(|r| (r.name.as_str(), r.iteration))
            .collect();
        assert_eq!(
            order,
            vec![
                ("Step A", 0),
                ("Step C", 0),
                ("Step B", 0),
                ("Step A", 1),
                ("Step C", 1),
                ("Step B", 1),
            ]
        );
    }

    #[tokio::test]
    async fn set_next_request_loop_guard_stops_cycles() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/loop"))
            .respond_with(ResponseTemplate::new(200))
            .mount(&server)
            .await;

        let mut a = item("Loop A", format!("{}/loop", server.uri()));
        a.draft.post_script = crate::model::ScriptSlot {
            enabled: true,
            code: "runner.setNextRequest('Loop B');".into(),
        };
        let mut b = item("Loop B", format!("{}/loop", server.uri()));
        b.draft.post_script = crate::model::ScriptSlot {
            enabled: true,
            code: "runner.setNextRequest('Loop A');".into(),
        };

        let summary = run(
            &[a, b],
            &RunOptions::default(),
            &mut env(),
            &AtomicBool::new(false),
            |_| {},
        )
        .await;
        assert_eq!(summary.results.len(), MAX_STEPS_PER_ITERATION);
        let last = summary.results.last().unwrap();
        assert!(
            last.error
                .as_deref()
                .is_some_and(|e| e.contains("loop guard")),
            "{:?}",
            last.error
        );
    }

    #[tokio::test]
    async fn set_next_request_missing_target_fails_and_halts_iteration() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/start"))
            .respond_with(ResponseTemplate::new(200))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/never"))
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount(&server)
            .await;

        let mut start = item("Start", format!("{}/start", server.uri()));
        start.draft.post_script = crate::model::ScriptSlot {
            enabled: true,
            code: "runner.setNextRequest('DoesNotExist');".into(),
        };
        let never = item("Never", format!("{}/never", server.uri()));

        let summary = run(
            &[start, never],
            &RunOptions::default(),
            &mut env(),
            &AtomicBool::new(false),
            |_| {},
        )
        .await;
        assert_eq!(summary.results.len(), 1);
        assert_eq!(summary.failed(), 1);
        assert!(
            summary.results[0]
                .error
                .as_deref()
                .is_some_and(|e| e.contains("DoesNotExist")),
            "{:?}",
            summary.results[0].error
        );
    }

    #[tokio::test]
    async fn runner_executes_unary_grpc_and_rejects_streaming() {
        use ::http::{HeaderMap, HeaderValue, Response};
        use prost::Message as _;
        use prost_reflect::DynamicMessage;
        use tokio::net::TcpListener;

        let dir = tempfile::tempdir().unwrap();
        let proto = dir.path().join("echo.proto");
        std::fs::write(
            &proto,
            r#"
            syntax = "proto3";
            package runner.v1;
            message EchoReq { string message = 1; }
            message EchoRep { string reply = 1; }
            service EchoSvc {
              rpc Say (EchoReq) returns (EchoRep);
              rpc Stream (EchoReq) returns (stream EchoRep);
            }
            "#,
        )
        .unwrap();
        let schema = GrpcSchema::from_proto_files(std::slice::from_ref(&proto), &[]).unwrap();

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server_schema = schema.clone();
        tokio::spawn(async move {
            while let Ok((tcp, _)) = listener.accept().await {
                let s = server_schema.clone();
                tokio::spawn(async move {
                    let Ok(mut conn) = h2::server::handshake(tcp).await else {
                        return;
                    };
                    while let Some(Ok((req, mut respond))) = conn.accept().await {
                        let s = s.clone();
                        tokio::spawn(async move {
                            let mut body = req.into_body();
                            let mut dec = grpc::GrpcFrameDecoder::new(false);
                            let mut payload = Vec::new();
                            while let Some(Ok(chunk)) = body.data().await {
                                let _ = body.flow_control().release_capacity(chunk.len());
                                dec.push(&chunk);
                                if let Ok(Some(f)) = dec.next_frame() {
                                    payload = f;
                                }
                            }
                            let m = s.method("runner.v1.EchoSvc", "Say").unwrap();
                            let in_msg = DynamicMessage::decode(m.input(), &payload[..]).unwrap();
                            let v = serde_json::to_value(&in_msg).unwrap();
                            let out_json = serde_json::json!({
                                "reply": format!("hi {}", v["message"].as_str().unwrap_or(""))
                            })
                            .to_string();
                            let mut de = serde_json::Deserializer::from_str(&out_json);
                            let out_msg = DynamicMessage::deserialize(m.output(), &mut de).unwrap();
                            let frame =
                                grpc::encode_grpc_frame(&out_msg.encode_to_vec(), false).unwrap();
                            let mut resp = Response::new(());
                            resp.headers_mut().insert(
                                "content-type",
                                HeaderValue::from_static("application/grpc"),
                            );
                            let mut send = respond.send_response(resp, false).unwrap();
                            send.send_data(frame, false).unwrap();
                            let mut trailers = HeaderMap::new();
                            trailers.insert("grpc-status", HeaderValue::from_static("0"));
                            send.send_trailers(trailers).unwrap();
                        });
                    }
                });
            }
        });

        let mut env = env();
        env.sets.globals.push(Variable::new("who", "GetCat"));

        let unary = RunItem {
            id: Ulid::generate(),
            name: "Say Hello".into(),
            draft: RequestDraft {
                kind: RequestKind::Grpc,
                url: format!("grpc://{addr}"),
                grpc: crate::model::GrpcSettings {
                    proto_files: vec![proto.clone()],
                    service: "runner.v1.EchoSvc".into(),
                    method: "Say".into(),
                    message: r#"{"message":"{{who}}"}"#.into(),
                    ..Default::default()
                },
                post_ops: vec![PostOp {
                    enabled: true,
                    kind: PostOpKind::Assert {
                        subject: ResponseSource::JsonPath {
                            path: "$.reply".into(),
                        },
                        op: AssertOp::Equals,
                        expected: "hi GetCat".into(),
                    },
                }],
                ..Default::default()
            },
            folder: None,
        };
        let streaming = RunItem {
            id: Ulid::generate(),
            name: "Stream Ticks".into(),
            draft: RequestDraft {
                kind: RequestKind::Grpc,
                url: format!("grpc://{addr}"),
                grpc: crate::model::GrpcSettings {
                    proto_files: vec![proto],
                    service: "runner.v1.EchoSvc".into(),
                    method: "Stream".into(),
                    ..Default::default()
                },
                ..Default::default()
            },
            folder: None,
        };

        let summary = run(
            &[unary, streaming],
            &RunOptions::default(),
            &mut env,
            &AtomicBool::new(false),
            |_| {},
        )
        .await;
        assert_eq!(summary.results.len(), 2);
        assert!(summary.results[0].passed(), "{:?}", summary.results[0]);
        assert_eq!(summary.results[0].status, Some(0));
        assert!(!summary.results[1].passed());
        assert!(
            summary.results[1]
                .error
                .as_deref()
                .is_some_and(|e| e.contains("streaming")),
            "{:?}",
            summary.results[1].error
        );
    }
}
