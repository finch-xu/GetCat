//! 可视化前后置操作的执行器（纯函数，不碰持久化）。
//!
//! - 前置：发送前依次执行，把值写进 [`VariableSets`]；值先做 `{{}}` 替换，所以能引用
//!   上一条刚设的变量和动态变量。
//! - 后置：响应完成后在**后台线程**执行（解析 JSON 是 O(n)）；结果与提取出的变量由
//!   app 层在 generation 校验通过后用 [`apply_extracted`] 写回。断言的期望值在发送时已替换完。

use std::collections::BTreeSet;

use regex::Regex;
use serde_json::Value;

use crate::json_schema;
use crate::model::{
    AssertOp, PostOp, PostOpKind, PreOp, PreOpKind, ResponseMeta, ResponseSource, Ulid, VarScope,
    Variable, VariableSets,
};
use crate::script::{ScriptRunOutcome, ScriptVarMutation};
use crate::vars::{self, Resolver};

/// JsonPath 操作愿意解析的响应体上限：再大就解析出一棵占内存的 `Value` 树，不值得。
pub const OPS_JSON_MAX_BYTES: usize = 8 * 1024 * 1024;

/// 条件不满足、没有执行。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OpSkip {
    NoActiveEnvironment,
    NoFolder,
    /// 请求没拿到响应（网络错误、后台处理异常），后置操作没有执行。见 [`skip_all`]。
    RequestFailed,
}

/// 执行了但没成功。载荷是原文（路径、头名、实际值），界面按变体翻译种类。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OpFailure {
    EmptyKey,
    /// 变量名非法（含花括号 / 换行、超长），或是内置动态变量名（`$` 开头，写了也读不到）。载荷是 trim 后的 key。
    InvalidKey(String),
    EmptyPath,
    /// 响应头名 trim 后为空。
    EmptyHeader,
    /// Cookie name is empty after trimming.
    EmptyCookie,
    /// Regex pattern is empty.
    EmptyPattern,
    /// 响应体已落盘，内存里没有完整内容。
    BodyUnavailable,
    /// 超过 [`OPS_JSON_MAX_BYTES`]。
    BodyTooLarge,
    NotJson,
    /// Response body is not valid UTF-8 text.
    NotUtf8,
    /// Response body is not valid XML.
    NotXml,
    /// 载荷是 trim 后的路径。
    PathNotFound(String),
    /// 载荷是 trim 后的头名。
    HeaderNotFound(String),
    /// Cookie name was not present in any `Set-Cookie` header.
    CookieNotFound(String),
    /// Invalid regular expression pattern.
    InvalidRegex(String),
    /// Regex pattern did not match the response body (or requested capture group was absent).
    RegexNoMatch(String),
    /// Invalid XPath expression syntax.
    InvalidXPath(String),
    /// Equals / Contains / MatchesRegex / numeric comparison did not hold.
    Mismatch {
        actual: String,
        expected: String,
    },
    /// NotEquals 不成立。
    Unexpected {
        actual: String,
    },
    /// NotContains did not hold because `actual` contained `expected`.
    UnexpectedContains {
        actual: String,
        expected: String,
    },
    /// Numeric comparison could not parse `value` as a finite `f64`.
    NotNumeric {
        value: String,
    },
    /// JSON Schema string itself is not valid JSON or not a valid schema.
    InvalidSchema(String),
    /// JSON Schema validation reported one or more constraint violations.
    SchemaMismatch(String),
    /// Exists 不成立。
    Missing,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OpOutcome {
    Passed,
    Failed(OpFailure),
    Skipped(OpSkip),
}

/// 一条后置提取的结果，等 app 层用 [`apply_extracted`] 写回变量表。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Extracted {
    /// 在 [`PostReport::results`] 里对应的行号（同名 key 的多条提取靠它区分）。
    pub index: usize,
    pub scope: VarScope,
    pub key: String,
    pub value: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PostReport {
    pub results: Vec<(PostOp, OpOutcome)>,
    pub extracted: Vec<Extracted>,
    pub script_outcomes: Vec<ScriptRunOutcome>,
    pub script_mutations: Vec<ScriptVarMutation>,
}

impl PostReport {
    pub fn passed(&self) -> usize {
        self.results
            .iter()
            .filter(|(_, o)| *o == OpOutcome::Passed)
            .count()
            + self
                .script_outcomes
                .iter()
                .map(ScriptRunOutcome::passed_tests)
                .sum::<usize>()
    }

    pub fn total(&self) -> usize {
        self.results.len()
            + self
                .script_outcomes
                .iter()
                .map(|s| s.tests.len() + usize::from(s.error.is_some()))
                .sum::<usize>()
    }

    pub fn has_content(&self) -> bool {
        !self.results.is_empty() || !self.script_outcomes.is_empty()
    }
}

/// 作用域不可用时的跳过原因。全局作用域总是可写，走不到这里。
fn skip_reason(scope: VarScope) -> OpSkip {
    match scope {
        VarScope::Environment => OpSkip::NoActiveEnvironment,
        VarScope::Folder => OpSkip::NoFolder,
        VarScope::Global => unreachable!("全局作用域总是可写"),
    }
}

/// 操作要写入的变量名：trim 后非空、是合法变量名、且不是内置动态变量名。
fn check_key(key: &str) -> Result<&str, OpFailure> {
    let key = key.trim();
    if key.is_empty() {
        Err(OpFailure::EmptyKey)
    } else if !vars::valid_name(key) || vars::is_dynamic(key) {
        Err(OpFailure::InvalidKey(key.to_string()))
    } else {
        Ok(key)
    }
}

/// 前置操作的执行结果。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PreReport {
    /// 每条启用的操作一行（停用的不出现）。
    pub results: Vec<(PreOp, OpOutcome)>,
    /// 各条操作的值里没能解析的变量名（按名字排序去重）；app 层把它并进 URL 栏的「未定义变量」提示。
    pub unresolved: BTreeSet<String>,
}

/// 前置操作：逐条替换值并写入；每条都按**当时**的变量表替换，所以后一条能引用前一条。
/// `chain` 是请求所在文件夹的祖先链（根 → 叶，见 `Collections::chain`）；文件夹作用域写入链尾。
pub fn run_pre_ops(ops: &[PreOp], sets: &mut VariableSets, chain: &[Ulid]) -> PreReport {
    run_pre_ops_with(ops, sets, chain, &[])
}

/// 同 [`run_pre_ops`]，值替换时再叠一层最高优先级的 `overlay`（运行器的数据行）。
/// overlay 只参与读取，不会被写进变量表。
pub fn run_pre_ops_with(
    ops: &[PreOp],
    sets: &mut VariableSets,
    chain: &[Ulid],
    overlay: &[Variable],
) -> PreReport {
    let folder = chain.last().copied();
    let mut report = PreReport::default();
    for op in ops.iter().filter(|o| o.enabled) {
        let outcome = match &op.kind {
            PreOpKind::SetVariable { scope, key, value } => match check_key(key) {
                Err(f) => OpOutcome::Failed(f),
                Ok(key) => {
                    let value = {
                        let ctx = sets.context(chain).with_overlay(overlay);
                        let mut resolver = Resolver::new(&ctx);
                        let value = resolver.resolve(value).into_owned();
                        report.unresolved.extend(resolver.finish());
                        value
                    };
                    if sets.set_var(*scope, folder, key, &value) {
                        OpOutcome::Passed
                    } else {
                        OpOutcome::Skipped(skip_reason(*scope))
                    }
                }
            },
        };
        report.results.push((op.clone(), outcome));
    }
    report
}

/// 请求失败（没拿到响应）时的后置报告：每条启用的后置操作记为 `Skipped(RequestFailed)`，
/// 没有提取。没有启用的后置操作时 `results` 为空。
pub fn skip_all(ops: &[PostOp]) -> PostReport {
    PostReport {
        results: ops
            .iter()
            .filter(|o| o.enabled)
            .map(|op| (op.clone(), OpOutcome::Skipped(OpSkip::RequestFailed)))
            .collect(),
        extracted: Vec::new(),
        script_outcomes: Vec::new(),
        script_mutations: Vec::new(),
    }
}

/// 把后置提取写回变量表（app 层在 generation 校验通过后调用）。
///
/// [`run_post_ops`] 在后台线程执行、看不到变量表，提取一律先记为 Passed。这里逐条
/// `set_var`：作用域不可用（没激活环境 / 请求未分类）的那条，把 `results` 里对应的行
/// 改写为 `Skipped`，并从 `extracted` 移除——调用后 `extracted` 只剩真正写入的。
pub fn apply_extracted(report: &mut PostReport, sets: &mut VariableSets, chain: &[Ulid]) {
    let env_id = sets.active_environment;
    apply_extracted_with_env(report, sets, chain, env_id);
}

