//! 运行报告：机器可读的 JSON 与 CI 通用的 JUnit XML。文案是英文——报告给 CI 和脚本看，不随界面语言变。

use serde::Serialize;

use crate::model::{AssertOp, PostOp, PostOpKind, PreOp, PreOpKind, ResponseSource, VarScope};
use crate::ops::{OpFailure, OpOutcome, OpSkip};
use crate::runner::{RequestResult, RunSummary};

/// JSON 报告格式版本，字段只增不改。
pub const REPORT_VERSION: u32 = 1;

#[derive(Debug, Serialize)]
struct JsonReport<'a> {
    version: u32,
    iterations: u32,
    duration_ms: u64,
    total: usize,
    passed: usize,
    failed: usize,
    cancelled: bool,
    stopped: bool,
    results: Vec<JsonResult<'a>>,
}

#[derive(Debug, Serialize)]
struct JsonResult<'a> {
    iteration: u32,
    id: String,
    name: &'a str,
    method: &'static str,
    url: &'a str,
    status: Option<u16>,
    duration_ms: u64,
    body_len: Option<u64>,
    passed: bool,
    error: Option<&'a str>,
    checks: Vec<Check>,
}

/// 一条前置 / 后置操作的结果（报告与 CLI 输出共用）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Check {
    pub name: String,
    /// `passed` / `failed` / `skipped`
    pub outcome: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

impl Check {
    pub fn failed(&self) -> bool {
        self.outcome == "failed"
    }
}

/// 把一条结果的前后置操作与脚本测试整理成可读的检查项（顺序：前置在前）。
pub fn checks(result: &RequestResult) -> Vec<Check> {
    let pre = result
        .pre
        .iter()
        .map(|(op, outcome)| check(describe_pre(op), outcome));
    let pre_script_errs = result.pre_scripts.iter().filter_map(|s| {
        s.error.as_ref().map(|msg| Check {
            name: "pre-request script".into(),
            outcome: "failed",
            message: Some(msg.clone()),
        })
    });
    let post = result
        .post
        .iter()
        .map(|(op, outcome)| check(describe_post(op), outcome));
    let post_scripts = result.post_scripts.iter().flat_map(|s| {
        let tests = s.tests.iter().map(|t| Check {
            name: t.name.clone(),
            outcome: if t.passed { "passed" } else { "failed" },
            message: t.error.clone(),
        });
        let err = s.error.as_ref().map(|msg| Check {
            name: "post-response script".into(),
            outcome: "failed",
            message: Some(msg.clone()),
        });
        tests.chain(err)
    });
    pre.chain(pre_script_errs)
        .chain(post)
        .chain(post_scripts)
        .collect()
}

fn check(name: String, outcome: &OpOutcome) -> Check {
    let (outcome, message) = match outcome {
        OpOutcome::Passed => ("passed", None),
        OpOutcome::Failed(f) => ("failed", Some(describe_failure(f))),
        OpOutcome::Skipped(s) => ("skipped", Some(describe_skip(s).to_owned())),
    };
    Check {
        name,
        outcome,
        message,
    }
}

fn scope(s: VarScope) -> &'static str {
    match s {
        VarScope::Global => "global",
        VarScope::Environment => "environment",
        VarScope::Folder => "folder",
    }
}

fn source(s: &ResponseSource) -> String {
    match s {
        ResponseSource::Status => "status".into(),
        ResponseSource::DurationMs => "duration (ms)".into(),
        ResponseSource::BodyText => "body text".into(),
        ResponseSource::Header { name } => format!("header {}", name.trim()),
        ResponseSource::Cookie { name } => format!("cookie {}", name.trim()),
        ResponseSource::JsonPath { path } => format!("body {}", path.trim()),
        ResponseSource::Regex { pattern, group } => {
            if *group == 0 {
                format!("regex {pattern:?}")
            } else {
                format!("regex {pattern:?} group {group}")
            }
        }
        ResponseSource::XPath { path } => format!("xpath {}", path.trim()),
    }
}

pub fn describe_pre(op: &PreOp) -> String {
    match &op.kind {
        PreOpKind::SetVariable { scope: s, key, .. } => {
            format!("set {} variable {}", scope(*s), key.trim())
        }
    }
}

pub fn describe_post(op: &PostOp) -> String {
    match &op.kind {
        PostOpKind::Extract {
            scope: s,
            key,
            source: src,
        } => format!(
            "extract {} into {} variable {}",
            source(src),
            scope(*s),
            key.trim()
        ),
        PostOpKind::Assert {
            subject,
            op,
            expected,
        } => {
            let subject = source(subject);
            match op {
                AssertOp::Equals => format!("{subject} equals {expected:?}"),
                AssertOp::NotEquals => format!("{subject} does not equal {expected:?}"),
                AssertOp::Contains => format!("{subject} contains {expected:?}"),
                AssertOp::NotContains => format!("{subject} does not contain {expected:?}"),
                AssertOp::MatchesRegex => format!("{subject} matches regex {expected:?}"),
                AssertOp::LessThan => format!("{subject} < {expected}"),
                AssertOp::LessThanOrEqual => format!("{subject} <= {expected}"),
                AssertOp::GreaterThan => format!("{subject} > {expected}"),
                AssertOp::GreaterThanOrEqual => format!("{subject} >= {expected}"),
                AssertOp::Exists => format!("{subject} exists"),
                AssertOp::JsonSchema => format!("{subject} matches JSON Schema"),
            }
        }
    }
}

