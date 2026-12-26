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

pub(crate) fn xml_escape_str(s: &str) -> String {
    xml_escape(s)
}

/// Escapes special HTML characters (`&`, `<`, `>`, `"`, `'`) for safe embedding in HTML5 text
/// and attributes.
pub(crate) fn html_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}

/// Renders a self-contained, responsive HTML5 report for a collection runner [`RunSummary`]
/// with automatic dark/light CSS and zero external assets.
pub fn to_html(summary: &RunSummary, label: &str) -> String {
    let escaped_label = html_escape(label);
    let total = summary.results.len();
    let passed = summary.passed();
    let failed = summary.failed();
    let pass_rate = if total > 0 {
        (passed as f64 / total as f64) * 100.0
    } else {
        100.0
    };
    let (badge_class, badge_text) = if summary.cancelled {
        ("badge-warn", "CANCELLED")
    } else if failed > 0 {
        ("badge-fail", "FAILED")
    } else {
        ("badge-pass", "PASSED")
    };
    let stopped_note = if summary.stopped {
        " &middot; Stopped on first failure"
    } else {
        ""
    };

    let mut rows = String::new();
    if summary.results.is_empty() {
        rows.push_str(
            "<tr><td colspan=\"6\" class=\"muted\">No requests were executed.</td></tr>\n",
        );
    } else {
        for r in &summary.results {
            let ok = r.passed();
            let row_badge = if ok {
                "<span class=\"pill pill-pass\">PASS</span>"
            } else {
                "<span class=\"pill pill-fail\">FAIL</span>"
            };
            let status_str = r
                .status
                .map(|s| s.to_string())
                .unwrap_or_else(|| "—".to_string());
            let body_str = r
                .body_len
                .map(|b| format!("{b} B"))
                .unwrap_or_else(|| "—".to_string());
            let mut details = String::new();
            if let Some(err) = &r.error {
                details.push_str(&format!(
                    "<div class=\"detail-err\">Error: {}</div>",
                    html_escape(err)
                ));
            }
            let item_checks = checks(r);
            if !item_checks.is_empty() {
                details.push_str("<ul class=\"checks\">");
                for c in item_checks {
                    let cls = match c.outcome {
                        "passed" => "chk-pass",
                        "failed" => "chk-fail",
                        _ => "chk-skip",
                    };
                    let msg = match c.message {
                        Some(m) if !m.is_empty() => format!(": {}", html_escape(&m)),
                        _ => String::new(),
                    };
                    details.push_str(&format!(
                        "<li class=\"{cls}\"><strong>{}</strong>{}</li>",
                        html_escape(&c.name),
                        msg
                    ));
                }
                details.push_str("</ul>");
            }
            rows.push_str(&format!(
                "<tr><td class=\"num\">#{}</td><td>{row_badge}</td><td><div class=\"req-name\">{}</div><div class=\"req-url\"><code>{}</code> {}</div>{details}</td><td class=\"num\"><code>{status_str}</code></td><td class=\"num\">{} ms</td><td class=\"num\">{body_str}</td></tr>\n",
                r.iteration + 1,
                html_escape(&r.name),
                html_escape(r.method.as_str()),
                html_escape(&r.url),
                r.duration_ms
            ));
        }
    }

    format!(
        r#"<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>GetCat Test Report — {escaped_label}</title>
<style>
:root {{
  color-scheme: light dark;
  --bg: #f8fafc;
  --surface: #ffffff;
  --border: #e2e8f0;
  --text: #0f172a;
  --muted: #64748b;
  --ok: #16a34a;
  --ok-bg: #dcfce7;
  --warn: #d97706;
  --warn-bg: #fef3c7;
  --err: #dc2626;
  --err-bg: #fee2e2;
}}
@media (prefers-color-scheme: dark) {{
  :root {{
    --bg: #0b1120;
    --surface: #111827;
    --border: #1f2937;
    --text: #f1f5f9;
    --muted: #94a3b8;
    --ok: #4ade80;
    --ok-bg: #052e16;
    --warn: #fbbf24;
    --warn-bg: #451a03;
    --err: #f87171;
    --err-bg: #450a0a;
  }}
}}
* {{ box-sizing: border-box; }}
body {{
  margin: 0;
  font-family: -apple-system, BlinkMacSystemFont, "Segoe UI", Roboto, sans-serif;
  background: var(--bg);
  color: var(--text);
  line-height: 1.5;
}}
.container {{ max-width: 1180px; margin: 0 auto; padding: 24px 16px 48px; }}
header {{
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  margin-bottom: 20px;
}}
h1 {{ margin: 0; font-size: 1.45rem; }}
h2 {{ margin: 0 0 12px; font-size: 1.05rem; }}
.subtitle {{ color: var(--muted); font-size: 0.9rem; margin-top: 2px; }}
.badge, .pill {{
  display: inline-block;
  border-radius: 999px;
  font-weight: 700;
  letter-spacing: 0.04em;
}}
.badge {{ padding: 4px 10px; font-size: 0.78rem; }}
.pill {{ padding: 2px 8px; font-size: 0.72rem; }}
.badge-pass, .pill-pass {{ background: var(--ok-bg); color: var(--ok); }}
.badge-fail, .pill-fail {{ background: var(--err-bg); color: var(--err); }}
.badge-warn {{ background: var(--warn-bg); color: var(--warn); }}
.grid {{
  display: grid;
  grid-template-columns: repeat(auto-fit, minmax(150px, 1fr));
  gap: 12px;
  margin-bottom: 20px;
}}
.kpi {{
  background: var(--surface);
  border: 1px solid var(--border);
  border-radius: 10px;
  padding: 14px 16px;
}}
.kpi-label {{ color: var(--muted); font-size: 0.78rem; text-transform: uppercase; letter-spacing: 0.04em; }}
.kpi-value {{ font-size: 1.35rem; font-weight: 700; margin-top: 4px; }}
.card {{
  background: var(--surface);
  border: 1px solid var(--border);
  border-radius: 10px;
  padding: 16px;
}}
.table-wrap {{ overflow-x: auto; }}
table {{ width: 100%; border-collapse: collapse; font-size: 0.9rem; }}
th, td {{ text-align: left; vertical-align: top; padding: 10px; border-bottom: 1px solid var(--border); }}
th {{ color: var(--muted); font-size: 0.78rem; text-transform: uppercase; letter-spacing: 0.04em; }}
tr:last-child td {{ border-bottom: none; }}
.num {{ font-variant-numeric: tabular-nums; white-space: nowrap; }}
.muted {{ color: var(--muted); }}
.req-name {{ font-weight: 600; }}
.req-url {{ color: var(--muted); font-size: 0.84rem; word-break: break-all; margin-top: 2px; }}
.detail-err {{ color: var(--err); font-size: 0.85rem; margin-top: 6px; }}
.checks {{ list-style: none; padding: 0; margin: 6px 0 0; font-size: 0.84rem; }}
.checks li {{ margin: 2px 0; }}
.chk-pass {{ color: var(--ok); }}
.chk-fail {{ color: var(--err); }}
.chk-skip {{ color: var(--muted); }}
code {{ font-family: ui-monospace, SFMono-Regular, Menlo, Consolas, monospace; font-size: 0.85em; }}
footer {{ color: var(--muted); font-size: 0.8rem; text-align: center; margin-top: 24px; }}
</style>
</head>
<body>
<div class="container">
  <header>
    <div>
      <h1>{escaped_label}</h1>
      <div class="subtitle">GetCat Collection Run Report &middot; {iterations} iteration(s){stopped_note}</div>
    </div>
    <span class="badge {badge_class}">{badge_text}</span>
  </header>

  <section class="grid">
    <div class="kpi"><div class="kpi-label">Total</div><div class="kpi-value">{total}</div></div>
    <div class="kpi"><div class="kpi-label">Passed</div><div class="kpi-value">{passed}</div></div>
    <div class="kpi"><div class="kpi-label">Failed</div><div class="kpi-value">{failed}</div></div>
    <div class="kpi"><div class="kpi-label">Pass Rate</div><div class="kpi-value">{pass_rate:.1}%</div></div>
    <div class="kpi"><div class="kpi-label">Duration</div><div class="kpi-value">{dur_s:.2} s</div></div>
  </section>

  <section class="card">
    <h2>Results</h2>
    <div class="table-wrap">
      <table>
        <thead><tr><th>Iter</th><th>Result</th><th>Request</th><th>Status</th><th>Time</th><th>Size</th></tr></thead>
        <tbody>
{rows}        </tbody>
      </table>
    </div>
  </section>

  <footer>Generated by GetCat</footer>
</div>
</body>
</html>
"#,
        iterations = summary.iterations,
        dur_s = summary.duration_ms as f64 / 1000.0,
    )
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
            .map(std::sync::Arc::as_ref)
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
                result(0, "ok", vec![(assert_op(), OpOutcome::Passed)]).into(),
                result(0, "bad & ugly", vec![(assert_op(), mismatch)]).into(),
                broken.into(),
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

    #[test]
    fn html_report_escapes_html_supports_dark_light_and_has_zero_external_assets() {
        let html = to_html(&summary(), "Users <script>alert('x')</script> & API");
        assert!(html.starts_with("<!DOCTYPE html>"));
        assert!(html.contains("prefers-color-scheme: dark"));
        assert!(html.contains("Users &lt;script&gt;alert(&#39;x&#39;)&lt;/script&gt; &amp; API"));
        assert!(html.contains("bad &amp; ugly"));
        assert!(html.contains("connect &quot;refused&quot;"));
        assert!(html.contains("&lt;500&gt;"));
        assert!(!html.contains("<script>"));
        assert!(!html.contains("src=\"http"));
        assert!(!html.contains("href=\"http"));
    }
}