/// Same as [`apply_extracted`], but the environment scope is `env_id` (a tab may pin its own
/// environment) and the workspace's active environment is left untouched.
pub fn apply_extracted_with_env(
    report: &mut PostReport,
    sets: &mut VariableSets,
    chain: &[Ulid],
    env_id: Option<Ulid>,
) {
    let folder = chain.last().copied();
    let results = &mut report.results;
    report.extracted.retain(|e| {
        if sets.set_var_for_env(e.scope, folder, env_id, &e.key, &e.value) {
            return true;
        }
        if let Some((_, outcome)) = results.get_mut(e.index) {
            *outcome = OpOutcome::Skipped(skip_reason(e.scope));
        }
        false
    });
    for m in &report.script_mutations {
        match &m.value {
            Some(val) => {
                sets.set_var_for_env(m.scope, folder, env_id, &m.key, val);
            }
            None => {
                sets.unset_var_for_env(m.scope, folder, env_id, &m.key);
            }
        }
    }
}

fn parse_body(body: Option<&[u8]>) -> Result<Value, OpFailure> {
    let bytes = body.ok_or(OpFailure::BodyUnavailable)?;
    if bytes.len() > OPS_JSON_MAX_BYTES {
        return Err(OpFailure::BodyTooLarge);
    }
    serde_json::from_slice(bytes).map_err(|_| OpFailure::NotJson)
}

fn parse_body_text(body: Option<&[u8]>) -> Result<&str, OpFailure> {
    let bytes = body.ok_or(OpFailure::BodyUnavailable)?;
    if bytes.len() > OPS_JSON_MAX_BYTES {
        return Err(OpFailure::BodyTooLarge);
    }
    std::str::from_utf8(bytes).map_err(|_| OpFailure::NotUtf8)
}

/// Lazy parse cache shared across all post-ops for a single response so JSON / UTF-8 / XML
/// are parsed at most once and untouched when unused.
struct BodyCache<'a> {
    raw: Option<&'a [u8]>,
    text: Option<Result<&'a str, OpFailure>>,
    json: Option<Result<Value, OpFailure>>,
    xml: Option<Result<roxmltree::Document<'a>, OpFailure>>,
}

impl<'a> BodyCache<'a> {
    fn new(raw: Option<&'a [u8]>) -> Self {
        Self {
            raw,
            text: None,
            json: None,
            xml: None,
        }
    }

    fn text(&mut self) -> Result<&'a str, OpFailure> {
        self.text
            .get_or_insert_with(|| parse_body_text(self.raw))
            .clone()
    }

    fn json(&mut self) -> Result<&Value, OpFailure> {
        match self.json.get_or_insert_with(|| parse_body(self.raw)) {
            Ok(v) => Ok(v),
            Err(f) => Err(f.clone()),
        }
    }

    fn xml(&mut self) -> Result<&roxmltree::Document<'a>, OpFailure> {
        if self.xml.is_none() {
            let parsed = self
                .text()
                .and_then(|t| roxmltree::Document::parse(t).map_err(|_| OpFailure::NotXml));
            self.xml = Some(parsed);
        }
        match self.xml.as_ref() {
            Some(Ok(doc)) => Ok(doc),
            Some(Err(f)) => Err(f.clone()),
            None => Err(OpFailure::NotXml),
        }
    }
}

/// Extracts `(name, value)` from a single `Set-Cookie` header value per RFC 6265 §5.2.
fn parse_set_cookie_pair(header_val: &str) -> Option<(&str, &str)> {
    let pair = header_val.split(';').next()?.trim();
    let (name, raw_val) = pair.split_once('=')?;
    let name = name.trim();
    if name.is_empty() {
        return None;
    }
    let val = raw_val.trim();
    let val = val
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .unwrap_or(val);
    Some((name, val))
}

fn find_cookie(headers: &[(String, String)], target: &str) -> Option<String> {
    // Later `Set-Cookie` headers with the same name override earlier ones in HTTP responses.
    let mut found = None;
    for (k, v) in headers {
        if k.eq_ignore_ascii_case("set-cookie")
            && let Some((name, val)) = parse_set_cookie_pair(v)
            && name.eq_ignore_ascii_case(target)
        {
            found = Some(val.to_string());
        }
    }
    found
}

fn read_source(
    source: &ResponseSource,
    meta: &ResponseMeta,
    cache: &mut BodyCache<'_>,
) -> Result<String, OpFailure> {
    match source {
        ResponseSource::Status => Ok(meta.status.to_string()),
        ResponseSource::DurationMs => Ok(meta.duration.as_millis().to_string()),
        ResponseSource::Header { name } => {
            let name = name.trim();
            if name.is_empty() {
                return Err(OpFailure::EmptyHeader);
            }
            meta.headers
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(name))
                .map(|(_, v)| v.clone())
                .ok_or_else(|| OpFailure::HeaderNotFound(name.to_string()))
        }
        ResponseSource::Cookie { name } => {
            let name = name.trim();
            if name.is_empty() {
                return Err(OpFailure::EmptyCookie);
            }
            find_cookie(&meta.headers, name)
                .ok_or_else(|| OpFailure::CookieNotFound(name.to_string()))
        }
        ResponseSource::BodyText => cache.text().map(str::to_string),
        ResponseSource::JsonPath { path } => {
            let path = path.trim();
            if path.is_empty() {
                return Err(OpFailure::EmptyPath);
            }
            let root = cache.json()?;
            json_path::get(root, path)
                .map(json_path::value_to_string)
                .ok_or_else(|| OpFailure::PathNotFound(path.to_string()))
        }
        ResponseSource::Regex { pattern, group } => {
            if pattern.is_empty() {
                return Err(OpFailure::EmptyPattern);
            }
            let re = Regex::new(pattern).map_err(|e| OpFailure::InvalidRegex(e.to_string()))?;
            let text = cache.text()?;
            let caps = re
                .captures(text)
                .ok_or_else(|| OpFailure::RegexNoMatch(pattern.clone()))?;
            caps.get(*group)
                .map(|m| m.as_str().to_string())
                .ok_or_else(|| OpFailure::RegexNoMatch(pattern.clone()))
        }
        ResponseSource::XPath { path } => {
            let path = path.trim();
            if path.is_empty() {
                return Err(OpFailure::EmptyPath);
            }
            let parsed = xpath::parse(path).ok_or_else(|| OpFailure::InvalidXPath(path.into()))?;
            let doc = cache.xml()?;
            xpath::eval(doc, &parsed).ok_or_else(|| OpFailure::PathNotFound(path.to_string()))
        }
    }
}

fn parse_finite_f64(raw: &str) -> Result<f64, OpFailure> {
    raw.trim()
        .parse::<f64>()
        .ok()
        .filter(|v| v.is_finite())
        .ok_or_else(|| OpFailure::NotNumeric {
            value: raw.to_string(),
        })
}

fn compare_numeric(
    actual: String,
    expected: &str,
    sym: &str,
    pred: impl FnOnce(f64, f64) -> bool,
) -> OpOutcome {
    let a = match parse_finite_f64(&actual) {
        Ok(v) => v,
        Err(f) => return OpOutcome::Failed(f),
    };
    let e = match parse_finite_f64(expected) {
        Ok(v) => v,
        Err(f) => return OpOutcome::Failed(f),
    };
    if pred(a, e) {
        OpOutcome::Passed
    } else {
        OpOutcome::Failed(OpFailure::Mismatch {
            actual,
            expected: format!("{sym} {}", expected.trim()),
        })
    }
}

fn compare(op: AssertOp, actual: String, expected: &str) -> OpOutcome {
    match op {
        AssertOp::Equals => {
            if actual == expected {
                OpOutcome::Passed
            } else {
                OpOutcome::Failed(OpFailure::Mismatch {
                    actual,
                    expected: expected.to_string(),
                })
            }
        }
        AssertOp::NotEquals => {
            if actual != expected {
                OpOutcome::Passed
            } else {
                OpOutcome::Failed(OpFailure::Unexpected { actual })
            }
        }
        AssertOp::Contains => {
            if actual.contains(expected) {
                OpOutcome::Passed
            } else {
                OpOutcome::Failed(OpFailure::Mismatch {
                    actual,
                    expected: expected.to_string(),
                })
            }
        }
        AssertOp::NotContains => {
            if !actual.contains(expected) {
                OpOutcome::Passed
            } else {
                OpOutcome::Failed(OpFailure::UnexpectedContains {
                    actual,
                    expected: expected.to_string(),
                })
            }
        }
        AssertOp::MatchesRegex => {
            if expected.is_empty() {
                return OpOutcome::Failed(OpFailure::EmptyPattern);
            }
            let re = match Regex::new(expected) {
                Ok(r) => r,
                Err(e) => return OpOutcome::Failed(OpFailure::InvalidRegex(e.to_string())),
            };
            if re.is_match(&actual) {
                OpOutcome::Passed
            } else {
                OpOutcome::Failed(OpFailure::Mismatch {
                    actual,
                    expected: expected.to_string(),
                })
            }
        }
        AssertOp::LessThan => compare_numeric(actual, expected, "<", |a, e| a < e),
        AssertOp::LessThanOrEqual => compare_numeric(actual, expected, "<=", |a, e| a <= e),
        AssertOp::GreaterThan => compare_numeric(actual, expected, ">", |a, e| a > e),
        AssertOp::GreaterThanOrEqual => compare_numeric(actual, expected, ">=", |a, e| a >= e),
        AssertOp::Exists => OpOutcome::Passed,
        AssertOp::JsonSchema => validate_json_schema_text(&actual, expected),
    }
}