pub fn describe_failure(f: &OpFailure) -> String {
    match f {
        OpFailure::EmptyKey => "variable name is empty".into(),
        OpFailure::InvalidKey(k) => format!("invalid variable name {k:?}"),
        OpFailure::EmptyPath => "path is empty".into(),
        OpFailure::EmptyHeader => "header name is empty".into(),
        OpFailure::EmptyCookie => "cookie name is empty".into(),
        OpFailure::EmptyPattern => "regex pattern is empty".into(),
        OpFailure::BodyUnavailable => "response body is not available in memory".into(),
        OpFailure::BodyTooLarge => "response body is too large to parse".into(),
        OpFailure::NotJson => "response body is not JSON".into(),
        OpFailure::NotUtf8 => "response body is not valid UTF-8".into(),
        OpFailure::NotXml => "response body is not valid XML".into(),
        OpFailure::PathNotFound(p) => format!("path {p} not found"),
        OpFailure::HeaderNotFound(h) => format!("header {h} not found"),
        OpFailure::CookieNotFound(c) => format!("cookie {c} not found"),
        OpFailure::InvalidRegex(e) => format!("invalid regex: {e}"),
        OpFailure::RegexNoMatch(p) => format!("regex {p:?} did not match"),
        OpFailure::InvalidXPath(p) => format!("invalid XPath {p:?}"),
        OpFailure::Mismatch { actual, expected } => {
            format!("expected {expected:?}, got {actual:?}")
        }
        OpFailure::Unexpected { actual } => format!("got unexpected value {actual:?}"),
        OpFailure::UnexpectedContains { actual, expected } => {
            format!("value {actual:?} should not contain {expected:?}")
        }
        OpFailure::NotNumeric { value } => format!("value {value:?} is not a valid number"),
        OpFailure::InvalidSchema(e) => format!("invalid JSON Schema: {e}"),
        OpFailure::SchemaMismatch(e) => format!("JSON Schema validation failed: {e}"),
        OpFailure::Missing => "value does not exist".into(),
    }
}

fn describe_skip(s: &OpSkip) -> &'static str {
    match s {
        OpSkip::NoActiveEnvironment => "no active environment",
        OpSkip::NoFolder => "request is not in a folder",
        OpSkip::RequestFailed => "request failed",
    }
}

pub fn to_json(summary: &RunSummary) -> String {
    let report = JsonReport {
        version: REPORT_VERSION,
        iterations: summary.iterations,
        duration_ms: summary.duration_ms,
        total: summary.results.len(),
        passed: summary.passed(),
        failed: summary.failed(),
        cancelled: summary.cancelled,
        stopped: summary.stopped,
        results: summary
            .results
            .iter()
            .map(|r| JsonResult {
                iteration: r.iteration,
                id: r.id.to_string(),
                name: &r.name,
                method: r.method.as_str(),
                url: &r.url,
                status: r.status,
                duration_ms: r.duration_ms,
                body_len: r.body_len,
                passed: r.passed(),
                error: r.error.as_deref(),
                checks: checks(r),
            })
            .collect(),
    };
    // 结构里没有 map 键或非字符串键，序列化不会失败
    serde_json::to_string_pretty(&report).unwrap_or_default()
}

/// XML 1.0 不允许的控制字符直接丢掉，其余做实体转义。
fn xml_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            '\t' | '\n' | '\r' => out.push(c),
            c if (c as u32) < 0x20 || c == '\u{FFFE}' || c == '\u{FFFF}' => {}
            c => out.push(c),
        }
    }
    out
}

fn seconds(ms: u64) -> String {
    format!("{:.3}", ms as f64 / 1000.0)
}

/// 每次迭代一个 `<testsuite>`，每个请求一个 `<testcase>`；断言失败是 `<failure>`，发不出去 / 网络错误是 `<error>`。
pub fn to_junit(summary: &RunSummary, suite: &str) -> String {
    let mut xml = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    let errors = summary.results.iter().filter(|r| r.error.is_some()).count();
    xml.push_str(&format!(
        "<testsuites name=\"{}\" tests=\"{}\" failures=\"{}\" errors=\"{}\" time=\"{}\">\n",
        xml_escape(suite),
        summary.results.len(),
        summary.failed() - errors,
        errors,
        seconds(summary.duration_ms)
    ));
    let mut iterations: Vec<u32> = summary.results.iter().map(|r| r.iteration).collect();
    iterations.dedup();
    for iteration in iterations {
        let cases: Vec<&RequestResult> = summary
            .results
            .iter()
            .filter(|r| r.iteration == iteration)
            .collect();
        let name = if summary.iterations > 1 {
            format!("{suite} #{}", iteration + 1)
        } else {
            suite.to_owned()
        };
        let errors = cases.iter().filter(|r| r.error.is_some()).count();
        let failures = cases.iter().filter(|r| !r.passed()).count() - errors;
        let time: u64 = cases.iter().map(|r| r.duration_ms).sum();
        xml.push_str(&format!(
            "  <testsuite name=\"{}\" tests=\"{}\" failures=\"{failures}\" errors=\"{errors}\" time=\"{}\">\n",
            xml_escape(&name),
            cases.len(),
            seconds(time)
        ));
        for r in cases {
            xml.push_str(&format!(
                "    <testcase classname=\"{}\" name=\"{}\" time=\"{}\"",
                xml_escape(&name),
                xml_escape(&format!("{} {} {}", r.name, r.method.as_str(), r.url)),
                seconds(r.duration_ms)
            ));
            if let Some(err) = &r.error {
                xml.push_str(&format!(
                    ">\n      <error message=\"{}\"/>\n    </testcase>\n",
                    xml_escape(err)
                ));
            } else if !r.passed() {
                let failed: Vec<String> = checks(r)
                    .into_iter()
                    .filter(Check::failed)
                    .map(|c| format!("{}: {}", c.name, c.message.unwrap_or_default()))
                    .collect();
                xml.push_str(&format!(
                    ">\n      <failure message=\"{}\">{}</failure>\n    </testcase>\n",
                    xml_escape(failed.first().map(String::as_str).unwrap_or("")),
                    xml_escape(&failed.join("\n"))
                ));
            } else {
                xml.push_str("/>\n");
            }
        }
        xml.push_str("  </testsuite>\n");
    }
    xml.push_str("</testsuites>\n");
    xml
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Method, Ulid};

    fn result(iteration: u32, name: &str, post: Vec<(PostOp, OpOutcome)>) -> RequestResult {
        RequestResult {
            iteration,
            id: Ulid::generate(),
            name: name.into(),
            method: Method::Get,
            url: "http://x/a?b=1&c=2".into(),
            status: Some(200),
            duration_ms: 1500,
            body_len: Some(2),
            error: None,
            pre: Vec::new(),
            post,
            pre_scripts: Vec::new(),
            post_scripts: Vec::new(),
        }
    }

    fn assert_op() -> PostOp {
        PostOp {
            enabled: true,
            kind: PostOpKind::Assert {
                subject: ResponseSource::Status,
                op: AssertOp::Equals,
                expected: "200".into(),
            },
        }
    }

    fn summary() -> RunSummary {
        let mismatch = OpOutcome::Failed(OpFailure::Mismatch {
            actual: "<500>".into(),
            expected: "200".into(),
        });
        let mut broken = result(1, "broken", Vec::new());
        broken.error = Some("connect \"refused\"".into());
        broken.status = None;
        RunSummary {
            results: vec![
                result(0, "ok", vec![(assert_op(), OpOutcome::Passed)]),
                result(0, "bad & ugly", vec![(assert_op(), mismatch)]),
                broken,
            ],
            iterations: 2,
            duration_ms: 4200,
            cancelled: false,
            stopped: false,
        }
    }

    #[test]
    fn json_report_round_trips_counts() {
        let v: serde_json::Value = serde_json::from_str(&to_json(&summary())).unwrap();
        assert_eq!(v["version"], 1);
        assert_eq!(v["total"], 3);
        assert_eq!(v["passed"], 1);
        assert_eq!(v["failed"], 2);
        assert_eq!(v["results"][1]["passed"], false);
        assert_eq!(v["results"][1]["checks"][0]["outcome"], "failed");
        assert_eq!(
            v["results"][1]["checks"][0]["message"],
            "expected \"200\", got \"<500>\""
        );
        assert_eq!(v["results"][2]["error"], "connect \"refused\"");
        assert_eq!(v["results"][0]["method"], "GET");
    }

    #[test]
    fn junit_report_escapes_and_counts_failures() {
        let xml = to_junit(&summary(), "Users <api>");
        assert!(xml.contains(
            "<testsuites name=\"Users &lt;api&gt;\" tests=\"3\" failures=\"1\" errors=\"1\" time=\"4.200\">"
        ));
        assert!(xml.contains(
            "<testsuite name=\"Users &lt;api&gt; #1\" tests=\"2\" failures=\"1\" errors=\"0\" time=\"3.000\">"
        ));
        assert!(xml.contains(
            "<testsuite name=\"Users &lt;api&gt; #2\" tests=\"1\" failures=\"0\" errors=\"1\""
        ));
        assert!(xml.contains("name=\"bad &amp; ugly GET http://x/a?b=1&amp;c=2\""));
        assert!(xml.contains("<failure message=\"status equals &quot;200&quot;: expected &quot;200&quot;, got &quot;&lt;500&gt;&quot;\">"));
        assert!(xml.contains("<error message=\"connect &quot;refused&quot;\"/>"));
        assert_eq!(xml.matches("<testcase ").count(), 3);
        assert!(!xml.contains("\u{1}"));
        assert_eq!(xml_escape("a\u{1}b\tc"), "ab\tc");
    }
}