fn validate_json_schema_value(target: &Value, expected: &str) -> OpOutcome {
    let schema: Value = match serde_json::from_str(expected) {
        Ok(v) => v,
        Err(e) => return OpOutcome::Failed(OpFailure::InvalidSchema(e.to_string())),
    };
    match json_schema::validate(target, &schema) {
        Ok(errors) if errors.is_empty() => OpOutcome::Passed,
        Ok(errors) => OpOutcome::Failed(OpFailure::SchemaMismatch(errors.join("; "))),
        Err(e) => OpOutcome::Failed(OpFailure::InvalidSchema(e.to_string())),
    }
}

fn validate_json_schema_text(actual: &str, expected: &str) -> OpOutcome {
    let target: Value = match serde_json::from_str(actual) {
        Ok(v) => v,
        Err(_) => return OpOutcome::Failed(OpFailure::NotJson),
    };
    validate_json_schema_value(&target, expected)
}

fn assert_json_schema(
    subject: &ResponseSource,
    meta: &ResponseMeta,
    cache: &mut BodyCache<'_>,
    expected: &str,
) -> OpOutcome {
    match subject {
        ResponseSource::JsonPath { path } => {
            let path = path.trim();
            if path.is_empty() {
                return OpOutcome::Failed(OpFailure::EmptyPath);
            }
            let root = match cache.json() {
                Ok(v) => v,
                Err(f) => return OpOutcome::Failed(f),
            };
            let Some(target) = json_path::get(root, path) else {
                return OpOutcome::Failed(OpFailure::PathNotFound(path.to_string()));
            };
            validate_json_schema_value(target, expected)
        }
        ResponseSource::BodyText => {
            let root = match cache.json() {
                Ok(v) => v,
                Err(f) => return OpOutcome::Failed(f),
            };
            validate_json_schema_value(root, expected)
        }
        _ => match read_source(subject, meta, cache) {
            Ok(actual) => validate_json_schema_text(&actual, expected),
            Err(f) => OpOutcome::Failed(f),
        },
    }
}

/// 后置操作。`body` 为 None 表示响应体已落盘。JSON / UTF-8 / XML 在第一次遇到对应来源时
/// 才解析（各只解析一次）；没有读取 body 的操作时不碰 body。
///
/// 提取一律记为 Passed——这里看不到变量表，作用域是否可用由 [`apply_extracted`] 写回时判定。
pub fn run_post_ops(ops: &[PostOp], meta: &ResponseMeta, body: Option<&[u8]>) -> PostReport {
    let mut cache = BodyCache::new(body);
    let mut report = PostReport::default();
    for op in ops.iter().filter(|o| o.enabled) {
        let outcome = match &op.kind {
            PostOpKind::Extract { scope, key, source } => match check_key(key) {
                Err(f) => OpOutcome::Failed(f),
                Ok(key) => match read_source(source, meta, &mut cache) {
                    Ok(value) => {
                        report.extracted.push(Extracted {
                            index: report.results.len(),
                            scope: *scope,
                            key: key.to_string(),
                            value,
                        });
                        OpOutcome::Passed
                    }
                    Err(f) => OpOutcome::Failed(f),
                },
            },
            PostOpKind::Assert {
                subject,
                op: AssertOp::JsonSchema,
                expected,
            } => assert_json_schema(subject, meta, &mut cache, expected),
            PostOpKind::Assert {
                subject,
                op: aop,
                expected,
            } => match read_source(subject, meta, &mut cache) {
                Ok(actual) => compare(*aop, actual, expected),
                Err(
                    OpFailure::PathNotFound(_)
                    | OpFailure::HeaderNotFound(_)
                    | OpFailure::CookieNotFound(_)
                    | OpFailure::RegexNoMatch(_),
                ) if *aop == AssertOp::Exists => OpOutcome::Failed(OpFailure::Missing),
                Err(f) => OpOutcome::Failed(f),
            },
        };
        report.results.push((op.clone(), outcome));
    }
    report
}

/// JSON 路径子集：`a.b[0].c`、`a["k.v"]`、`a['k']`，可带前导 `$`（`$`、`$.a`、`$[0]`）。
/// 不支持通配、过滤、递归下降——那是脚本的事。
pub mod json_path {
    use serde_json::Value;

    pub fn get<'a>(root: &'a Value, path: &str) -> Option<&'a Value> {
        let mut rest = path.trim();
        // `$` 只在后面是 `.`、`[` 或结尾时才是根；`$ref` 查的是键 `$ref`
        if let Some(after) = rest.strip_prefix('$')
            && (after.is_empty() || after.starts_with(['.', '[']))
        {
            rest = after;
        }
        let mut cur = root;
        loop {
            if let Some(after) = rest.strip_prefix('.') {
                // `..` 与末尾的 `.` 都不合法
                if after.is_empty() || after.starts_with('.') {
                    return None;
                }
                rest = after;
            }
            if rest.is_empty() {
                return Some(cur);
            }
            if let Some(after) = rest.strip_prefix('[') {
                // 引号内的 key 可能含 `]`，所以先按引号定界，不能先找 `]` 再判断是不是引号
                // （那样会把引号内的 `]` 当成收尾，切断 key）。
                let quote = match after.as_bytes().first() {
                    Some(b'"') => Some('"'),
                    Some(b'\'') => Some('\''),
                    _ => None,
                };
                if let Some(q) = quote {
                    let body = &after[1..];
                    let close = body.find(q)?;
                    // 闭合引号后必须紧跟 `]`；不是就是畸形输入（未闭合、引号不匹配），返回 None。
                    if body.as_bytes().get(close + 1) != Some(&b']') {
                        return None;
                    }
                    cur = cur.get(&body[..close])?;
                    rest = &body[close + 2..];
                } else {
                    let end = after.find(']')?;
                    let inner = after[..end].trim();
                    cur = cur.get(inner.parse::<usize>().ok()?)?;
                    rest = &after[end + 1..];
                }
            } else {
                let end = rest.find(['.', '[']).unwrap_or(rest.len());
                let name = &rest[..end];
                if name.is_empty() {
                    return None;
                }
                cur = cur.get(name)?;
                rest = &rest[end..];
            }
        }
    }

    /// 字符串原样，其它按 JSON 文本（数字 / 布尔 / null / 紧凑的对象与数组）。
    pub fn value_to_string(v: &Value) -> String {
        match v {
            Value::String(s) => s.clone(),
            other => other.to_string(),
        }
    }
}

/// Lightweight XPath subset evaluator backed by [`roxmltree::Document`].
///
/// Supports `/a/b`, `//tag`, `*` wildcards, `[@attr='val']` / `[@attr="val"]`, `[@attr]`,
/// 1-based `[1]` indexing, `[child='val']`, `[text()='val']`, terminal `/@attr`, and `/text()`.
pub mod xpath {
    use std::collections::HashSet;

    use roxmltree::{Document, Node, NodeId};

    #[derive(Debug, Clone, PartialEq, Eq)]
    enum Axis {
        Child,
        Descendant,
    }

    #[derive(Debug, Clone, PartialEq, Eq)]
    enum Predicate {
        Index(usize),
        AttrExists(String),
        AttrEq(String, String),
        TextEq(String),
        ChildTextEq(String, String),
    }

    #[derive(Debug, Clone, PartialEq, Eq)]
    enum StepKind {
        Element {
            name: String,
            predicates: Vec<Predicate>,
        },
        Attribute(String),
        Text,
    }

    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct Expr {
        steps: Vec<(Axis, StepKind)>,
    }

    /// Parses an XPath expression. Returns `None` on malformed syntax.
    pub fn parse(input: &str) -> Option<Expr> {
        let mut rest = input.trim();
        if rest.is_empty() {
            return None;
        }

        let mut steps = Vec::new();
        let mut next_axis = if let Some(after) = rest.strip_prefix("//") {
            rest = after;
            Axis::Descendant
        } else if let Some(after) = rest.strip_prefix('/') {
            rest = after;
            Axis::Child
        } else {
            Axis::Child
        };

        if rest.is_empty() {
            return None;
        }

        loop {
            if let Some(after_at) = rest.strip_prefix('@') {
                let end = after_at.find('/').unwrap_or(after_at.len());
                let name = &after_at[..end];
                if !is_valid_name(name) && name != "*" {
                    return None;
                }
                rest = &after_at[end..];
                if !rest.is_empty() {
                    // Attribute step must be terminal.
                    return None;
                }
                steps.push((next_axis, StepKind::Attribute(name.to_string())));
                break;
            }

            if let Some(after_text) = rest.strip_prefix("text()") {
                if !after_text.is_empty() {
                    // `text()` step must be terminal.
                    return None;
                }
                steps.push((next_axis, StepKind::Text));
                break;
            }

            let name_end = rest.find(['/', '[']).unwrap_or(rest.len());
            let name = &rest[..name_end];
            if !is_valid_name(name) && name != "*" {
                return None;
            }
            rest = &rest[name_end..];

            let mut predicates = Vec::new();
            while let Some(after_open) = rest.strip_prefix('[') {
                let (pred_str, after_close) = split_predicate(after_open)?;
                predicates.push(parse_predicate(pred_str)?);
                rest = after_close;
            }

            steps.push((
                next_axis,
                StepKind::Element {
                    name: name.to_string(),
                    predicates,
                },
            ));

            if rest.is_empty() {
                break;
            }

            if let Some(after) = rest.strip_prefix("//") {
                if after.is_empty() || after.starts_with('/') {
                    return None;
                }
                next_axis = Axis::Descendant;
                rest = after;
            } else {
                let after = rest.strip_prefix('/')?;
                if after.is_empty() || after.starts_with('/') {
                    return None;
                }
                next_axis = Axis::Child;
                rest = after;
            }
        }

        Some(Expr { steps })
    }

    /// Evaluates a parsed XPath expression against `doc`, returning the first matched value.
    pub fn eval(doc: &Document<'_>, expr: &Expr) -> Option<String> {
        let mut nodes: Vec<Node<'_, '_>> = vec![doc.root()];

        for (axis, kind) in &expr.steps {
            match kind {
                StepKind::Element { name, predicates } => {
                    let mut candidates = Vec::new();
                    let mut seen: HashSet<NodeId> = HashSet::new();
                    for node in &nodes {
                        match axis {
                            Axis::Child => {
                                for child in node.children() {
                                    if child.is_element()
                                        && matches_tag(child, name)
                                        && seen.insert(child.id())
                                    {
                                        candidates.push(child);
                                    }
                                }
                            }
                            Axis::Descendant => {
                                for desc in node.descendants().skip(1) {
                                    if desc.is_element()
                                        && matches_tag(desc, name)
                                        && seen.insert(desc.id())
                                    {
                                        candidates.push(desc);
                                    }
                                }
                            }
                        }
                    }

                    for pred in predicates {
                        candidates = apply_predicate(candidates, pred);
                    }
                    nodes = candidates;
                    if nodes.is_empty() {
                        return None;
                    }
                }
                StepKind::Attribute(attr) => {
                    let target_nodes: Vec<Node<'_, '_>> = match axis {
                        Axis::Child => nodes.into_iter().filter(Node::is_element).collect(),
                        Axis::Descendant => {
                            let mut out = Vec::new();
                            let mut seen = HashSet::new();
                            for node in nodes {
                                for desc in node.descendants() {
                                    if desc.is_element() && seen.insert(desc.id()) {
                                        out.push(desc);
                                    }
                                }
                            }
                            out
                        }
                    };
                    for node in target_nodes {
                        if attr == "*" {
                            if let Some(first) = node.attributes().next() {
                                return Some(first.value().to_string());
                            }
                        } else if let Some(val) = node.attribute(attr.as_str()) {
                            return Some(val.to_string());
                        }
                    }
                    return None;
                }
                StepKind::Text => {
                    let target_nodes: Vec<Node<'_, '_>> = match axis {
                        Axis::Child => nodes,
                        Axis::Descendant => {
                            let mut out = Vec::new();
                            let mut seen = HashSet::new();
                            for node in nodes {
                                for desc in node.descendants() {
                                    if desc.is_element() && seen.insert(desc.id()) {
                                        out.push(desc);
                                    }
                                }
                            }
                            out
                        }
                    };
                    for node in target_nodes {
                        let mut found_text = false;
                        let mut buf = String::new();
                        for child in node.children() {
                            if child.is_text()
                                && let Some(t) = child.text()
                            {
                                found_text = true;
                                buf.push_str(t);
                            }
                        }
                        if found_text {
                            return Some(buf);
                        }
                    }
                    return None;
                }
            }
        }

        let first = nodes.into_iter().next()?;
        Some(element_text(first))
    }

    /// Convenience helper combining [`parse`] and [`eval`].
    pub fn get(doc: &Document<'_>, path: &str) -> Option<String> {
        let expr = parse(path)?;
        eval(doc, &expr)
    }

    fn is_valid_name(s: &str) -> bool {
        !s.is_empty()
            && !s.bytes().any(|b| {
                b.is_ascii_whitespace()
                    || matches!(b, b'/' | b'[' | b']' | b'@' | b'=' | b'\'' | b'"')
            })
    }

    /// Splits a predicate body up to the matching `]`, ignoring `]` inside quoted strings.
    fn split_predicate(s: &str) -> Option<(&str, &str)> {
        let mut quote: Option<char> = None;
        for (i, ch) in s.char_indices() {
            match quote {
                Some(q) if ch == q => quote = None,
                Some(_) => {}
                None if ch == '\'' || ch == '"' => quote = Some(ch),
                None if ch == ']' => return Some((&s[..i], &s[i + 1..])),
                None => {}
            }
        }
        None
    }

    fn parse_quoted(s: &str) -> Option<String> {
        let s = s.trim();
        let bytes = s.as_bytes();
        if bytes.len() < 2 {
            return None;
        }
        let q = bytes[0];
        if (q == b'\'' || q == b'"') && bytes[bytes.len() - 1] == q {
            let inner = &s[1..s.len() - 1];
            if !inner.as_bytes().contains(&q) {
                return Some(inner.to_string());
            }
        }
        None
    }

    fn parse_predicate(raw: &str) -> Option<Predicate> {
        let s = raw.trim();
        if s.is_empty() {
            return None;
        }
        if s.bytes().all(|b| b.is_ascii_digit()) {
            let idx = s.parse::<usize>().ok()?;
            return Some(Predicate::Index(idx));
        }
        if let Some((lhs, rhs)) = s.split_once('=') {
            let lhs = lhs.trim();
            let val = parse_quoted(rhs)?;
            if let Some(attr) = lhs.strip_prefix('@') {
                if !is_valid_name(attr) {
                    return None;
                }
                return Some(Predicate::AttrEq(attr.to_string(), val));
            }
            if lhs == "text()" {
                return Some(Predicate::TextEq(val));
            }
            if is_valid_name(lhs) {
                return Some(Predicate::ChildTextEq(lhs.to_string(), val));
            }
            return None;
        }
        if let Some(attr) = s.strip_prefix('@')
            && is_valid_name(attr)
        {
            return Some(Predicate::AttrExists(attr.to_string()));
        }
        None
    }

    fn matches_tag(node: Node<'_, '_>, name: &str) -> bool {
        if name == "*" {
            return true;
        }
        if let Some((prefix, local)) = name.split_once(':') {
            node.tag_name().name() == local
                && node
                    .tag_name()
                    .namespace()
                    .and_then(|ns| node.lookup_prefix(ns))
                    == Some(prefix)
        } else {
            node.tag_name().name() == name
        }
    }

    fn element_text(node: Node<'_, '_>) -> String {
        let mut out = String::new();
        for desc in node.descendants() {
            if desc.is_text()
                && let Some(t) = desc.text()
            {
                out.push_str(t);
            }
        }
        out
    }

    fn apply_predicate<'a, 'input>(
        candidates: Vec<Node<'a, 'input>>,
        pred: &Predicate,
    ) -> Vec<Node<'a, 'input>> {
        match pred {
            Predicate::Index(idx) => {
                if *idx == 0 {
                    Vec::new()
                } else {
                    candidates.into_iter().nth(idx - 1).into_iter().collect()
                }
            }
            Predicate::AttrExists(attr) => candidates
                .into_iter()
                .filter(|n| n.has_attribute(attr.as_str()))
                .collect(),
            Predicate::AttrEq(attr, val) => candidates
                .into_iter()
                .filter(|n| n.attribute(attr.as_str()) == Some(val.as_str()))
                .collect(),
            Predicate::TextEq(val) => candidates
                .into_iter()
                .filter(|n| element_text(*n) == *val)
                .collect(),
            Predicate::ChildTextEq(child_name, val) => candidates
                .into_iter()
                .filter(|n| {
                    n.children().any(|c| {
                        c.is_element() && matches_tag(c, child_name) && element_text(c) == *val
                    })
                })
                .collect(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Environment, PostOpKind, ResponseSource, Variable};
    use std::time::Duration;

    fn meta(status: u16, headers: &[(&str, &str)]) -> ResponseMeta {
        ResponseMeta {
            status,
            status_text: "OK".into(),
            headers: headers
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            duration: Duration::from_millis(1),
            ttfb: None,
            body_len: 0,
            content_type: None,
            http_version: None,
            certificate: None,
            ..Default::default()
        }
    }

    fn extract(scope: VarScope, key: &str, source: ResponseSource) -> PostOp {
        PostOp {
            enabled: true,
            kind: PostOpKind::Extract {
                scope,
                key: key.into(),
                source,
            },
        }
    }

    fn assert_op(subject: ResponseSource, op: AssertOp, expected: &str) -> PostOp {
        PostOp {
            enabled: true,
            kind: PostOpKind::Assert {
                subject,
                op,
                expected: expected.into(),
            },
        }
    }

    fn set_variable(scope: VarScope, key: &str, value: &str) -> PreOp {
        PreOp {
            enabled: true,
            kind: PreOpKind::SetVariable {
                scope,
                key: key.into(),
                value: value.into(),
            },
        }
    }

    fn json(path: &str) -> ResponseSource {
        ResponseSource::JsonPath { path: path.into() }
    }

    fn header(name: &str) -> ResponseSource {
        ResponseSource::Header { name: name.into() }
    }

    #[test]
    fn json_path_subset() {
        let v: serde_json::Value = serde_json::from_str(
            r#"{"data":{"token":"T","items":[{"id":1},{"id":"two"}],"n":null,"ok":true,"k.v":3,"x]y":4,"a'b":5}}"#,
        )
        .unwrap();
        let s = |p: &str| json_path::get(&v, p).map(json_path::value_to_string);
        assert_eq!(s("$.data.token").as_deref(), Some("T"));
        assert_eq!(s("data.token").as_deref(), Some("T"));
        assert_eq!(s("$.data.items[0].id").as_deref(), Some("1"));
        assert_eq!(s("data.items[1].id").as_deref(), Some("two"));
        assert_eq!(s("data.n").as_deref(), Some("null"));
        assert_eq!(s("data.ok").as_deref(), Some("true"));
        assert_eq!(s(r#"data["k.v"]"#).as_deref(), Some("3"));
        assert_eq!(s("data['k.v']").as_deref(), Some("3"));
        assert_eq!(s("data.items[0]").as_deref(), Some(r#"{"id":1}"#));
        assert_eq!(s("$").as_deref().map(|x| x.starts_with('{')), Some(true));
        // 引号内的 key 本身可以含 `]`：不能先找 `]` 再判断引号，否则会把 key 切断
        assert_eq!(s(r#"data["x]y"]"#).as_deref(), Some("4"));
        assert_eq!(s("data['x]y']").as_deref(), Some("4"));
        assert_eq!(s(r#"data["a'b"]"#).as_deref(), Some("5"));
        // 畸形输入：未闭合的引号 / 引号不匹配，都应返回 None 而不是 panic
        assert_eq!(s(r#"data["x]y"#), None);
        assert_eq!(s(r#"data["x]y']"#), None);
        assert_eq!(s("data.missing"), None);
        assert_eq!(s("data.items[9]"), None);
        assert_eq!(s("data.items[x]"), None);
        assert_eq!(s("data..token"), None);
    }

    /// `$` 只在后面是 `.`、`[` 或结尾时才是根；`$ref` 这类键名照常按键查。
    #[test]
    fn json_path_dollar_is_root_only_before_dot_bracket_or_end() {
        let v: serde_json::Value =
            serde_json::from_str(r#"{"$ref":"R","ref":"wrong","a":{"$id":7}}"#).unwrap();
        let s = |p: &str| json_path::get(&v, p).map(json_path::value_to_string);
        assert_eq!(s("$ref").as_deref(), Some("R"));
        assert_eq!(s("$.$ref").as_deref(), Some("R"));
        assert_eq!(s("$['$ref']").as_deref(), Some("R"));
        assert_eq!(s("a.$id").as_deref(), Some("7"));
        assert_eq!(s("$.a.$id").as_deref(), Some("7"));
        assert_eq!(s("$").as_deref().map(|x| x.starts_with('{')), Some(true));
        assert_eq!(s(" $ ").as_deref().map(|x| x.starts_with('{')), Some(true));
        let arr: serde_json::Value = serde_json::from_str("[10, 20]").unwrap();
        assert_eq!(
            json_path::get(&arr, "$[1]").map(json_path::value_to_string),
            Some("20".into())
        );
    }

    #[test]
    fn pre_ops_resolve_values_in_order_and_skip_unavailable_scopes() {
        let mut sets = VariableSets::default();
        sets.globals.push(Variable::new("base", "B"));
        let ops = vec![
            set_variable(VarScope::Global, "a", "{{base}}-1"),
            set_variable(VarScope::Global, "b", "{{a}}-2"),
            PreOp {
                enabled: false,
                ..set_variable(VarScope::Global, "never", "x")
            },
            set_variable(VarScope::Environment, "e", "x"),
            set_variable(VarScope::Folder, "g", "x"),
            set_variable(VarScope::Global, "  ", "x"),
        ];
        let report = run_pre_ops(&ops, &mut sets, &[]);
        assert!(report.unresolved.is_empty(), "{:?}", report.unresolved);
        let results = report.results;
        assert_eq!(results.len(), 5, "禁用的不出现在结果里");
        assert_eq!(results[0].1, OpOutcome::Passed);
        assert_eq!(results[1].1, OpOutcome::Passed);
        assert_eq!(
            results[2].1,
            OpOutcome::Skipped(OpSkip::NoActiveEnvironment)
        );
        assert_eq!(results[3].1, OpOutcome::Skipped(OpSkip::NoFolder));
        assert_eq!(results[4].1, OpOutcome::Failed(OpFailure::EmptyKey));
        let get = |k: &str| {
            sets.globals
                .iter()
                .find(|v| v.key == k)
                .map(|v| v.value.clone())
        };
        assert_eq!(get("a").as_deref(), Some("B-1"));
        assert_eq!(get("b").as_deref(), Some("B-1-2"));
        assert_eq!(get("never"), None);

        // 有激活环境 + 有分类时两种作用域都能写
        let env = Environment::new("dev");
        sets.active_environment = Some(env.id);
        sets.environments.push(env);
        let (parent, grp) = (Ulid::generate(), Ulid::generate());
        let results = run_pre_ops(&ops[3..5], &mut sets, &[parent, grp]).results;
        assert!(results.iter().all(|(_, o)| *o == OpOutcome::Passed));
        assert_eq!(sets.active_env().unwrap().variables[0].key, "e");
        assert_eq!(
            sets.folder_vars(grp)[0].key,
            "g",
            "文件夹作用域写进直接文件夹"
        );
        assert!(sets.folder_vars(parent).is_empty());
    }

    /// 前置值里的未定义变量要报出来；停用的、key 非法的不参与替换。
    #[test]
    fn pre_ops_report_unresolved_names_in_values() {
        let mut sets = VariableSets::default();
        let ops = vec![
            set_variable(VarScope::Global, "a", "{{missing}}-{{$timestamp}}"),
            // 引用上一条刚设的值：已定义，不算未解析
            set_variable(VarScope::Global, "b", "{{a}}"),
            PreOp {
                enabled: false,
                ..set_variable(VarScope::Global, "off", "{{disabled_ref}}")
            },
            set_variable(VarScope::Global, "$bad", "{{bad_key_ref}}"),
            set_variable(VarScope::Global, "c", "{{ other }}"),
        ];
        let report = run_pre_ops(&ops, &mut sets, &[]);
        assert_eq!(
            report.unresolved.into_iter().collect::<Vec<_>>(),
            vec!["missing".to_string(), "other".to_string()]
        );
        assert_eq!(report.results.len(), 4);
        // 未解析的占位符原样写入
        assert!(sets.globals[0].value.starts_with("{{missing}}-"));
    }

    /// 请求失败：每条启用的后置操作记为「请求失败，未执行」，没有提取。
    #[test]
    fn skip_all_marks_enabled_post_ops_request_failed() {
        let ops = vec![
            extract(VarScope::Global, "token", json("$.data.token")),
            PostOp {
                enabled: false,
                ..assert_op(ResponseSource::Status, AssertOp::Equals, "200")
            },
            assert_op(header("x-a"), AssertOp::Exists, ""),
        ];
        let report = skip_all(&ops);
        assert_eq!(
            report.results,
            vec![
                (ops[0].clone(), OpOutcome::Skipped(OpSkip::RequestFailed)),
                (ops[2].clone(), OpOutcome::Skipped(OpSkip::RequestFailed)),
            ]
        );
        assert!(report.extracted.is_empty());
        assert_eq!(report.passed(), 0);
        // 没有启用的后置操作：results 为空
        assert_eq!(skip_all(&ops[1..2]), PostReport::default());
        assert_eq!(skip_all(&[]), PostReport::default());
    }

    #[test]
    fn post_ops_extract_and_assert_against_json_body() {
        let body = br#"{"data":{"token":"T","n":5}}"#;
        let m = meta(
            200,
            &[("Content-Type", "application/json"), ("X-Req", "abc")],
        );
        let ops = vec![
            extract(VarScope::Global, "token", json("$.data.token")),
            extract(VarScope::Environment, "req", header("x-req")),
            extract(VarScope::Folder, "code", ResponseSource::Status),
            extract(VarScope::Global, "", json("$.data.token")),
            extract(VarScope::Global, "nope", json("$.data.nope")),
            extract(VarScope::Global, "h", header("X-Missing")),
            assert_op(ResponseSource::Status, AssertOp::Equals, "200"),
            assert_op(ResponseSource::Status, AssertOp::Equals, "201"),
            assert_op(ResponseSource::Status, AssertOp::NotEquals, "200"),
            assert_op(json("data.n"), AssertOp::Contains, "5"),
            assert_op(json("data.token"), AssertOp::Contains, "zzz"),
            assert_op(json("data.token"), AssertOp::Exists, ""),
            assert_op(json("data.missing"), AssertOp::Exists, ""),
            assert_op(header("x-missing"), AssertOp::Exists, ""),
            PostOp {
                enabled: false,
                ..assert_op(ResponseSource::Status, AssertOp::Equals, "500")
            },
        ];
        let report = run_post_ops(&ops, &m, Some(body));
        let outcomes: Vec<&OpOutcome> = report.results.iter().map(|(_, o)| o).collect();
        assert_eq!(outcomes.len(), 14, "禁用的不参与");
        assert_eq!(*outcomes[0], OpOutcome::Passed);
        assert_eq!(*outcomes[1], OpOutcome::Passed);
        assert_eq!(*outcomes[2], OpOutcome::Passed);
        assert_eq!(*outcomes[3], OpOutcome::Failed(OpFailure::EmptyKey));
        assert_eq!(
            *outcomes[4],
            OpOutcome::Failed(OpFailure::PathNotFound("$.data.nope".into()))
        );
        assert_eq!(
            *outcomes[5],
            OpOutcome::Failed(OpFailure::HeaderNotFound("X-Missing".into()))
        );
        assert_eq!(*outcomes[6], OpOutcome::Passed);
        assert_eq!(
            *outcomes[7],
            OpOutcome::Failed(OpFailure::Mismatch {
                actual: "200".into(),
                expected: "201".into()
            })
        );
        assert_eq!(
            *outcomes[8],
            OpOutcome::Failed(OpFailure::Unexpected {
                actual: "200".into()
            })
        );
        assert_eq!(*outcomes[9], OpOutcome::Passed);
        assert!(matches!(
            outcomes[10],
            OpOutcome::Failed(OpFailure::Mismatch { .. })
        ));
        assert_eq!(*outcomes[11], OpOutcome::Passed);
        assert_eq!(*outcomes[12], OpOutcome::Failed(OpFailure::Missing));
        assert_eq!(*outcomes[13], OpOutcome::Failed(OpFailure::Missing));
        assert_eq!(
            report.extracted,
            vec![
                Extracted {
                    index: 0,
                    scope: VarScope::Global,
                    key: "token".into(),
                    value: "T".into()
                },
                Extracted {
                    index: 1,
                    scope: VarScope::Environment,
                    key: "req".into(),
                    value: "abc".into()
                },
                Extracted {
                    index: 2,
                    scope: VarScope::Folder,
                    key: "code".into(),
                    value: "200".into()
                },
            ]
        );
    }

    #[test]
    fn apply_extracted_marks_unavailable_scopes_skipped_and_keeps_rows_aligned() {
        let m = meta(200, &[("X-A", "1")]);
        let ops = vec![
            extract(VarScope::Environment, "token", ResponseSource::Status),
            assert_op(ResponseSource::Status, AssertOp::Equals, "200"),
            extract(VarScope::Global, "k", ResponseSource::Status),
            extract(VarScope::Global, "k", header("x-a")),
            extract(VarScope::Folder, "g", ResponseSource::Status),
        ];
        let mut report = run_post_ops(&ops, &m, None);
        // 同名 key 的两条提取各自指向自己的结果行
        let indices: Vec<usize> = report.extracted.iter().map(|e| e.index).collect();
        assert_eq!(indices, [0, 2, 3, 4]);
        for e in &report.extracted {
            match &report.results[e.index].0.kind {
                PostOpKind::Extract { key, .. } => assert_eq!(*key, e.key),
                other => panic!("index 指向了非提取行：{other:?}"),
            }
        }

        // 没激活环境、请求未分类：这两条改写为跳过，并从 extracted 移除；全局照常写入
        let mut sets = VariableSets::default();
        apply_extracted(&mut report, &mut sets, &[]);
        assert_eq!(
            report.results[0].1,
            OpOutcome::Skipped(OpSkip::NoActiveEnvironment)
        );
        assert_eq!(report.results[1].1, OpOutcome::Passed);
        assert_eq!(report.results[2].1, OpOutcome::Passed);
        assert_eq!(report.results[3].1, OpOutcome::Passed);
        assert_eq!(report.results[4].1, OpOutcome::Skipped(OpSkip::NoFolder));
        assert_eq!(report.passed(), 3);
        assert_eq!(
            report.extracted,
            vec![
                Extracted {
                    index: 2,
                    scope: VarScope::Global,
                    key: "k".into(),
                    value: "200".into()
                },
                Extracted {
                    index: 3,
                    scope: VarScope::Global,
                    key: "k".into(),
                    value: "1".into()
                },
            ]
        );
        // 按顺序写入，后一条覆盖前一条
        assert_eq!(sets.globals, vec![Variable::new("k", "1")]);
        assert!(sets.environments.is_empty() && sets.folders.is_empty());

        // 作用域都可用时全部写入，结果不变
        let env = Environment::new("dev");
        sets.active_environment = Some(env.id);
        sets.environments.push(env);
        let mut report = run_post_ops(&ops, &m, None);
        let grp = Ulid::generate();
        apply_extracted(&mut report, &mut sets, &[grp]);
        assert_eq!(report.passed(), 5);
        assert_eq!(report.extracted.len(), 4);
        assert_eq!(sets.active_env().unwrap().variables[0].key, "token");
        assert_eq!(sets.folder_vars(grp)[0].value, "200");
    }

    #[test]
    fn extract_to_folder_scope_writes_nearest_folder() {
        let ops = vec![extract(VarScope::Folder, "code", ResponseSource::Status)];
        let mut report = run_post_ops(&ops, &meta(201, &[]), None);
        let mut sets = VariableSets::default();
        let (root, leaf) = (Ulid::generate(), Ulid::generate());
        apply_extracted(&mut report, &mut sets, &[root, leaf]);
        assert_eq!(sets.folder_vars(leaf), [Variable::new("code", "201")]);
        assert!(sets.folder_vars(root).is_empty());
    }

    #[test]
    fn apply_extracted_with_env_writes_the_pinned_environment_only() {
        let dev = Environment::new("dev");
        let prod = Environment::new("prod");
        let (dev_id, prod_id) = (dev.id, prod.id);
        let mut sets = VariableSets {
            active_environment: Some(dev_id),
            environments: vec![dev, prod],
            ..Default::default()
        };
        let ops = vec![extract(
            VarScope::Environment,
            "token",
            ResponseSource::Status,
        )];
        let mut report = run_post_ops(&ops, &meta(200, &[]), None);
        apply_extracted_with_env(&mut report, &mut sets, &[], Some(prod_id));
        assert_eq!(report.extracted.len(), 1);
        assert_eq!(sets.active_environment, Some(dev_id));
        assert!(sets.env(Some(dev_id)).unwrap().variables.is_empty());
        assert_eq!(sets.env(Some(prod_id)).unwrap().variables[0].key, "token");

        // A tab pinned to "no environment" has no environment scope to write into.
        let mut report = run_post_ops(&ops, &meta(200, &[]), None);
        apply_extracted_with_env(&mut report, &mut sets, &[], None);
        assert!(report.extracted.is_empty());
        assert!(matches!(report.results[0].1, OpOutcome::Skipped(_)));
    }

    #[test]
    fn extract_to_folder_scope_without_folder_is_skipped() {
        let ops = vec![extract(VarScope::Folder, "code", ResponseSource::Status)];
        let mut report = run_post_ops(&ops, &meta(201, &[]), None);
        let mut sets = VariableSets::default();
        apply_extracted(&mut report, &mut sets, &[]);
        assert_eq!(report.results[0].1, OpOutcome::Skipped(OpSkip::NoFolder));
        assert_eq!(sets, VariableSets::default());
    }

    #[test]
    fn post_ops_trim_names_in_failures_and_reject_empty_header() {
        let m = meta(200, &[("X-Req", "abc")]);
        let ops = vec![
            extract(VarScope::Global, "a", header("  X-Missing ")),
            extract(VarScope::Global, "b", json(" $.nope ")),
            extract(VarScope::Global, "c", header("  ")),
            assert_op(header(" "), AssertOp::Exists, ""),
            extract(VarScope::Global, "d", header(" x-req ")),
        ];
        let r = run_post_ops(&ops, &m, Some(b"{}"));
        let outcomes: Vec<&OpOutcome> = r.results.iter().map(|(_, o)| o).collect();
        assert_eq!(
            outcomes,
            [
                &OpOutcome::Failed(OpFailure::HeaderNotFound("X-Missing".into())),
                &OpOutcome::Failed(OpFailure::PathNotFound("$.nope".into())),
                &OpOutcome::Failed(OpFailure::EmptyHeader),
                &OpOutcome::Failed(OpFailure::EmptyHeader),
                &OpOutcome::Passed,
            ]
        );
        assert_eq!(r.extracted.len(), 1);
        assert_eq!(r.extracted[0].value, "abc");
    }

    #[test]
    fn op_keys_must_be_valid_non_dynamic_names() {
        let long = "x".repeat(crate::vars::MAX_NAME_LEN + 1);
        let mut sets = VariableSets::default();
        let results = run_pre_ops(
            &[
                set_variable(VarScope::Global, "$timestamp", "x"),
                set_variable(VarScope::Global, " a{b ", "x"),
                set_variable(VarScope::Global, &long, "x"),
                set_variable(VarScope::Global, "ok", "x"),
            ],
            &mut sets,
            &[],
        )
        .results;
        let outcomes: Vec<&OpOutcome> = results.iter().map(|(_, o)| o).collect();
        assert_eq!(
            outcomes,
            [
                &OpOutcome::Failed(OpFailure::InvalidKey("$timestamp".into())),
                &OpOutcome::Failed(OpFailure::InvalidKey("a{b".into())),
                &OpOutcome::Failed(OpFailure::InvalidKey(long.clone())),
                &OpOutcome::Passed,
            ]
        );
        assert_eq!(sets.globals, vec![Variable::new("ok", "x")]);

        let m = meta(200, &[]);
        let r = run_post_ops(
            &[
                extract(VarScope::Global, "$timestamp", ResponseSource::Status),
                extract(VarScope::Global, "a{b", ResponseSource::Status),
                extract(VarScope::Global, "  ", ResponseSource::Status),
            ],
            &m,
            None,
        );
        let outcomes: Vec<&OpOutcome> = r.results.iter().map(|(_, o)| o).collect();
        assert_eq!(
            outcomes,
            [
                &OpOutcome::Failed(OpFailure::InvalidKey("$timestamp".into())),
                &OpOutcome::Failed(OpFailure::InvalidKey("a{b".into())),
                &OpOutcome::Failed(OpFailure::EmptyKey),
            ]
        );
        assert!(r.extracted.is_empty());
    }

    #[test]
    fn post_ops_report_body_problems_only_for_json_sources() {
        let m = meta(204, &[]);
        let ops = vec![
            extract(VarScope::Global, "a", json("$.a")),
            assert_op(ResponseSource::Status, AssertOp::Equals, "204"),
        ];
        // 已落盘：没有内存里的 body
        let r = run_post_ops(&ops, &m, None);
        assert_eq!(
            r.results[0].1,
            OpOutcome::Failed(OpFailure::BodyUnavailable)
        );
        assert_eq!(r.results[1].1, OpOutcome::Passed);
        // 不是 JSON：解析结果（失败）缓存下来，之后的 JsonPath 操作报同一个原因
        let r = run_post_ops(
            &[
                ops[0].clone(),
                ops[1].clone(),
                assert_op(json("$.b"), AssertOp::Exists, ""),
            ],
            &m,
            Some(b"<html>"),
        );
        assert_eq!(r.results[0].1, OpOutcome::Failed(OpFailure::NotJson));
        assert_eq!(r.results[1].1, OpOutcome::Passed);
        assert_eq!(r.results[2].1, OpOutcome::Failed(OpFailure::NotJson));
        // 超限：不解析
        let big = vec![b' '; OPS_JSON_MAX_BYTES + 1];
        let r = run_post_ops(&ops, &m, Some(&big));
        assert_eq!(r.results[0].1, OpOutcome::Failed(OpFailure::BodyTooLarge));
        // 空路径
        let r = run_post_ops(
            &[extract(VarScope::Global, "a", json("  "))],
            &m,
            Some(b"{}"),
        );
        assert_eq!(r.results[0].1, OpOutcome::Failed(OpFailure::EmptyPath));
        // 没有 JSON 操作时不碰 body（大 body 也不报错）
        let r = run_post_ops(&ops[1..], &m, Some(&big));
        assert_eq!(r.results[0].1, OpOutcome::Passed);
    }

    #[test]
    fn response_source_and_assert_op_serde_backwards_compatible() {
        // Legacy serialized forms must continue to deserialize identically.
        let legacy_status: ResponseSource = serde_json::from_str(r#"{"kind":"status"}"#).unwrap();
        assert_eq!(legacy_status, ResponseSource::Status);
        let legacy_hdr: ResponseSource =
            serde_json::from_str(r#"{"kind":"header","name":"ETag"}"#).unwrap();
        assert_eq!(
            legacy_hdr,
            ResponseSource::Header {
                name: "ETag".into()
            }
        );
        let legacy_jp: ResponseSource =
            serde_json::from_str(r#"{"kind":"json_path","path":"$.id"}"#).unwrap();
        assert_eq!(
            legacy_jp,
            ResponseSource::JsonPath {
                path: "$.id".into()
            }
        );

        // New variants round-trip; `regex.group` defaults to 0; `xpath` accepts alias `x_path`.
        let regex_default: ResponseSource =
            serde_json::from_str(r#"{"kind":"regex","pattern":"id=(\\d+)"}"#).unwrap();
        assert_eq!(
            regex_default,
            ResponseSource::Regex {
                pattern: r"id=(\d+)".into(),
                group: 0
            }
        );
        let xpath_alias: ResponseSource =
            serde_json::from_str(r#"{"kind":"x_path","path":"/a/b"}"#).unwrap();
        assert_eq!(
            xpath_alias,
            ResponseSource::XPath {
                path: "/a/b".into()
            }
        );

        let all_sources = [
            ResponseSource::Status,
            ResponseSource::DurationMs,
            ResponseSource::BodyText,
            ResponseSource::Header { name: "X-A".into() },
            ResponseSource::Cookie { name: "sid".into() },
            ResponseSource::JsonPath { path: "$.a".into() },
            ResponseSource::Regex {
                pattern: "foo".into(),
                group: 1,
            },
            ResponseSource::XPath {
                path: "//item[1]".into(),
            },
        ];
        for src in all_sources {
            let encoded = serde_json::to_string(&src).unwrap();
            let decoded: ResponseSource = serde_json::from_str(&encoded).unwrap();
            assert_eq!(decoded, src);
        }

        for (ix, op) in AssertOp::ALL.iter().enumerate() {
            assert_eq!(op.index(), ix);
            assert_eq!(AssertOp::from_index(ix), *op);
            let encoded = serde_json::to_string(op).unwrap();
            let decoded: AssertOp = serde_json::from_str(&encoded).unwrap();
            assert_eq!(decoded, *op);
        }
    }

    #[test]
    fn post_ops_duration_ms_and_numeric_comparisons() {
        let mut m = meta(200, &[]);
        m.duration = Duration::from_millis(125);
        let ops = vec![
            extract(VarScope::Global, "ms", ResponseSource::DurationMs),
            assert_op(ResponseSource::DurationMs, AssertOp::LessThan, "200"),
            assert_op(ResponseSource::DurationMs, AssertOp::LessThan, "125"),
            assert_op(ResponseSource::DurationMs, AssertOp::LessThanOrEqual, "125"),
            assert_op(ResponseSource::DurationMs, AssertOp::GreaterThan, "100.5"),
            assert_op(
                ResponseSource::DurationMs,
                AssertOp::GreaterThanOrEqual,
                "125",
            ),
            assert_op(
                ResponseSource::DurationMs,
                AssertOp::GreaterThan,
                "not-a-num",
            ),
            assert_op(json("$.label"), AssertOp::LessThan, "10"),
            assert_op(ResponseSource::DurationMs, AssertOp::LessThan, "NaN"),
        ];
        let r = run_post_ops(&ops, &m, Some(br#"{"label":"abc"}"#));
        assert_eq!(r.extracted[0].value, "125");
        assert_eq!(r.results[0].1, OpOutcome::Passed);
        assert_eq!(r.results[1].1, OpOutcome::Passed);
        assert_eq!(
            r.results[2].1,
            OpOutcome::Failed(OpFailure::Mismatch {
                actual: "125".into(),
                expected: "< 125".into()
            })
        );
        assert_eq!(r.results[3].1, OpOutcome::Passed);
        assert_eq!(r.results[4].1, OpOutcome::Passed);
        assert_eq!(r.results[5].1, OpOutcome::Passed);
        assert_eq!(
            r.results[6].1,
            OpOutcome::Failed(OpFailure::NotNumeric {
                value: "not-a-num".into()
            })
        );
        assert_eq!(
            r.results[7].1,
            OpOutcome::Failed(OpFailure::NotNumeric {
                value: "abc".into()
            })
        );
        assert_eq!(
            r.results[8].1,
            OpOutcome::Failed(OpFailure::NotNumeric {
                value: "NaN".into()
            })
        );
    }

    #[test]
    fn post_ops_body_text_not_contains_and_matches_regex() {
        let m = meta(200, &[]);
        let body = b"Hello order-4299 world";
        let ops = vec![
            extract(VarScope::Global, "raw", ResponseSource::BodyText),
            assert_op(ResponseSource::BodyText, AssertOp::Contains, "order-4299"),
            assert_op(ResponseSource::BodyText, AssertOp::NotContains, "error"),
            assert_op(ResponseSource::BodyText, AssertOp::NotContains, "world"),
            assert_op(
                ResponseSource::BodyText,
                AssertOp::MatchesRegex,
                r"order-\d{4}",
            ),
            assert_op(ResponseSource::BodyText, AssertOp::MatchesRegex, r"^nope$"),
            assert_op(ResponseSource::BodyText, AssertOp::MatchesRegex, ""),
            assert_op(ResponseSource::BodyText, AssertOp::MatchesRegex, "[bad"),
        ];
        let r = run_post_ops(&ops, &m, Some(body));
        assert_eq!(r.extracted[0].value, "Hello order-4299 world");
        assert_eq!(r.results[0].1, OpOutcome::Passed);
        assert_eq!(r.results[1].1, OpOutcome::Passed);
        assert_eq!(r.results[2].1, OpOutcome::Passed);
        assert_eq!(
            r.results[3].1,
            OpOutcome::Failed(OpFailure::UnexpectedContains {
                actual: "Hello order-4299 world".into(),
                expected: "world".into(),
            })
        );
        assert_eq!(r.results[4].1, OpOutcome::Passed);
        assert!(matches!(
            r.results[5].1,
            OpOutcome::Failed(OpFailure::Mismatch { .. })
        ));
        assert_eq!(r.results[6].1, OpOutcome::Failed(OpFailure::EmptyPattern));
        assert!(matches!(
            r.results[7].1,
            OpOutcome::Failed(OpFailure::InvalidRegex(_))
        ));

        // Non-UTF-8 body fails with NotUtf8; spilled body fails with BodyUnavailable.
        let r_bin = run_post_ops(&ops[0..1], &m, Some(&[0xff, 0xfe]));
        assert_eq!(r_bin.results[0].1, OpOutcome::Failed(OpFailure::NotUtf8));
        let r_none = run_post_ops(&ops[0..1], &m, None);
        assert_eq!(
            r_none.results[0].1,
            OpOutcome::Failed(OpFailure::BodyUnavailable)
        );
    }

    #[test]
    fn post_ops_cookie_source_case_insensitive_and_multi_set_cookie() {
        let m = meta(
            200,
            &[
                ("Set-Cookie", "session_id=old; Path=/; HttpOnly"),
                ("set-cookie", "Theme=\"dark\"; Path=/; SameSite=Lax"),
                ("SET-COOKIE", "Session_ID=fresh=val; Path=/; Secure"),
            ],
        );
        let cookie = |name: &str| ResponseSource::Cookie { name: name.into() };
        let ops = vec![
            extract(VarScope::Global, "sid", cookie("SESSION_ID")),
            extract(VarScope::Global, "theme", cookie(" theme ")),
            assert_op(cookie("missing"), AssertOp::Exists, ""),
            extract(VarScope::Global, "x", cookie("missing")),
            extract(VarScope::Global, "y", cookie("  ")),
        ];
        let r = run_post_ops(&ops, &m, None);
        assert_eq!(r.results[0].1, OpOutcome::Passed);
        assert_eq!(r.results[1].1, OpOutcome::Passed);
        assert_eq!(r.results[2].1, OpOutcome::Failed(OpFailure::Missing));
        assert_eq!(
            r.results[3].1,
            OpOutcome::Failed(OpFailure::CookieNotFound("missing".into()))
        );
        assert_eq!(r.results[4].1, OpOutcome::Failed(OpFailure::EmptyCookie));
        assert_eq!(r.extracted[0].value, "fresh=val");
        assert_eq!(r.extracted[1].value, "dark");
    }

    #[test]
    fn post_ops_regex_source_extract_and_groups() {
        let m = meta(200, &[]);
        let body = b"token=abc-123; expires=900";
        let re_src = |pattern: &str, group: usize| ResponseSource::Regex {
            pattern: pattern.into(),
            group,
        };
        let ops = vec![
            extract(VarScope::Global, "full", re_src(r"token=([a-z]+-\d+)", 0)),
            extract(VarScope::Global, "tok", re_src(r"token=([a-z]+-\d+)", 1)),
            extract(VarScope::Global, "oob", re_src(r"token=([a-z]+-\d+)", 2)),
            assert_op(re_src(r"missing=(\d+)", 1), AssertOp::Exists, ""),
            extract(VarScope::Global, "empty", re_src("", 0)),
            extract(VarScope::Global, "bad", re_src("[unclosed", 0)),
        ];
        let r = run_post_ops(&ops, &m, Some(body));
        assert_eq!(r.results[0].1, OpOutcome::Passed);
        assert_eq!(r.results[1].1, OpOutcome::Passed);
        assert!(matches!(
            r.results[2].1,
            OpOutcome::Failed(OpFailure::RegexNoMatch(_))
        ));
        assert_eq!(r.results[3].1, OpOutcome::Failed(OpFailure::Missing));
        assert_eq!(r.results[4].1, OpOutcome::Failed(OpFailure::EmptyPattern));
        assert!(matches!(
            r.results[5].1,
            OpOutcome::Failed(OpFailure::InvalidRegex(_))
        ));
        assert_eq!(r.extracted[0].value, "token=abc-123");
        assert_eq!(r.extracted[1].value, "abc-123");
    }

    #[test]
    fn post_ops_xpath_source_common_expressions() {
        let xml = br#"<?xml version="1.0"?>
        <catalog xmlns:ns="http://example.com/ns">
            <book id="b1" lang="en"><title>Rust Guide</title><price>39</price></book>
            <book id="b2" lang="ja"><title>XML Book</title><price>25</price></book>
            <book id="b3" lang="en"><title>Async Rust</title><price>45</price></book>
            <ns:meta version="2">ok</ns:meta>
        </catalog>"#;
        let m = meta(200, &[("Content-Type", "application/xml")]);
        let xp = |path: &str| ResponseSource::XPath { path: path.into() };
        let ops = vec![
            extract(VarScope::Global, "t1", xp("/catalog/book[1]/title")),
            extract(VarScope::Global, "t2", xp("/catalog/book[2]/title/text()")),
            extract(VarScope::Global, "id", xp("//book[@lang='ja']/@id")),
            extract(VarScope::Global, "en2", xp("//book[@lang=\"en\"][2]/title")),
            extract(VarScope::Global, "ns", xp("/catalog/ns:meta/@version")),
            assert_op(xp("//book[@id='b3']/price"), AssertOp::GreaterThan, "40"),
            assert_op(xp("/catalog/book[9]/title"), AssertOp::Exists, ""),
            assert_op(xp("/catalog/book[0]/title"), AssertOp::Exists, ""),
            extract(VarScope::Global, "bad", xp("/catalog/book[")),
            extract(VarScope::Global, "empty", xp("   ")),
        ];
        let r = run_post_ops(&ops, &m, Some(xml));
        assert_eq!(r.results[0].1, OpOutcome::Passed);
        assert_eq!(r.results[1].1, OpOutcome::Passed);
        assert_eq!(r.results[2].1, OpOutcome::Passed);
        assert_eq!(r.results[3].1, OpOutcome::Passed);
        assert_eq!(r.results[4].1, OpOutcome::Passed);
        assert_eq!(r.results[5].1, OpOutcome::Passed);
        assert_eq!(r.results[6].1, OpOutcome::Failed(OpFailure::Missing));
        assert_eq!(r.results[7].1, OpOutcome::Failed(OpFailure::Missing));
        assert!(matches!(
            r.results[8].1,
            OpOutcome::Failed(OpFailure::InvalidXPath(_))
        ));
        assert_eq!(r.results[9].1, OpOutcome::Failed(OpFailure::EmptyPath));

        let values: Vec<&str> = r.extracted.iter().map(|e| e.value.as_str()).collect();
        assert_eq!(
            values,
            vec!["Rust Guide", "XML Book", "b2", "Async Rust", "2"]
        );

        // Non-XML body produces NotXml.
        let r_bad = run_post_ops(&ops[0..1], &m, Some(b"<unclosed>"));
        assert_eq!(r_bad.results[0].1, OpOutcome::Failed(OpFailure::NotXml));
    }

    #[test]
    fn post_ops_json_schema_assertion() {
        let body = br#"{"user":{"name":"Alice","age":12}}"#;
        let m = meta(200, &[("X-Payload", r#"{"ok":true}"#)]);
        let schema_ok = r#"{"type":"object","required":["user"],"properties":{"user":{"type":"object","required":["name","age"],"properties":{"name":{"type":"string"},"age":{"type":"integer","minimum":10}}}}}"#;
        let schema_fail = r#"{"type":"object","properties":{"user":{"type":"object","properties":{"age":{"type":"integer","minimum":18}}}}}"#;
        let string_schema = r#"{"type":"string","minLength":3}"#;
        let header_schema =
            r#"{"type":"object","required":["ok"],"properties":{"ok":{"type":"boolean"}}}"#;

        let ops = vec![
            assert_op(ResponseSource::BodyText, AssertOp::JsonSchema, schema_ok),
            assert_op(ResponseSource::BodyText, AssertOp::JsonSchema, schema_fail),
            assert_op(json("$.user.name"), AssertOp::JsonSchema, string_schema),
            assert_op(header("X-Payload"), AssertOp::JsonSchema, header_schema),
            assert_op(ResponseSource::BodyText, AssertOp::JsonSchema, "{not json"),
        ];
        let r = run_post_ops(&ops, &m, Some(body));
        assert_eq!(r.results[0].1, OpOutcome::Passed);
        assert_eq!(
            r.results[1].1,
            OpOutcome::Failed(OpFailure::SchemaMismatch(
                "$.user.age: expected >= 18, got 12".into()
            ))
        );
        assert_eq!(r.results[2].1, OpOutcome::Passed);
        assert_eq!(r.results[3].1, OpOutcome::Passed);
        assert!(matches!(
            r.results[4].1,
            OpOutcome::Failed(OpFailure::InvalidSchema(_))
        ));
    }
}
